//! The v8 §10.2 tool surface beyond the four Stage-1 graph tools: lineage replay, friction
//! events, taste profile, cognitive profile, slice superposition and proposal-only margin cards.
//!
//! Every read here fails closed. A document is a v8 node resolved through the same
//! `node_effective_visibility` gate the retrieval routes use; a `vault_only` or pruned document is
//! reported exactly like a missing one (`not_found`) and its blocks, lineage, bursts, cards and
//! evidence are never confirmed. The v7 auxiliary tables (`lineage_nodes`, `bursts`,
//! `post_changes`, `taste_*`) are read as archives keyed by the v8 node id (the old `post_id`);
//! nothing here writes to them or to any `v7_*` archive. Margin cards are proposals written by the
//! derived bot actor into `margin_card_proposals`, a v8 table this module creates lazily with
//! `CREATE TABLE IF NOT EXISTS` (`schema.rs` is owned elsewhere).
//!
//! Everything is deterministic: no model, no clock besides `now_ms()` for `created_at`, and every
//! metric cites the node/arrow/witness ids it was computed from.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::model::{
    canonical_heads, Actor, Arrow, ArrowRole, ArrowStatus, ArrowType, AuthorRole, KeyOrigin,
    LiveProjection, Node, NodeKind, ProjectionKind, Visibility,
};
use super::{now_ms, row_to_node, signing, Vault};
use crate::store::StoreError;

/// Open proposals one node may carry before `propose_margin_card` refuses with `over_budget`.
pub const MAX_OPEN_PROPOSALS_PER_NODE: usize = 32;
/// Upper bound on the lineage anchors (`post_changes` rows) replay returns per document.
const MAX_ANCHORS: usize = 200;
/// Upper bound on the taste evidence rows the profile cites.
const MAX_CITED_EVIDENCE: usize = 100;
/// Upper bound on the witness rows a superposition cites.
const MAX_CITED_WITNESSES: usize = 200;
/// Caps for the whole-graph slice view when no seed is given.
const MAX_SLICE_NODES: usize = 500;
const MAX_SLICE_ARROWS: usize = 1000;
/// Caps for the seeded slice expansion.
const MAX_SEEDED_NODES: usize = 64;
const MAX_SEEDED_DEPTH: usize = 8;
/// Node DTOs a superposition returns.
const MAX_RETURNED_NODES: usize = 100;
/// Ids cited per claim.
const MAX_CITED_IDS: usize = 8;

// ---- errors -------------------------------------------------------------------------------

/// A refusal that is not a plain store error. The daemon maps each variant to its own RPC code.
#[derive(Debug, thiserror::Error)]
pub enum McpToolError {
    /// Wrapped store error (keeps the daemon's existing code mapping).
    #[error(transparent)]
    Store(#[from] StoreError),
    /// `anchor_tx_id` is not the block's current write anchor.
    #[error(
        "stale anchor: anchor_tx_id {given} is not the block's current write anchor \
         ({kind} {current})"
    )]
    StaleAnchor {
        given: i64,
        kind: &'static str,
        current: i64,
    },
    /// `scope = "peer"` named an actor this vault knows nothing about.
    #[error("peer profile unavailable in Stage 1: {0}")]
    PeerUnavailable(String),
    /// Only the `solo` slice exists in Stage 1.
    #[error("slice_id is only available for \"solo\" in Stage 1")]
    SliceUnavailable,
    /// Too many open proposals on the node.
    #[error(
        "proposal budget exhausted: {open} open margin card proposals on node {node_id} \
         (max {max})"
    )]
    OverBudget {
        node_id: String,
        open: usize,
        max: usize,
    },
}

impl From<rusqlite::Error> for McpToolError {
    fn from(error: rusqlite::Error) -> Self {
        McpToolError::Store(error.into())
    }
}

/// Take at most [`MAX_CITED_IDS`] ids for a claim's citation.
fn cite(ids: impl Iterator<Item = String>) -> Vec<String> {
    ids.take(MAX_CITED_IDS).collect()
}

/// Flatten the writer's `Result<Result<T, E>, StoreError>` shape onto one error type.
fn flatten<T>(outer: Result<Result<T, McpToolError>, StoreError>) -> Result<T, McpToolError> {
    match outer {
        Err(error) => Err(McpToolError::Store(error)),
        Ok(inner) => inner,
    }
}

// ---- shared gate --------------------------------------------------------------------------

use super::retrieval::READABLE_PREDICATE;
const NODE_COLUMNS: &str = "\
     n.id, n.kind, n.author_pubkey, n.author_role, n.parent_id, n.span_start, n.span_end, \
     n.content, n.visibility, n.publish_after, n.meta_json, n.created_at, n.author_sig, \
     n.local_meta_json";

fn readable_node(conn: &Connection, node_id: &str) -> Result<Option<Node>, StoreError> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {NODE_COLUMNS} FROM nodes n \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE n.id = ?1 AND {READABLE_PREDICATE}"
            ),
            params![node_id],
            row_to_node,
        )
        .optional()?)
}

pub(crate) fn readable_nodes(conn: &Connection) -> Result<BTreeMap<String, Node>, StoreError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {NODE_COLUMNS} FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE {READABLE_PREDICATE} ORDER BY n.created_at, n.id"
    ))?;
    let rows = stmt.query_map([], row_to_node)?;
    let mut map = BTreeMap::new();
    for row in rows {
        let node = row?;
        map.insert(node.id.clone(), node);
    }
    Ok(map)
}

/// Resolve a document for an agent-facing read/write: missing and hidden are the same error.
fn require_readable(conn: &Connection, node_id: &str) -> Result<Node, StoreError> {
    readable_node(conn, node_id)?.ok_or_else(|| StoreError::PostNotFound(node_id.to_owned()))
}

fn endpoint_visible<'a>(
    endpoint: &str,
    visible: &BTreeMap<String, Node>,
    all_node_ids: &BTreeSet<String>,
    arrow_endpoints: &'a BTreeMap<String, (String, String)>,
    visiting: &mut BTreeSet<&'a str>,
    memo: &mut BTreeMap<&'a str, bool>,
) -> bool {
    if visible.contains_key(endpoint) {
        return true;
    }
    if all_node_ids.contains(endpoint) {
        return false;
    }
    if let Some(&cached) = memo.get(endpoint) {
        return cached;
    }
    let Some((key, (src, dst))) = arrow_endpoints.get_key_value(endpoint) else {
        return false;
    };
    let canonical_key: &'a str = key.as_str();
    if !visiting.insert(canonical_key) {
        return false;
    }
    let ok = endpoint_visible(src, visible, all_node_ids, arrow_endpoints, visiting, memo)
        && endpoint_visible(dst, visible, all_node_ids, arrow_endpoints, visiting, memo);
    visiting.remove(canonical_key);
    memo.insert(canonical_key, ok);
    ok
}

/// Transitively verify that an arrow's endpoints (including meta-arrows targeting other arrows)
/// resolve strictly to visible nodes without cycles or `vault_only`/pruned/dangling endpoints.
pub(crate) fn arrow_endpoints_visible<'a>(
    arrow_id: &str,
    source_id: &str,
    target_id: &str,
    visible: &BTreeMap<String, Node>,
    all_node_ids: &BTreeSet<String>,
    arrow_endpoints: &'a BTreeMap<String, (String, String)>,
    memo: &mut BTreeMap<&'a str, bool>,
) -> bool {
    if let Some(&cached) = memo.get(arrow_id) {
        return cached;
    }
    let mut visiting: BTreeSet<&'a str> = BTreeSet::new();
    let canonical_self = arrow_endpoints
        .get_key_value(arrow_id)
        .map(|(k, _)| k.as_str());
    if let Some(k) = canonical_self {
        visiting.insert(k);
    }
    let ok = (source_id != arrow_id && target_id != arrow_id)
        && endpoint_visible(
            source_id,
            visible,
            all_node_ids,
            arrow_endpoints,
            &mut visiting,
            memo,
        )
        && endpoint_visible(
            target_id,
            visible,
            all_node_ids,
            arrow_endpoints,
            &mut visiting,
            memo,
        );
    if let Some(k) = canonical_self {
        memo.insert(k, ok);
    }
    ok
}

use super::util::{is_hex64, round4, table_exists};

fn validate_id(value: &str, name: &str) -> Result<(), StoreError> {
    if value.trim().is_empty() || value.chars().count() > 4096 {
        return Err(StoreError::InvalidInput(format!(
            "{name} must be a non-empty string of at most 4096 characters"
        )));
    }
    Ok(())
}

fn validate_text(value: &str, name: &str, max: usize) -> Result<(), StoreError> {
    if value.trim().is_empty() || value.chars().count() > max {
        return Err(StoreError::InvalidInput(format!(
            "{name} must be a non-empty string of at most {max} characters"
        )));
    }
    Ok(())
}

fn parse_json_object(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

// ---- write anchors (shared by lineage replay and margin cards) ---------------------------

/// The live projection block of a visible document.
struct BlockHead {
    kind: String,
    content: String,
    head_hash: String,
    updated_at: i64,
}

fn load_block(
    conn: &Connection,
    doc_id: &str,
    block_id: &str,
) -> Result<Option<BlockHead>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT kind, content, head_hash, updated_at FROM live_projections \
             WHERE doc_id = ?1 AND block_id = ?2",
            params![doc_id, block_id],
            |row| {
                Ok(BlockHead {
                    kind: row.get(0)?,
                    content: row.get(1)?,
                    head_hash: row.get(2)?,
                    updated_at: row.get(3)?,
                })
            },
        )
        .optional()?)
}

/// Resolve the write anchor of the block's current head.
///
/// A head recorded in the `post_changes` ledger (a migrated v7 document) is anchored by the
/// `tx_id` of the latest change whose canonical head hash equals the live head. A v8-native head
/// has no ledger row; its write is identified by the live projection's `updated_at` stamp. Either
/// way the agent obtains the integer from `replay_node_lineage.current_anchor.value` and echoes it
/// back as `anchor_tx_id`.
fn resolve_write_anchor(
    conn: &Connection,
    doc_id: &str,
    block: &BlockHead,
) -> Result<(&'static str, i64), StoreError> {
    if !block.head_hash.is_empty() && table_exists(conn, "post_changes")? {
        let mut stmt = conn.prepare(
            "SELECT tx_id, heads_json FROM post_changes WHERE post_id = ?1 ORDER BY tx_id",
        )?;
        let rows = stmt.query_map(params![doc_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut anchor: Option<i64> = None;
        for row in rows {
            let (tx_id, heads_json) = row?;
            let heads: Vec<String> = serde_json::from_str(&heads_json).unwrap_or_default();
            if canonical_heads(&heads).head_hash == block.head_hash {
                anchor = Some(tx_id);
            }
        }
        if let Some(tx_id) = anchor {
            return Ok(("tx_id", tx_id));
        }
    }
    Ok(("updated_at", block.updated_at))
}

// ---- replay_node_lineage ------------------------------------------------------------------

/// `replay_node_lineage(doc_id, block_id)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineageRequest {
    /// The document node id (the v7 `post_id`).
    pub doc_id: String,
    /// The live projection block id (the v7 `node_id`).
    pub block_id: String,
}

/// One `post_changes` row of the document: a transaction the block's history may cite.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageAnchor {
    pub tx_id: i64,
    pub head_hash: String,
    pub changed_at: i64,
}

/// The block's current write anchor, echoed back as `anchor_tx_id` by `propose_margin_card`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteAnchor {
    /// `tx_id` (ledger-backed head), `updated_at` (v8-native head) or `none` (no head at all).
    pub kind: String,
    pub value: i64,
    pub head_hash: String,
}

/// The live projection block, as returned by lineage replay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveBlock {
    pub kind: String,
    pub content: String,
    pub head_hash: String,
    pub updated_at: i64,
}

/// One immutable `lineage_nodes` row: a classified high-friction burst on this block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LineageEntry {
    pub lineage_id: String,
    pub burst_id: i64,
    pub tx_id: i64,
    pub kind: String,
    pub before_text: String,
    pub after_text: String,
    pub summary: String,
    pub detail: Value,
    pub created_at: i64,
}

/// Result of `replay_node_lineage`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeLineage {
    pub doc_id: String,
    pub block_id: String,
    /// The live projection block (`None` when only history remains).
    pub block: Option<LiveBlock>,
    pub current_anchor: WriteAnchor,
    /// `post_changes` rows of the document, ascending `tx_id`, capped at the newest 200.
    pub anchors: Vec<LineageAnchor>,
    /// `lineage_nodes` rows for this block, ascending `created_at`.
    pub lineage: Vec<LineageEntry>,
    /// Which v7 auxiliary tables exist in this file.
    pub legacy_tables: BTreeMap<String, bool>,
}

fn lineage_in(conn: &Connection, request: &LineageRequest) -> Result<NodeLineage, StoreError> {
    require_readable(conn, &request.doc_id)?;
    let block = load_block(conn, &request.doc_id, &request.block_id)?;
    let has_lineage_table = table_exists(conn, "lineage_nodes")?;
    let has_changes = table_exists(conn, "post_changes")?;

    let mut lineage: Vec<LineageEntry> = Vec::new();
    if has_lineage_table {
        let mut stmt = conn.prepare(
            "SELECT lineage_id, burst_id, tx_id, kind, before_text, after_text, summary, \
                    detail_json, created_at FROM lineage_nodes \
             WHERE post_id = ?1 AND node_id = ?2 ORDER BY created_at, lineage_id",
        )?;
        let rows = stmt.query_map(params![request.doc_id, request.block_id], |row| {
            Ok(LineageEntry {
                lineage_id: row.get(0)?,
                burst_id: row.get(1)?,
                tx_id: row.get(2)?,
                kind: row.get(3)?,
                before_text: row.get(4)?,
                after_text: row.get(5)?,
                summary: row.get(6)?,
                detail: parse_json_object(&row.get::<_, String>(7)?),
                created_at: row.get(8)?,
            })
        })?;
        for row in rows {
            lineage.push(row?);
        }
    }

    // Native v8 lineage entries: `trace_gloss` nodes and high-friction/revision/cut `l2_burst`
    // snapshot nodes attached to `(doc_id, block_id)`.
    if lineage.is_empty() {
        let mut gloss_stmt = conn.prepare(&format!(
            "SELECT n.id, n.content, n.meta_json, n.created_at \
             FROM nodes n JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.parent_id = ?1 AND n.kind = 'trace_gloss' \
               AND {READABLE_PREDICATE} \
             ORDER BY n.created_at, n.id"
        ))?;
        let gloss_rows = gloss_stmt.query_map(params![request.doc_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        for row in gloss_rows {
            let (id, summary, meta_json, created_at) = row?;
            let meta = parse_json_object(&meta_json);
            let meta_blk = meta
                .get("block_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let matches_block = if !meta_blk.is_empty() {
                meta_blk == request.block_id
            } else {
                block.is_some()
            };
            if !matches_block {
                continue;
            }
            let kind = meta
                .get("gloss_kind")
                .and_then(Value::as_str)
                .unwrap_or("refinement")
                .to_owned();
            let burst_id = meta.get("burst_id").and_then(Value::as_i64).unwrap_or(0);
            lineage.push(LineageEntry {
                lineage_id: id,
                burst_id,
                tx_id: block.as_ref().map_or(created_at.max(1), |b| b.updated_at),
                kind,
                before_text: String::new(),
                after_text: String::new(),
                summary,
                detail: meta,
                created_at,
            });
        }

        let mut burst_stmt = conn.prepare(&format!(
            "SELECT n.id, n.content, n.meta_json, n.created_at \
             FROM nodes n JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.parent_id = ?1 AND n.kind = 'snapshot' \
               AND json_extract(n.meta_json, '$.snapshot_role') = 'l2_burst' \
               AND {READABLE_PREDICATE} \
             ORDER BY CAST(json_extract(n.meta_json, '$.burst.burst_ord') AS INTEGER), n.created_at, n.id"
        ))?;
        let burst_rows = burst_stmt.query_map(params![request.doc_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        for row in burst_rows {
            let (id, summary, meta_json, created_at) = row?;
            let meta = parse_json_object(&meta_json);
            let Some(bobj) = meta.get("burst").and_then(Value::as_object) else {
                continue;
            };
            let blk = bobj
                .get("block_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let matches_block = if !blk.is_empty() {
                blk == request.block_id
            } else {
                block.is_some()
            };
            if !matches_block {
                continue;
            }
            let high_friction = bobj
                .get("high_friction")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let is_revision = bobj
                .get("is_revision")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let posture = bobj.get("posture").and_then(Value::as_str).unwrap_or("");
            if !high_friction && !is_revision && posture != "cut" {
                continue;
            }
            let ord = bobj.get("burst_ord").and_then(Value::as_i64).unwrap_or(0);
            let undo_count = bobj.get("undo_count").and_then(Value::as_u64).unwrap_or(0);
            let kind = if undo_count > 0 {
                "abandoned_branch"
            } else if posture == "cut" {
                "structural_cut"
            } else {
                "refinement"
            };
            let before_text = bobj
                .get("deleted_text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let after_text = bobj
                .get("inserted_text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            lineage.push(LineageEntry {
                lineage_id: id,
                burst_id: ord + 1,
                tx_id: block.as_ref().map_or(created_at.max(1), |b| b.updated_at),
                kind: kind.to_owned(),
                before_text,
                after_text,
                summary,
                detail: meta,
                created_at,
            });
        }
        lineage.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.lineage_id.cmp(&b.lineage_id))
        });
    }

    if block.is_none() && lineage.is_empty() {
        // Neither a live block nor history: indistinguishable from unknown.
        return Err(StoreError::PostNotFound(format!(
            "{}/{}",
            request.doc_id, request.block_id
        )));
    }

    let mut anchors: Vec<LineageAnchor> = Vec::new();
    if has_changes {
        let mut stmt = conn.prepare(
            "SELECT tx_id, heads_json, created_at FROM post_changes \
             WHERE post_id = ?1 ORDER BY tx_id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![request.doc_id, MAX_ANCHORS as i64], |row| {
            let heads: Vec<String> =
                serde_json::from_str(&row.get::<_, String>(1)?).unwrap_or_default();
            Ok(LineageAnchor {
                tx_id: row.get(0)?,
                head_hash: canonical_heads(&heads).head_hash,
                changed_at: row.get(2)?,
            })
        })?;
        for row in rows {
            anchors.push(row?);
        }
        anchors.reverse();
    } else if table_exists(conn, "v8_bursts")? {
        let mut stmt = conn.prepare(
            "SELECT burst_id, snapshot_json, created_at FROM v8_bursts \
             WHERE doc_id = ?1 AND (block_id = ?2 OR block_id = '') \
             ORDER BY t_start_hw_us DESC, burst_id DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![request.doc_id, request.block_id, MAX_ANCHORS as i64],
            |row| {
                let raw_snap: String = row.get(1)?;
                Ok(LineageAnchor {
                    tx_id: row.get(0)?,
                    head_hash: super::schema::sha256_hex(raw_snap.as_bytes()),
                    changed_at: row.get(2)?,
                })
            },
        )?;
        for row in rows {
            anchors.push(row?);
        }
        anchors.reverse();
    }

    // The current head is the live projection's; without one, the newest ledger head.
    let current_anchor = match &block {
        Some(block) => {
            let (kind, value) = resolve_write_anchor(conn, &request.doc_id, block)?;
            WriteAnchor {
                kind: kind.to_owned(),
                value,
                head_hash: block.head_hash.clone(),
            }
        }
        None => match anchors.last() {
            Some(latest) => WriteAnchor {
                kind: "tx_id".to_owned(),
                value: latest.tx_id,
                head_hash: latest.head_hash.clone(),
            },
            None => WriteAnchor {
                kind: "none".to_owned(),
                value: 0,
                head_hash: String::new(),
            },
        },
    };

    let mut legacy_tables = BTreeMap::new();
    legacy_tables.insert("lineage_nodes".to_owned(), has_lineage_table);
    legacy_tables.insert("post_changes".to_owned(), has_changes);

    Ok(NodeLineage {
        doc_id: request.doc_id.clone(),
        block_id: request.block_id.clone(),
        block: block.map(|block| LiveBlock {
            kind: block.kind,
            content: block.content,
            head_hash: block.head_hash,
            updated_at: block.updated_at,
        }),
        current_anchor,
        anchors,
        lineage,
        legacy_tables,
    })
}

// ---- get_recent_friction_events -----------------------------------------------------------

/// `get_recent_friction_events(doc_id, limit?)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrictionRequest {
    pub doc_id: String,
    /// 1..=100, default 20.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// The lineage classification attached to one burst.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrictionLineage {
    pub lineage_id: String,
    pub kind: String,
    pub summary: String,
}

/// One immutable `bursts` row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrictionEvent {
    pub burst_id: i64,
    pub node_id: String,
    pub tx_first: i64,
    pub tx_last: i64,
    pub t_start_hw_us: i64,
    pub t_end_hw_us: i64,
    pub close_reason: String,
    pub high_friction: bool,
    pub created_at: i64,
    /// The stored `stet.burst.v1` snapshot object (metrics only; `null` if unreadable).
    pub snapshot: Value,
    pub lineage: Vec<FrictionLineage>,
}

/// Result of `get_recent_friction_events`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrictionEvents {
    pub doc_id: String,
    pub limit: usize,
    /// `false` when the file has no `bursts` table (a fresh v8 vault).
    pub available: bool,
    /// Total bursts stored for the document.
    pub total: usize,
    /// Newest first.
    pub events: Vec<FrictionEvent>,
}

fn friction_in(conn: &Connection, request: &FrictionRequest) -> Result<FrictionEvents, StoreError> {
    require_readable(conn, &request.doc_id)?;
    let limit = request.limit.unwrap_or(20);
    let legacy_exists = table_exists(conn, "bursts")?;
    let legacy_total: i64 = if legacy_exists {
        conn.query_row(
            "SELECT count(*) FROM bursts WHERE post_id = ?1",
            params![request.doc_id],
            |row| row.get(0),
        )?
    } else {
        0
    };
    if legacy_total == 0 && table_exists(conn, "v8_bursts")? {
        let v8_total: i64 = conn.query_row(
            "SELECT count(*) FROM v8_bursts WHERE doc_id = ?1",
            params![request.doc_id],
            |row| row.get(0),
        )?;
        if v8_total > 0 {
            let mut stmt = conn.prepare(
                "SELECT burst_id, block_id, tx_first, tx_last, t_start_hw_us, t_end_hw_us, \
                        close_reason, high_friction, snapshot_json, created_at \
                 FROM v8_bursts WHERE doc_id = ?1 ORDER BY created_at DESC, burst_id DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![request.doc_id, limit as i64], |row| {
                Ok(FrictionEvent {
                    burst_id: row.get(0)?,
                    node_id: row.get(1)?,
                    tx_first: row.get(2)?,
                    tx_last: row.get(3)?,
                    t_start_hw_us: row.get(4)?,
                    t_end_hw_us: row.get(5)?,
                    close_reason: row.get(6)?,
                    high_friction: row.get::<_, i64>(7)? != 0,
                    created_at: row.get(9)?,
                    snapshot: parse_json_object(&row.get::<_, String>(8)?),
                    lineage: Vec::new(),
                })
            })?;
            let mut events: Vec<FrictionEvent> = rows.collect::<rusqlite::Result<_>>()?;
            if !events.is_empty() {
                let mut gloss_stmt = conn.prepare(&format!(
                    "SELECT n.id, n.content, n.meta_json \
                     FROM nodes n JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.parent_id = ?1 AND n.kind = 'trace_gloss' \
                       AND {READABLE_PREDICATE} \
                     ORDER BY n.created_at, n.id"
                ))?;
                let gloss_rows = gloss_stmt.query_map(params![request.doc_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?;
                for row in gloss_rows {
                    let (gid, summary, meta_json) = row?;
                    let meta = parse_json_object(&meta_json);
                    let kind = meta
                        .get("gloss_kind")
                        .and_then(Value::as_str)
                        .unwrap_or("refinement")
                        .to_owned();
                    if let Some(bid) = meta.get("burst_id").and_then(Value::as_i64) {
                        if let Some(ev) = events.iter_mut().find(|e| e.burst_id == bid) {
                            ev.lineage.push(FrictionLineage {
                                lineage_id: gid,
                                kind,
                                summary,
                            });
                        }
                    } else if let Some(blk) = meta.get("block_id").and_then(Value::as_str) {
                        if let Some(ev) = events
                            .iter_mut()
                            .find(|e| e.high_friction && e.node_id == blk)
                        {
                            ev.lineage.push(FrictionLineage {
                                lineage_id: gid,
                                kind,
                                summary,
                            });
                        }
                    }
                }
            }
            return Ok(FrictionEvents {
                doc_id: request.doc_id.clone(),
                limit,
                available: true,
                total: v8_total.max(0) as usize,
                events,
            });
        }
    }
    if !legacy_exists {
        return Ok(FrictionEvents {
            doc_id: request.doc_id.clone(),
            limit,
            available: false,
            total: 0,
            events: Vec::new(),
        });
    }
    let has_lineage = table_exists(conn, "lineage_nodes")?;
    let total = legacy_total;
    let mut stmt = conn.prepare(
        "SELECT burst_id, node_id, tx_first, tx_last, t_start_hw_us, t_end_hw_us, \
                close_reason, high_friction, snapshot_json, created_at \
         FROM bursts WHERE post_id = ?1 ORDER BY created_at DESC, burst_id DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![request.doc_id, limit as i64], |row| {
        Ok(FrictionEvent {
            burst_id: row.get(0)?,
            node_id: row.get(1)?,
            tx_first: row.get(2)?,
            tx_last: row.get(3)?,
            t_start_hw_us: row.get(4)?,
            t_end_hw_us: row.get(5)?,
            close_reason: row.get(6)?,
            high_friction: row.get::<_, i64>(7)? != 0,
            created_at: row.get(9)?,
            snapshot: parse_json_object(&row.get::<_, String>(8)?),
            lineage: Vec::new(),
        })
    })?;
    let mut events: Vec<FrictionEvent> = rows.collect::<rusqlite::Result<_>>()?;
    if has_lineage && !events.is_empty() {
        let placeholders = vec!["?"; events.len()].join(", ");
        let sql = format!(
            "SELECT lineage_id, burst_id, kind, summary FROM lineage_nodes \
             WHERE post_id = ? AND burst_id IN ({placeholders}) ORDER BY created_at, lineage_id"
        );
        let mut bound: Vec<SqlValue> = vec![SqlValue::from(request.doc_id.clone())];
        bound.extend(events.iter().map(|event| SqlValue::from(event.burst_id)));
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(bound), |row| {
            Ok((
                row.get::<_, i64>(1)?,
                FrictionLineage {
                    lineage_id: row.get(0)?,
                    kind: row.get(2)?,
                    summary: row.get(3)?,
                },
            ))
        })?;
        for row in rows {
            let (burst_id, entry) = row?;
            if let Some(event) = events.iter_mut().find(|e| e.burst_id == burst_id) {
                event.lineage.push(entry);
            }
        }
    }
    Ok(FrictionEvents {
        doc_id: request.doc_id.clone(),
        limit,
        available: true,
        total: total.max(0) as usize,
        events,
    })
}

// ---- get_taste_profile --------------------------------------------------------------------

/// One `taste_snapshots` row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasteSnapshotOut {
    pub snapshot_id: String,
    pub scope: String,
    pub scope_ref: String,
    pub schema: String,
    pub algorithm_version: String,
    pub corpus_watermark: String,
    pub created_at: i64,
    /// The parsed `profile_json` object.
    pub profile: Value,
}

/// One active `taste_rules` row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasteRuleOut {
    pub rule_id: String,
    pub scope: String,
    pub scope_ref: String,
    pub polarity: String,
    pub instruction: String,
    pub created_at: i64,
}

/// Evidence counts per `(kind, polarity)` over the whole corpus.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasteEvidenceCount {
    pub kind: String,
    pub polarity: String,
    pub count: usize,
}

/// One cited `taste_evidence` row. Post-linked fields appear only when the post is visible.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasteEvidenceCited {
    pub evidence_id: String,
    pub kind: String,
    pub polarity: String,
    pub scope: String,
    pub origin: String,
    pub observed_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_id: Option<i64>,
}

/// Result of `get_taste_profile`.
/// Unpinned, deterministically surfaced candidate negative-space taste pattern derived from
/// readable `dpo_pairs` (`chat_rejection`, `chat_refinement`, `ai_rejection`, `human_edit_of_ai`).
/// Always carries `status = "proposed"` — NEVER silently pinned into human `taste_rules`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CandidateTasteRule {
    pub status: String,
    pub polarity: String,
    pub instruction: String,
    pub signal_source: String,
    pub weight: f64,
    pub evidence_node_id: String,
    pub dpo_pair_id: String,
    pub observed_at: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TasteProfile {
    /// `true` when a global snapshot exists.
    pub available: bool,
    /// Latest global snapshot.
    pub global: Option<TasteSnapshotOut>,
    /// Latest snapshot per project/document scope (document scopes only when visible).
    pub scoped: Vec<TasteSnapshotOut>,
    /// Active pinned human rules (document-scoped rules only when the document is visible).
    pub rules: Vec<TasteRuleOut>,
    /// Unpinned (`status = "proposed"`) negative-space taste candidates derived from readable
    /// `dpo_pairs` contrasts (never silently pinned into `rules`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidate_negative_space_rules: Vec<CandidateTasteRule>,
    pub evidence_counts: Vec<TasteEvidenceCount>,
    pub evidence_cited: Vec<TasteEvidenceCited>,
    pub legacy_tables: BTreeMap<String, bool>,
}

fn is_editorial_taste_directive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "don't ",
        "dont ",
        "do not ",
        "drop ",
        "skip ",
        "avoid ",
        "never ",
        "stop ",
        "cut ",
        "remove ",
        "em-dash",
        "em dash",
        "shorter",
        "half the length",
        "too long",
        "too formal",
        "too stiff",
        "my voice",
        "flavor",
        "plain language",
        "plain english",
        "tone",
        "instead of",
        "forget the",
        "less ",
        "no ",
    ]
    .iter()
    .any(|cue| lower.contains(cue))
}

fn bound_taste_instruction(text: &str, max_chars: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        flat
    } else {
        let mut s: String = flat.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

fn taste_in(conn: &Connection) -> Result<TasteProfile, StoreError> {
    let visible = readable_nodes(conn)?;
    let has_snapshots = table_exists(conn, "taste_snapshots")?;
    let has_rules = table_exists(conn, "taste_rules")?;
    let has_evidence = table_exists(conn, "taste_evidence")?;

    let mut snapshots: Vec<TasteSnapshotOut> = Vec::new();
    if has_snapshots {
        let mut stmt = conn.prepare(
            "SELECT snapshot_id, scope, scope_ref, schema, algorithm_version, \
                    corpus_watermark, profile_json, created_at \
             FROM taste_snapshots ORDER BY created_at DESC, snapshot_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(TasteSnapshotOut {
                snapshot_id: row.get(0)?,
                scope: row.get(1)?,
                scope_ref: row.get(2)?,
                schema: row.get(3)?,
                algorithm_version: row.get(4)?,
                corpus_watermark: row.get(5)?,
                profile: parse_json_object(&row.get::<_, String>(6)?),
                created_at: row.get(7)?,
            })
        })?;
        for row in rows {
            snapshots.push(row?);
        }
    }
    let global = snapshots.iter().find(|s| s.scope == "global").cloned();
    let mut seen_scopes: BTreeSet<(String, String)> = BTreeSet::new();
    let scoped: Vec<TasteSnapshotOut> = snapshots
        .iter()
        .filter(|snapshot| snapshot.scope != "global")
        // A document-scoped row names a document; cite it only when that document is visible.
        .filter(|snapshot| {
            snapshot.scope != "document" || visible.contains_key(&snapshot.scope_ref)
        })
        .filter(|snapshot| seen_scopes.insert((snapshot.scope.clone(), snapshot.scope_ref.clone())))
        .take(50)
        .cloned()
        .collect();

    let mut rules: Vec<TasteRuleOut> = Vec::new();
    if has_rules {
        let mut stmt = conn.prepare(
            "SELECT rule_id, scope, scope_ref, polarity, instruction, created_at \
             FROM taste_rules WHERE active = 1 ORDER BY scope, scope_ref, rule_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(TasteRuleOut {
                rule_id: row.get(0)?,
                scope: row.get(1)?,
                scope_ref: row.get(2)?,
                polarity: row.get(3)?,
                instruction: row.get(4)?,
                created_at: row.get(5)?,
            })
        })?;
        for row in rows {
            let rule = row?;
            if rule.scope == "document" && !visible.contains_key(&rule.scope_ref) {
                continue;
            }
            rules.push(rule);
        }
    }

    let mut evidence_count_map: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut evidence_cited: Vec<TasteEvidenceCited> = Vec::new();
    let mut existing_evidence_card_ids: BTreeSet<String> = BTreeSet::new();
    if has_evidence {
        let mut stmt = conn.prepare(
            "SELECT te.kind, te.polarity, count(*) \
             FROM taste_evidence te \
             LEFT JOIN node_effective_visibility ev ON ev.node_id = te.post_id \
             LEFT JOIN node_effective_visibility ev_scope \
               ON te.scope = 'document' AND ev_scope.node_id = te.scope_ref \
             WHERE COALESCE(ev.effective_visibility, 'public') <> 'vault_only' \
               AND COALESCE(ev_scope.effective_visibility, 'public') <> 'vault_only' \
             GROUP BY te.kind, te.polarity ORDER BY te.kind, te.polarity",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?.max(0) as usize,
            ))
        })?;
        for row in rows {
            let (kind, polarity, count) = row?;
            *evidence_count_map.entry((kind, polarity)).or_default() += count;
        }
        let mut card_stmt = conn.prepare(
            "SELECT json_extract(detail_json, '$.card_id') FROM taste_evidence \
             WHERE json_extract(detail_json, '$.card_id') IS NOT NULL",
        )?;
        let card_rows = card_stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in card_rows {
            existing_evidence_card_ids.insert(row?);
        }
        let mut stmt = conn.prepare(
            "SELECT evidence_id, kind, polarity, scope, scope_ref, subject, post_id, \
                    node_id, tx_id, origin, observed_at \
             FROM taste_evidence ORDER BY observed_at DESC, evidence_id LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![(MAX_CITED_EVIDENCE * 4) as i64], |row| {
            Ok((
                TasteEvidenceCited {
                    evidence_id: row.get(0)?,
                    kind: row.get(1)?,
                    polarity: row.get(2)?,
                    scope: row.get(3)?,
                    origin: row.get(9)?,
                    observed_at: row.get(10)?,
                    subject: None,
                    post_id: None,
                    node_id: None,
                    tx_id: None,
                },
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<i64>>(8)?,
            ))
        })?;
        for row in rows {
            let (mut cited, scope_ref, subject, post_id, node_id, tx_id) = row?;
            // Visibility decides what may be cited: a hidden post drops the row, a hidden
            // document scope drops it too.
            let linked_visible = match &post_id {
                Some(post_id) => visible.contains_key(post_id),
                None => true,
            };
            let scope_visible = cited.scope != "document" || visible.contains_key(&scope_ref);
            if !linked_visible || !scope_visible {
                continue;
            }
            cited.subject = subject;
            cited.post_id = post_id;
            cited.node_id = node_id;
            cited.tx_id = tx_id;
            evidence_cited.push(cited);
            if evidence_cited.len() >= MAX_CITED_EVIDENCE {
                break;
            }
        }
    }

    // Fold readable `dpo_pairs` (including chat-derived `chat_rejection` / `chat_refinement`)
    // into evidence counts/citations and unpinned `candidate_negative_space_rules` (strictly
    // `status = "proposed"`, never pinned into `rules`, and strictly fail-closed on `vault_only`).
    let mut candidate_negative_space_rules: Vec<CandidateTasteRule> = Vec::new();
    if table_exists(conn, "dpo_pairs")? {
        let has_card_col: i64 = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('dpo_pairs') WHERE name = 'card_id')",
            [],
            |r| r.get(0),
        )?;
        let card_expr = if has_card_col != 0 { "card_id" } else { "NULL" };
        let sql = format!(
            "SELECT id, meme_or_node_id, prompt_context, preferred_text, signal_source, \
                    weight, created_at, {card_expr} \
             FROM dpo_pairs ORDER BY created_at DESC, id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, f64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, Option<String>>(7)?,
            ))
        })?;
        let mut candidate_pool: Vec<(bool, f64, i64, CandidateTasteRule)> = Vec::new();
        for row in rows {
            let (
                dpo_id,
                target_id,
                prompt_context,
                preferred_text,
                signal_source,
                weight,
                created_at,
                card_id,
            ) = row?;
            if !visible.contains_key(&target_id) {
                continue;
            }
            let already_in_taste_evidence = card_id
                .as_deref()
                .is_some_and(|cid| existing_evidence_card_ids.contains(cid));
            if !already_in_taste_evidence {
                let (kind, polarity, origin) = match signal_source.as_str() {
                    "ai_rejection" | "chat_rejection" => ("rejection", "negative", "ai"),
                    "human_edit_of_ai" | "chat_refinement" => ("revision", "positive", "human"),
                    "branch_prune" => ("revision", "negative", "human"),
                    _ => ("revision", "positive", "human"),
                };
                *evidence_count_map
                    .entry((kind.to_owned(), polarity.to_owned()))
                    .or_default() += 1;
                if evidence_cited.len() < MAX_CITED_EVIDENCE {
                    evidence_cited.push(TasteEvidenceCited {
                        evidence_id: format!("dpo:{dpo_id}"),
                        kind: kind.to_owned(),
                        polarity: polarity.to_owned(),
                        scope: "global".to_owned(),
                        origin: origin.to_owned(),
                        observed_at: created_at,
                        subject: Some(signal_source.clone()),
                        post_id: Some(target_id.clone()),
                        node_id: Some("root".to_owned()),
                        tx_id: Some(created_at.max(1)),
                    });
                }
            }

            if matches!(
                signal_source.as_str(),
                "chat_rejection" | "chat_refinement" | "ai_rejection" | "human_edit_of_ai"
            ) {
                let directive_hit = is_editorial_taste_directive(&preferred_text)
                    || is_editorial_taste_directive(&prompt_context);
                let polarity =
                    if matches!(signal_source.as_str(), "chat_rejection" | "ai_rejection") {
                        "avoid"
                    } else {
                        "prefer"
                    };
                let instruction = bound_taste_instruction(&preferred_text, 180);
                if instruction.chars().count() >= 12 {
                    candidate_pool.push((
                        directive_hit,
                        weight,
                        created_at,
                        CandidateTasteRule {
                            status: "proposed".to_owned(),
                            polarity: polarity.to_owned(),
                            instruction,
                            signal_source,
                            weight: round4(weight),
                            evidence_node_id: target_id,
                            dpo_pair_id: dpo_id,
                            observed_at: created_at,
                        },
                    ));
                }
            }
        }
        candidate_pool.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.3.dpo_pair_id.cmp(&b.3.dpo_pair_id))
        });
        let mut seen_instr: BTreeSet<String> = BTreeSet::new();
        for (_, _, _, cand) in candidate_pool {
            let key = cand.instruction.to_ascii_lowercase();
            if seen_instr.insert(key) {
                candidate_negative_space_rules.push(cand);
                if candidate_negative_space_rules.len() >= 12 {
                    break;
                }
            }
        }
    }

    let evidence_counts: Vec<TasteEvidenceCount> = evidence_count_map
        .into_iter()
        .map(|((kind, polarity), count)| TasteEvidenceCount {
            kind,
            polarity,
            count,
        })
        .collect();

    let mut legacy_tables = BTreeMap::new();
    legacy_tables.insert("taste_snapshots".to_owned(), has_snapshots);
    legacy_tables.insert("taste_rules".to_owned(), has_rules);
    legacy_tables.insert("taste_evidence".to_owned(), has_evidence);

    Ok(TasteProfile {
        available: global.is_some(),
        global,
        scoped,
        rules,
        candidate_negative_space_rules,
        evidence_counts,
        evidence_cited,
        legacy_tables,
    })
}

// ---- get_cognitive_profile ----------------------------------------------------------------

/// `get_cognitive_profile(scope, pubkey?)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CognitiveProfileRequest {
    pub scope: ProfileScope,
    /// Required for `peer`, forbidden for `self`.
    #[serde(default)]
    pub pubkey: Option<String>,
}

/// Whose profile: the vault owner (`self`) or a named actor (`peer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProfileScope {
    #[serde(rename = "self")]
    Own,
    #[serde(rename = "peer")]
    Peer,
}

/// One deterministic claim with the ids it was computed from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileClaim {
    pub claim: String,
    pub cited_nodes: Vec<String>,
    pub cited_arrows: Vec<String>,
    pub metric: Value,
}

/// The metrics behind the claims.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileMetrics {
    pub visible_nodes: usize,
    pub nodes_by_kind: BTreeMap<String, usize>,
    pub visible_content_chars: usize,
    pub first_visible_at: Option<i64>,
    pub last_visible_at: Option<i64>,
    pub arrows_authored: usize,
    pub arrows_by_status: BTreeMap<String, usize>,
    pub arrows_by_role: BTreeMap<String, usize>,
    pub arrows_by_type: BTreeMap<String, usize>,
    pub witness_rows: usize,
    pub witness_session_days: usize,
    pub survived_witnesses: usize,
    pub not_survived_witnesses: usize,
    pub derived_children: usize,
}

/// One witness-cited empirical axis in `SPEC.md` §8.2 (`get_cognitive_profile.axes`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CognitiveAxis {
    pub score: f64,
    pub posture: String,
    pub summary: String,
    pub sample_size: usize,
    pub cited_nodes: Vec<String>,
    pub cited_arrows: Vec<String>,
}

/// The five empirical, witness-cited cognitive axes (`SPEC.md` §8.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CognitiveAxes {
    pub divergence_vs_convergence: CognitiveAxis,
    pub epistemic_friction: CognitiveAxis,
    pub editorial_instinct: CognitiveAxis,
    pub ai_posture: CognitiveAxis,
    pub temporal_plasticity: CognitiveAxis,
}

/// Result of `get_cognitive_profile`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CognitiveProfile {
    pub scope: String,
    pub pubkey: String,
    pub actor: Actor,
    /// `stage1_deterministic`: computed from stored rows only, no model involved.
    pub stage: String,
    pub metrics: ProfileMetrics,
    pub axes: CognitiveAxes,
    #[serde(default)]
    pub ai_posture_by_model: BTreeMap<String, super::posture::ModelAiPosture>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_filter: Option<String>,
    pub claims: Vec<ProfileClaim>,
    pub limits: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
fn build_five_cognitive_axes(
    conn: &Connection,
    actor: &Actor,
    my_nodes: &[&Node],
    citable_arrows: &[Arrow],
    all_arrows: &[Arrow],
    arrow_endpoints: &BTreeMap<String, (String, String)>,
    metrics: &ProfileMetrics,
    visible: &BTreeMap<String, Node>,
    all_node_ids: &BTreeSet<String>,
) -> Result<CognitiveAxes, StoreError> {
    let my_node_ids: BTreeSet<&str> = my_nodes.iter().map(|n| n.id.as_str()).collect();

    // 1. Divergence vs Convergence (`[-1.0, 1.0]`): explicit forks/contradictions and *novel*
    //    meme introductions vs syntheses/supersessions, recurring meme reuse, and promoted motifs.
    //    Reusing an existing `#meme` across another document is convergence, not branching.
    let mut div_arrows: Vec<String> = Vec::new();
    let mut conv_arrows: Vec<String> = Vec::new();
    let mut seen_tagged_targets: BTreeSet<&str> = BTreeSet::new();
    for arrow in citable_arrows {
        match arrow.arrow_type {
            ArrowType::ForksFrom | ArrowType::Contradicts => {
                div_arrows.push(arrow.id.clone());
            }
            ArrowType::TaggedWith => {
                if seen_tagged_targets.insert(arrow.target_id.as_str()) {
                    div_arrows.push(arrow.id.clone());
                } else {
                    conv_arrows.push(arrow.id.clone());
                }
            }
            ArrowType::Merges
            | ArrowType::Synthesizes
            | ArrowType::Abstracts
            | ArrowType::CompilesFrom
            | ArrowType::Supersedes
            | ArrowType::Distills => {
                conv_arrows.push(arrow.id.clone());
            }
            _ => {}
        }
    }
    let mut div_nodes: Vec<String> = Vec::new();
    let mut conv_nodes: Vec<String> = Vec::new();
    for node in my_nodes {
        match node.kind {
            NodeKind::Meme if !seen_tagged_targets.contains(node.id.as_str()) => {
                div_nodes.push(node.id.clone());
            }
            NodeKind::Motif => {
                conv_nodes.push(node.id.clone());
            }
            _ => {}
        }
    }
    let div_total = div_arrows.len() + div_nodes.len();
    let conv_total = conv_arrows.len() + conv_nodes.len();
    let dc_sample = div_total + conv_total;
    let dc_score = if dc_sample == 0 {
        0.0
    } else {
        round4(((div_total as f64 - conv_total as f64) / dc_sample as f64).clamp(-1.0, 1.0))
    };
    let dc_posture = if dc_sample == 0 {
        "insufficient_signal"
    } else if dc_score > 0.15 {
        "divergent"
    } else if dc_score < -0.15 {
        "convergent"
    } else {
        "balanced"
    };
    let divergence_vs_convergence = CognitiveAxis {
        score: dc_score,
        posture: dc_posture.to_owned(),
        summary: format!(
            "{div_total} exploratory/novel-meme signal(s) vs {conv_total} convergent/reuse signal(s)"
        ),
        sample_size: dc_sample,
        cited_nodes: cite(div_nodes.into_iter().chain(conv_nodes)),
        cited_arrows: cite(div_arrows.into_iter().chain(conv_arrows)),
    };

    // 2. Epistemic Friction (`[0.0, 1.0]`): high-friction L2 bursts / trace glosses and
    //    contradiction/rejection/supersession/fork density over *instrumented* units only.
    //    Plain imported `turn_user` prompts and static `block` rows carry no L2 burst telemetry
    //    and must not dilute the denominator.
    let mut friction_nodes: Vec<String> = Vec::new();
    let mut burst_units = 0usize;
    for node in my_nodes {
        match node.kind {
            NodeKind::TraceGloss => {
                burst_units += 1;
                friction_nodes.push(node.id.clone());
            }
            NodeKind::Snapshot => {
                let meta = parse_json_object(&node.meta_json);
                if meta.get("snapshot_role").and_then(Value::as_str) == Some("l2_burst") {
                    burst_units += 1;
                    let hf = meta
                        .get("burst")
                        .and_then(|b| b.get("high_friction"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let rev = meta
                        .get("burst")
                        .and_then(|b| b.get("is_revision"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if hf || rev {
                        friction_nodes.push(node.id.clone());
                    }
                }
            }
            NodeKind::TurnUser => {
                let meta = parse_json_object(&node.meta_json);
                if let Some(ts) = meta.get("trace_stats").and_then(Value::as_object) {
                    let bursts = ts
                        .get("burst_count")
                        .and_then(Value::as_u64)
                        .or_else(|| {
                            meta.get("trace")
                                .and_then(|t| t.get("burst_count"))
                                .and_then(Value::as_u64)
                        })
                        .unwrap_or(0);
                    let typed = ts.get("typed_chars").and_then(Value::as_u64).unwrap_or(0);
                    if bursts > 0 || typed > 0 {
                        burst_units += 1;
                        let hf = ts
                            .get("high_friction_bursts")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let del = ts.get("deleted_chars").and_then(Value::as_u64).unwrap_or(0);
                        let rbreaks = ts.get("rhythm_breaks").and_then(Value::as_u64).unwrap_or(0);
                        let stalls = ts.get("stall_gaps").and_then(Value::as_u64).unwrap_or(0);
                        if hf >= 1 || del >= 6 || rbreaks >= 3 || stalls >= 2 {
                            friction_nodes.push(node.id.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let mut friction_arrows: Vec<String> = Vec::new();
    let mut epistemic_arrow_units = 0usize;
    for arrow in citable_arrows {
        if super::posture::is_conversational_stance_arrow(arrow, visible) {
            continue;
        }
        match arrow.arrow_type {
            ArrowType::Contradicts
            | ArrowType::Rejects
            | ArrowType::Supersedes
            | ArrowType::ForksFrom => {
                epistemic_arrow_units += 1;
                friction_arrows.push(arrow.id.clone());
            }
            ArrowType::Supports
            | ArrowType::Prefers
            | ArrowType::Synthesizes
            | ArrowType::Abstracts
            | ArrowType::Merges => {
                epistemic_arrow_units += 1;
            }
            ArrowType::Namespaced(ref name) if arrow.role == ArrowRole::Associative => {
                epistemic_arrow_units += 1;
                let lower = name.to_ascii_lowercase();
                if lower.ends_with(":objection_to")
                    || lower.ends_with(":contradicts")
                    || lower.ends_with(":refines")
                    || lower.ends_with(":rejects")
                {
                    friction_arrows.push(arrow.id.clone());
                }
            }
            _ => {}
        }
    }
    let conv_stances_for_friction = super::posture::collect_conversational_stances_in(
        conn,
        all_arrows,
        visible,
        all_node_ids,
        arrow_endpoints,
        Some(&actor.pubkey),
        None,
    )?;
    let mut proposed_chat_friction = 0usize;
    let mut proposed_chat_total = 0usize;
    for st in conv_stances_for_friction {
        epistemic_arrow_units += 1;
        if st.is_proposed {
            proposed_chat_total += 1;
        }
        if matches!(
            st.kind,
            super::posture::ConversationalStanceKind::Rejected
                | super::posture::ConversationalStanceKind::Refined
        ) {
            if st.is_proposed {
                proposed_chat_friction += 1;
            }
            friction_arrows.push(st.arrow_id);
        }
    }
    let ef_sample = burst_units + epistemic_arrow_units;
    let ef_signals = friction_nodes.len() + friction_arrows.len();
    let ef_score = if ef_sample == 0 {
        0.0
    } else {
        round4((ef_signals as f64 / ef_sample as f64).clamp(0.0, 1.0))
    };
    let ef_posture = if ef_sample == 0 {
        "insufficient_signal"
    } else if ef_score >= 0.45 {
        "high_friction_deliberate"
    } else if ef_score >= 0.15 {
        "measured_revision"
    } else {
        "low_friction_fluent"
    };
    let ef_summary = if proposed_chat_total > 0 {
        let canon_or_burst_friction = ef_signals.saturating_sub(proposed_chat_friction);
        format!(
            "{ef_signals} friction/revision witness(es) ({canon_or_burst_friction} canon/burst, {proposed_chat_friction} proposed>=0.80 chat rejects/refines) across {ef_sample} instrumented burst/epistemic unit(s) ({proposed_chat_total} proposed>=0.80 chat stances)"
        )
    } else {
        format!(
            "{ef_signals} friction/revision witness(es) across {ef_sample} instrumented burst/epistemic unit(s)"
        )
    };
    let epistemic_friction = CognitiveAxis {
        score: ef_score,
        posture: ef_posture.to_owned(),
        summary: ef_summary,
        sample_size: ef_sample,
        cited_nodes: cite(friction_nodes.into_iter()),
        cited_arrows: cite(friction_arrows.into_iter()),
    };

    // 3. Editorial Instinct (`[0.0, 1.0]`): negative-space cuts, superseded versions, and DPO rewrites.
    let supersedes_arrows: Vec<String> = citable_arrows
        .iter()
        .filter(|a| a.arrow_type == ArrowType::Supersedes || a.status == ArrowStatus::Pruned)
        .map(|a| a.id.clone())
        .collect();
    let mut dpo_editorial_nodes: Vec<String> = Vec::new();
    if table_exists(conn, "dpo_pairs")? {
        let mut stmt = conn.prepare(
            "SELECT meme_or_node_id, signal_source FROM dpo_pairs ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (nid, src) = row?;
            if visible.contains_key(&nid)
                && my_node_ids.contains(nid.as_str())
                && matches!(src.as_str(), "burst_rewrite" | "branch_prune")
            {
                dpo_editorial_nodes.push(nid);
            }
        }
    }
    let editorial_cuts =
        metrics.not_survived_witnesses + supersedes_arrows.len() + dpo_editorial_nodes.len();
    let editorial_sample =
        metrics.witness_rows + supersedes_arrows.len() + dpo_editorial_nodes.len();
    let ei_score = if editorial_sample == 0 {
        0.0
    } else {
        round4((editorial_cuts as f64 / editorial_sample as f64).clamp(0.0, 1.0))
    };
    let ei_posture = if ei_score >= 0.40 {
        "aggressive_sculptor"
    } else if ei_score >= 0.10 {
        "selective_editor"
    } else {
        "additive_drafter"
    };
    let editorial_instinct = CognitiveAxis {
        score: ei_score,
        posture: ei_posture.to_owned(),
        summary: format!(
            "{editorial_cuts} pruning/superseding/rewrite signal(s) out of {editorial_sample} witnessed step(s)"
        ),
        sample_size: editorial_sample,
        cited_nodes: cite(dpo_editorial_nodes.into_iter()),
        cited_arrows: cite(supersedes_arrows.clone().into_iter()),
    };

    // 4. AI Posture (`[-1.0, 1.0]`): empirical human-vs-AI override/rejection vs adoption/delegation
    //    signals across all derived non-human actors (consistent with `ai_posture_by_model`),
    //    never counting raw human `turn_user` prompts as AI overrides.
    let ai_counts = super::posture::compute_aggregate_ai_posture_in(
        conn,
        &actor.pubkey,
        actor.author_role == AuthorRole::Human,
        visible,
        all_node_ids,
    )?;
    let sovereign_weight = ai_counts.cards_dismissed
        + ai_counts.cards_modified
        + ai_counts.arrows_pruned
        + ai_counts.unlinked_dpo_overrides
        + ai_counts.stance_rejected
        + ai_counts.stance_refined;
    let delegation_weight = ai_counts.cards_accepted
        + ai_counts.arrows_canon
        + ai_counts.turns_or_blocks
        + ai_counts.stance_endorsed;
    let ai_sample = sovereign_weight + delegation_weight;
    let ai_score = if ai_sample == 0 {
        0.0
    } else {
        round4(
            ((sovereign_weight as f64 - delegation_weight as f64) / ai_sample as f64)
                .clamp(-1.0, 1.0),
        )
    };
    let ai_posture_label = if ai_sample == 0 {
        "insufficient_signal"
    } else if ai_score > 0.25 {
        "sovereign_skeptical"
    } else if ai_score < -0.25 {
        "collaborative_delegator"
    } else {
        "calibrated_operator"
    };
    let ai_posture = CognitiveAxis {
        score: ai_score,
        posture: ai_posture_label.to_owned(),
        summary: format!(
            "{sovereign_weight} override/rejection signal(s) ({} dismissed, {} modified, {} pruned, {} dpo, {} chat rejects [{} proposed>=0.80], {} chat refines [{} proposed>=0.80]) vs {delegation_weight} delegation/adoption signal(s) ({} accepted, {} canon arrows, {} ai blocks, {} chat endorses [{} proposed>=0.80])",
            ai_counts.cards_dismissed,
            ai_counts.cards_modified,
            ai_counts.arrows_pruned,
            ai_counts.unlinked_dpo_overrides,
            ai_counts.stance_rejected,
            ai_counts.proposed_stance_rejected,
            ai_counts.stance_refined,
            ai_counts.proposed_stance_refined,
            ai_counts.cards_accepted,
            ai_counts.arrows_canon,
            ai_counts.turns_or_blocks,
            ai_counts.stance_endorsed,
            ai_counts.proposed_stance_endorsed,
        ),
        sample_size: ai_sample,
        cited_nodes: ai_counts.cited_nodes,
        cited_arrows: ai_counts.cited_arrows,
    };

    // 5. Temporal Plasticity (`[0.0, 1.0]`): smooth Michaelis-Menten horizon saturation
    //    (half-max at 30 active witness days) plus semantic belief-revision turnover rate
    //    (half-max at 25% turnover), avoiding trivial saturation at 4 days / 4 arrows.
    let semantic_arrow_count = citable_arrows
        .iter()
        .filter(|a| a.role != ArrowRole::Structural && a.arrow_type != ArrowType::RepliesTo)
        .count();
    let temporal_arrows: Vec<String> = citable_arrows
        .iter()
        .filter(|a| {
            a.arrow_type == ArrowType::Supersedes
                || (a.valid_until.is_some()
                    && a.role != ArrowRole::Structural
                    && a.arrow_type != ArrowType::RepliesTo)
        })
        .map(|a| a.id.clone())
        .collect();
    let days_after_first = metrics.witness_session_days.saturating_sub(1) as f64;
    let horizon_factor = 0.5 * (days_after_first / (days_after_first + 30.0));
    let revision_factor = if temporal_arrows.is_empty() {
        0.0
    } else {
        let rev_ratio = temporal_arrows.len() as f64
            / semantic_arrow_count.max(temporal_arrows.len()).max(1) as f64;
        0.5 * (rev_ratio / (rev_ratio + 0.25))
    };
    let tp_score = round4((horizon_factor + revision_factor).clamp(0.0, 1.0));
    let tp_posture = if tp_score >= 0.50 {
        "long_horizon_iterative"
    } else if tp_score >= 0.15 {
        "episodic_reviser"
    } else {
        "single_session_snapshot"
    };
    let endpoint_nodes: Vec<String> = match (metrics.first_visible_at, metrics.last_visible_at) {
        (Some(first), Some(last)) => my_nodes
            .iter()
            .filter(|n| n.created_at == first || n.created_at == last)
            .map(|n| n.id.clone())
            .collect(),
        _ => Vec::new(),
    };
    let temporal_plasticity = CognitiveAxis {
        score: tp_score,
        posture: tp_posture.to_owned(),
        summary: format!(
            "{} distinct witness session day(s) and {} temporal superseding/retired semantic arrow(s) across {} semantic arrow(s)",
            metrics.witness_session_days,
            temporal_arrows.len(),
            semantic_arrow_count.max(temporal_arrows.len())
        ),
        sample_size: metrics.witness_session_days + temporal_arrows.len(),
        cited_nodes: cite(endpoint_nodes.into_iter()),
        cited_arrows: cite(temporal_arrows.into_iter()),
    };

    Ok(CognitiveAxes {
        divergence_vs_convergence,
        epistemic_friction,
        editorial_instinct,
        ai_posture,
        temporal_plasticity,
    })
}

fn cognitive_in(
    conn: &Connection,
    scope: ProfileScope,
    pubkey: &str,
    model_filter: Option<&str>,
) -> Result<CognitiveProfile, McpToolError> {
    let actor: Actor = match scope {
        ProfileScope::Own => conn
            .query_row(
                "SELECT a.pubkey, a.author_role, a.key_origin, a.operator_key, a.display_name, \
                        a.created_at \
                 FROM actors a JOIN vault_identity v ON v.root_pubkey = a.pubkey WHERE v.id = 1",
                [],
                super::row_to_actor,
            )
            .map_err(|_| StoreError::Internal("root identity row is missing its actor".into()))?,
        ProfileScope::Peer => super::actor_in_tx(conn, pubkey)?.ok_or_else(|| {
            McpToolError::PeerUnavailable(format!("pubkey {pubkey} is not an actor of this vault"))
        })?,
    };
    let pubkey = actor.pubkey.clone();
    let hidden_project_ids: BTreeSet<String> = if super::project::project_tables_exist(conn)? {
        let mut pstmt =
            conn.prepare("SELECT node_id FROM v8_project_nodes WHERE thought_field_visible = 0")?;
        let prows = pstmt.query_map([], |r| r.get::<_, String>(0))?;
        prows.collect::<rusqlite::Result<BTreeSet<_>>>()?
    } else {
        BTreeSet::new()
    };
    let mut visible = readable_nodes(conn)?;
    visible.retain(|id, _| !hidden_project_ids.contains(id));
    let all_node_ids: BTreeSet<String> = {
        let mut stmt = conn.prepare("SELECT id FROM nodes")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    let mut metrics = ProfileMetrics {
        visible_nodes: 0,
        nodes_by_kind: BTreeMap::new(),
        visible_content_chars: 0,
        first_visible_at: None,
        last_visible_at: None,
        arrows_authored: 0,
        arrows_by_status: BTreeMap::new(),
        arrows_by_role: BTreeMap::new(),
        arrows_by_type: BTreeMap::new(),
        witness_rows: 0,
        witness_session_days: 0,
        survived_witnesses: 0,
        not_survived_witnesses: 0,
        derived_children: 0,
    };
    let mut my_nodes: Vec<&Node> = visible
        .values()
        .filter(|node| node.author_pubkey == pubkey)
        .collect();
    my_nodes.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    for node in &my_nodes {
        metrics.visible_nodes += 1;
        *metrics
            .nodes_by_kind
            .entry(node.kind.as_str().to_owned())
            .or_default() += 1;
        metrics.visible_content_chars += node.content.chars().count();
        metrics.first_visible_at = Some(
            metrics
                .first_visible_at
                .map_or(node.created_at, |first| first.min(node.created_at)),
        );
        metrics.last_visible_at = Some(
            metrics
                .last_visible_at
                .map_or(node.created_at, |last| last.max(node.created_at)),
        );
    }

    // All arrows (for endpoint-visibility resolution and conversational stance aggregation).
    let all_arrows: Vec<Arrow> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM arrows ORDER BY created_at, id",
            super::ARROW_COLUMNS
        ))?;
        let rows = stmt.query_map([], super::row_to_arrow)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let arrow_endpoints: BTreeMap<String, (String, String)> = all_arrows
        .iter()
        .map(|a| (a.id.clone(), (a.source_id.clone(), a.target_id.clone())))
        .collect();
    let mut citable_arrows: Vec<Arrow> = Vec::new();
    {
        let mut arrow_vis_memo: BTreeMap<&str, bool> = BTreeMap::new();
        for arrow in &all_arrows {
            if arrow.author_pubkey != pubkey {
                continue;
            }
            if !arrow_endpoints_visible(
                &arrow.id,
                &arrow.source_id,
                &arrow.target_id,
                &visible,
                &all_node_ids,
                &arrow_endpoints,
                &mut arrow_vis_memo,
            ) {
                continue;
            }
            metrics.arrows_authored += 1;
            *metrics
                .arrows_by_status
                .entry(arrow.status.as_str().to_owned())
                .or_default() += 1;
            *metrics
                .arrows_by_role
                .entry(arrow.role.as_str().to_owned())
                .or_default() += 1;
            *metrics
                .arrows_by_type
                .entry(arrow.arrow_type.as_str().to_owned())
                .or_default() += 1;
            citable_arrows.push(arrow.clone());
        }
    }

    // Witnesses recorded on the actor's visible nodes.
    let mut witness_days: BTreeSet<String> = BTreeSet::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT w.survived, w.session_day \
             FROM arrow_witnesses w JOIN nodes n ON n.id = w.content_node_id \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.author_pubkey = ?1 AND {READABLE_PREDICATE} \
             ORDER BY w.session_day, w.arrow_id"
        ))?;
        let rows = stmt.query_map(params![pubkey], |row| {
            Ok((row.get::<_, i64>(0)? != 0, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (survived, day) = row?;
            metrics.witness_rows += 1;
            witness_days.insert(day);
            if survived {
                metrics.survived_witnesses += 1;
            } else {
                metrics.not_survived_witnesses += 1;
            }
        }
    }
    metrics.witness_session_days = witness_days.len();
    {
        let n: i64 = conn.query_row(
            "SELECT count(*) FROM actor_derivations WHERE operator_key = ?1",
            params![pubkey],
            |row| row.get(0),
        )?;
        metrics.derived_children = n.max(0) as usize;
    }

    // Claims: each cites the ids it was computed from and is emitted only when non-zero.
    let mut claims: Vec<ProfileClaim> = Vec::new();
    if let Some((kind, n)) = metrics
        .nodes_by_kind
        .iter()
        .max_by_key(|(_, n)| **n)
        .map(|(k, n)| (k.clone(), *n))
    {
        claims.push(ProfileClaim {
            claim: format!(
                "authors {n} visible `{kind}` node(s) out of {} visible node(s)",
                metrics.visible_nodes
            ),
            cited_nodes: cite(
                my_nodes
                    .iter()
                    .filter(|node| node.kind.as_str() == kind)
                    .map(|node| node.id.clone()),
            ),
            cited_arrows: Vec::new(),
            metric: json!({"kind": kind, "nodes": n, "visible_nodes": metrics.visible_nodes}),
        });
    }
    if let (Some(first), Some(last)) = (metrics.first_visible_at, metrics.last_visible_at) {
        claims.push(ProfileClaim {
            claim: format!(
                "visible authorship spans created_at {first}..{last} ({} characters)",
                metrics.visible_content_chars
            ),
            cited_nodes: cite(
                my_nodes
                    .iter()
                    .filter(|node| node.created_at == first || node.created_at == last)
                    .map(|node| node.id.clone()),
            ),
            cited_arrows: Vec::new(),
            metric: json!({
                "first_visible_at": first,
                "last_visible_at": last,
                "visible_content_chars": metrics.visible_content_chars
            }),
        });
    }
    let proposed = metrics
        .arrows_by_status
        .get(ArrowStatus::Proposed.as_str())
        .copied()
        .unwrap_or(0);
    let canon = metrics
        .arrows_by_status
        .get(ArrowStatus::Canon.as_str())
        .copied()
        .unwrap_or(0);
    if metrics.arrows_authored > 0 {
        claims.push(ProfileClaim {
            claim: if canon == 0 {
                format!(
                    "authored {} arrow(s), all proposals ({proposed} proposed, 0 canon): \
                     proposes, never canonizes",
                    metrics.arrows_authored
                )
            } else {
                format!(
                    "authored {} arrow(s): {proposed} proposed, {canon} canon",
                    metrics.arrows_authored
                )
            },
            cited_nodes: Vec::new(),
            cited_arrows: cite(citable_arrows.iter().map(|arrow| arrow.id.clone())),
            metric: json!({
                "arrows_authored": metrics.arrows_authored,
                "proposed": proposed,
                "canon": canon
            }),
        });
    }
    if metrics.witness_rows > 0 {
        claims.push(ProfileClaim {
            claim: format!(
                "carries {} witness row(s) across {} session day(s); {} survived, {} did not",
                metrics.witness_rows,
                metrics.witness_session_days,
                metrics.survived_witnesses,
                metrics.not_survived_witnesses
            ),
            cited_nodes: cite(my_nodes.iter().map(|node| node.id.clone())),
            cited_arrows: Vec::new(),
            metric: json!({
                "witness_rows": metrics.witness_rows,
                "witness_session_days": metrics.witness_session_days,
                "survived": metrics.survived_witnesses,
                "not_survived": metrics.not_survived_witnesses
            }),
        });
    }
    if metrics.derived_children > 0 {
        claims.push(ProfileClaim {
            claim: format!(
                "is an operator with {} derived child actor(s)",
                metrics.derived_children
            ),
            cited_nodes: Vec::new(),
            cited_arrows: Vec::new(),
            metric: json!({"derived_children": metrics.derived_children}),
        });
    }

    let axes = build_five_cognitive_axes(
        conn,
        &actor,
        &my_nodes,
        &citable_arrows,
        &all_arrows,
        &arrow_endpoints,
        &metrics,
        &visible,
        &all_node_ids,
    )?;
    let normalized_model_filter = super::posture::normalize_optional_model_id(model_filter)?;
    let ai_posture_by_model = super::posture::compute_ai_posture_by_model_in(
        conn,
        &pubkey,
        &visible,
        &all_node_ids,
        normalized_model_filter.as_deref(),
    )?;

    let limits = vec![
        "Stage 1: computed from this vault's visible rows only; no P2P slice data".to_owned(),
        "vault_only and pruned rows are neither counted nor cited".to_owned(),
        "deterministic: no model or embedding is involved".to_owned(),
    ];
    Ok(CognitiveProfile {
        scope: match scope {
            ProfileScope::Own => "self".to_owned(),
            ProfileScope::Peer => "peer".to_owned(),
        },
        pubkey,
        actor,
        stage: "stage1_deterministic".to_owned(),
        metrics,
        axes,
        ai_posture_by_model,
        model_filter: normalized_model_filter,
        claims,
        limits,
    })
}

// ---- compute_superposition ----------------------------------------------------------------

/// `compute_superposition(slice_a, slice_b?, seed_meme?, time_window?)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuperpositionRequest {
    pub slice_a: String,
    #[serde(default)]
    pub slice_b: Option<String>,
    #[serde(default)]
    pub seed_meme: Option<String>,
    #[serde(default)]
    pub time_window: Option<TimeWindow>,
}

/// Inclusive creation-time window; `until` is also the arrow validity instant (`as_of`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeWindow {
    #[serde(default)]
    pub since: Option<i64>,
    #[serde(default)]
    pub until: Option<i64>,
}

/// What one slice sees: how many visible nodes and active arrows between them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SliceView {
    pub slice_id: String,
    pub nodes: usize,
    pub arrows: usize,
    pub truncated: bool,
}

/// The resolved window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeWindowOut {
    pub since: i64,
    pub until: i64,
    /// `true` when the caller supplied any bound.
    pub explicit: bool,
}

/// The seed node, once admitted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedMeme {
    pub id: String,
    pub kind: String,
}

/// Ids seen by exactly one slice (always empty while both slices are `solo`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SliceIds {
    pub nodes: Vec<String>,
    pub arrows: Vec<String>,
}

/// One cited `arrow_witnesses` row on a shared arrow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WitnessOut {
    pub content_node_id: String,
    pub arrow_id: String,
    pub session_day: String,
    pub survived: bool,
}

/// Constructive/destructive cross-slice interference breakdown when comparing `solo` with an
/// imported peer `.stet.jsonl` slice (`peer_slice_records`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossSliceInterference {
    /// Shared `#meme` labels present in both slices (constructive interference).
    pub constructive_memes: Vec<String>,
    /// Shared `#meme` labels or Genesis Census prompt ids where the two slices diverge.
    pub fault_lines: Vec<String>,
    /// `#meme` labels present only in `slice_a` (`A - B`).
    pub differential_a_minus_b: Vec<String>,
    /// `#meme` labels present only in `slice_b` (`B - A`).
    pub differential_b_minus_a: Vec<String>,
}

/// Request for read-only `list_peer_slices` over isolated `peer_slice_records`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListPeerSlicesRequest {
    #[serde(default)]
    pub slice_id: Option<String>,
    #[serde(default)]
    pub include_records: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Verified non-revoked peer node surfaced from `peer_slice_records` (`trust = "untrusted_peer"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerSliceNodeView {
    pub id: String,
    pub kind: String,
    pub author_pubkey: String,
    pub author_role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub content: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memes: Vec<String>,
}

/// Verified non-revoked peer arrow surfaced from `peer_slice_records`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerSliceArrowView {
    pub id: String,
    pub source_id: String,
    pub target_id: String,
    pub role: String,
    #[serde(rename = "type")]
    pub arrow_type: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

/// One loaded verified peer slice from `peer_slice_records`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerSliceView {
    pub slice_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_pubkey: Option<String>,
    pub trust: String,
    pub node_count: usize,
    pub arrow_count: usize,
    pub truncated: bool,
    pub memes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<PeerSliceNodeView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arrows: Vec<PeerSliceArrowView>,
}

/// Result of `list_peer_slices`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListPeerSlicesOutcome {
    pub slices: Vec<PeerSliceView>,
}

/// Result of `compute_superposition`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Superposition {
    pub slice_a: String,
    pub slice_b: String,
    /// `solo_only` when comparing `solo` against `solo`; `cross_slice` when overlaying an imported
    /// verified peer slice from `peer_slice_records`.
    pub mode: String,
    pub p2p: bool,
    pub deterministic: bool,
    pub seed_meme: Option<SeedMeme>,
    pub time_window: TimeWindowOut,
    pub slices: BTreeMap<String, SliceView>,
    pub shared_nodes: Vec<String>,
    pub shared_arrows: Vec<String>,
    pub only_a: SliceIds,
    pub only_b: SliceIds,
    /// Jaccard similarity of the two node/concept sets (`|A∩B| / |A∪B|`); identical views give `1.0`.
    pub interference: f64,
    /// Fraction of shared arrows with at least one surviving witness on a visible node.
    pub coherence: f64,
    pub witnesses: Vec<WitnessOut>,
    /// The shared node DTOs, capped.
    pub nodes: Vec<Node>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cross_slice_diff: Option<CrossSliceInterference>,
}

struct LoadedSliceGraph {
    nodes: BTreeMap<String, Node>,
    arrows: BTreeMap<String, Arrow>,
    memes_by_label: BTreeMap<String, String>,
    census_stances: BTreeMap<String, String>,
    truncated: bool,
}

struct PeerSliceRow {
    record_id: String,
    signer_pubkey: String,
    jcs_json: String,
    imported_at: i64,
}

struct PeerStanding {
    standing: String,
    valid_until: Option<i64>,
}

fn load_peer_slice_graph(
    conn: &Connection,
    slice_id: &str,
    since: i64,
    until: i64,
    window_until: Option<i64>,
) -> Result<LoadedSliceGraph, McpToolError> {
    if !table_exists(conn, "peer_slice_records")? {
        return Err(McpToolError::SliceUnavailable);
    }
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM peer_slice_records WHERE slice_id = ?1",
        params![slice_id],
        |row| row.get(0),
    )?;
    if count <= 0 {
        return Err(McpToolError::SliceUnavailable);
    }

    let mut delegation_rows: Vec<PeerSliceRow> = Vec::new();
    let mut node_rows: Vec<PeerSliceRow> = Vec::new();
    let mut arrow_rows: Vec<PeerSliceRow> = Vec::new();
    let mut attestation_rows: Vec<PeerSliceRow> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT record_id, record_kind, signer_pubkey, jcs_json, imported_at \
             FROM peer_slice_records WHERE slice_id = ?1 ORDER BY record_id",
        )?;
        let rows = stmt.query_map(params![slice_id], |row| {
            Ok((
                row.get::<_, String>(1)?,
                PeerSliceRow {
                    record_id: row.get(0)?,
                    signer_pubkey: row.get(2)?,
                    jcs_json: row.get(3)?,
                    imported_at: row.get(4)?,
                },
            ))
        })?;
        for row in rows {
            let (kind, rec) = row?;
            match kind.as_str() {
                "delegation" => delegation_rows.push(rec),
                "node" => node_rows.push(rec),
                "arrow" => arrow_rows.push(rec),
                "attestation" => attestation_rows.push(rec),
                _ => {}
            }
        }
    }

    // 1. Determine the slice's `peer_root_pubkey` from human nodes and `Delegation.operator_pubkey`.
    //    Earliest `imported_at` wins first so a later append cannot hijack an existing slice root.
    let mut root_candidates: BTreeMap<String, (i64, usize)> = BTreeMap::new();
    for rec in &delegation_rows {
        let Ok(val) = serde_json::from_str::<Value>(&rec.jcs_json) else {
            continue;
        };
        if val.get("id").and_then(Value::as_str) != Some(rec.record_id.as_str()) {
            continue;
        }
        let Some(operator) = val.get("operator_pubkey").and_then(Value::as_str) else {
            continue;
        };
        if operator != rec.signer_pubkey || !is_hex64(operator) {
            continue;
        }
        let Some(role) = val
            .get("author_role")
            .and_then(Value::as_str)
            .and_then(AuthorRole::parse)
        else {
            continue;
        };
        if role == AuthorRole::Human {
            continue;
        }
        let entry = root_candidates
            .entry(operator.to_owned())
            .or_insert((rec.imported_at, 0));
        entry.0 = entry.0.min(rec.imported_at);
        entry.1 += 1;
    }
    for rec in &node_rows {
        let Ok(val) = serde_json::from_str::<Value>(&rec.jcs_json) else {
            continue;
        };
        if val.get("id").and_then(Value::as_str) != Some(rec.record_id.as_str()) {
            continue;
        }
        let Some(author) = val.get("author_pubkey").and_then(Value::as_str) else {
            continue;
        };
        if author != rec.signer_pubkey || !is_hex64(author) {
            continue;
        }
        let Some(role) = val
            .get("author_role")
            .and_then(Value::as_str)
            .and_then(AuthorRole::parse)
        else {
            continue;
        };
        if role != AuthorRole::Human {
            continue;
        }
        let entry = root_candidates
            .entry(author.to_owned())
            .or_insert((rec.imported_at, 0));
        entry.0 = entry.0.min(rec.imported_at);
        entry.1 += 1;
    }
    let peer_root_pubkey: Option<String> = root_candidates
        .into_iter()
        .min_by(|(pk_a, (imp_a, cnt_a)), (pk_b, (imp_b, cnt_b))| {
            imp_a
                .cmp(imp_b)
                .then_with(|| cnt_b.cmp(cnt_a))
                .then_with(|| pk_a.cmp(pk_b))
        })
        .map(|(pk, _)| pk);

    // 2. Process root-signed `Attestation` records in chronological `(created_at, record_id)` order,
    //    respecting `time_window.until` when set. Later `canon` restores earlier `pruned`.
    let mut latest_standing: BTreeMap<String, PeerStanding> = BTreeMap::new();
    if let Some(ref root_pk) = peer_root_pubkey {
        let mut ordered_attestations: Vec<(i64, String, String, String, Option<i64>)> = Vec::new();
        for rec in &attestation_rows {
            if rec.signer_pubkey != *root_pk {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(&rec.jcs_json) else {
                continue;
            };
            if val.get("id").and_then(Value::as_str) != Some(rec.record_id.as_str()) {
                continue;
            }
            if val.get("author_pubkey").and_then(Value::as_str) != Some(root_pk.as_str()) {
                continue;
            }
            let Some(created_at) = val.get("created_at").and_then(Value::as_i64) else {
                continue;
            };
            if created_at < 0 {
                continue;
            }
            if let Some(w_until) = window_until {
                if created_at > w_until {
                    continue;
                }
            }
            let Some(target_id) = val
                .get("target_id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            else {
                continue;
            };
            let Some(standing) = val.get("standing").and_then(Value::as_str) else {
                continue;
            };
            if !matches!(standing, "canon" | "pruned" | "revoked") {
                continue;
            }
            let valid_until = match val.get("valid_until") {
                Some(Value::Null) | None => None,
                Some(v) => match v.as_i64() {
                    Some(ts) => Some(ts),
                    None => continue,
                },
            };
            ordered_attestations.push((
                created_at,
                rec.record_id.clone(),
                target_id.to_owned(),
                standing.to_owned(),
                valid_until,
            ));
        }
        ordered_attestations.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, _, target_id, standing, valid_until) in ordered_attestations {
            latest_standing.insert(
                target_id,
                PeerStanding {
                    standing,
                    valid_until,
                },
            );
        }
    }

    // 3. Load valid non-revoked `Delegation` records signed by `peer_root_pubkey`.
    let mut valid_delegations: BTreeMap<String, Vec<(AuthorRole, Option<i64>)>> = BTreeMap::new();
    if let Some(ref root_pk) = peer_root_pubkey {
        for rec in &delegation_rows {
            if rec.signer_pubkey != *root_pk {
                continue;
            }
            let standing = latest_standing.get(&rec.record_id);
            if standing.is_some_and(|s| {
                matches!(s.standing.as_str(), "pruned" | "revoked")
                    || s.valid_until.is_some_and(|vu| vu <= until)
            }) {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(&rec.jcs_json) else {
                continue;
            };
            if val.get("id").and_then(Value::as_str) != Some(rec.record_id.as_str()) {
                continue;
            }
            if val.get("operator_pubkey").and_then(Value::as_str) != Some(root_pk.as_str()) {
                continue;
            }
            let Some(child_pk) = val
                .get("child_pubkey")
                .and_then(Value::as_str)
                .filter(|s| is_hex64(s) && *s != root_pk.as_str())
            else {
                continue;
            };
            let Some(author_role) = val
                .get("author_role")
                .and_then(Value::as_str)
                .and_then(AuthorRole::parse)
            else {
                continue;
            };
            if author_role == AuthorRole::Human {
                continue;
            }
            let expires_at = match val.get("expires_at") {
                Some(Value::Null) | None => None,
                Some(v) => match v.as_i64() {
                    Some(ts) => Some(ts),
                    None => continue,
                },
            };
            let effective_exp = match (expires_at, standing.and_then(|s| s.valid_until)) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            valid_delegations
                .entry(child_pk.to_owned())
                .or_default()
                .push((author_role, effective_exp));
        }
    }

    let mut all_nodes: BTreeMap<String, Node> = BTreeMap::new();
    let mut memes_by_label: BTreeMap<String, String> = BTreeMap::new();
    let mut census_stances: BTreeMap<String, String> = BTreeMap::new();
    for rec in &node_rows {
        let Ok(val) = serde_json::from_str::<Value>(&rec.jcs_json) else {
            continue;
        };
        let Some(id) = val.get("id").and_then(Value::as_str) else {
            continue;
        };
        if id != rec.record_id {
            continue;
        }
        if latest_standing
            .get(id)
            .is_some_and(|s| matches!(s.standing.as_str(), "pruned" | "revoked"))
        {
            continue;
        }
        let created_at = val.get("created_at").and_then(Value::as_i64).unwrap_or(0);
        if created_at < since || created_at > until {
            continue;
        }
        let Some(kind) = val
            .get("kind")
            .and_then(Value::as_str)
            .and_then(NodeKind::parse)
        else {
            continue;
        };
        let Some(author_role) = val
            .get("author_role")
            .and_then(Value::as_str)
            .and_then(AuthorRole::parse)
        else {
            continue;
        };
        let Some(author_pubkey) = val.get("author_pubkey").and_then(Value::as_str) else {
            continue;
        };
        if author_pubkey != rec.signer_pubkey {
            continue;
        }
        let is_root_authored = peer_root_pubkey.as_deref() == Some(author_pubkey);
        let authorized_signer = if author_role == AuthorRole::Human {
            is_root_authored
        } else {
            !is_root_authored
                && valid_delegations.get(author_pubkey).is_some_and(|entries| {
                    entries.iter().any(|(del_role, expires_at)| {
                        *del_role == author_role
                            && expires_at.is_none_or(|exp| exp > created_at && exp > until)
                    })
                })
        };
        if !authorized_signer {
            continue;
        }
        let content = val
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let parent_id = val
            .get("parent_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let meta_val = val.get("meta").cloned().unwrap_or_else(|| json!({}));
        if let Some(prompt_id) = meta_val
            .get("census_prompt_jcs_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let target_opt = meta_val
                .get("census_target_id")
                .and_then(Value::as_str)
                .unwrap_or(content.as_str());
            let pref = meta_val
                .get("census_preference")
                .and_then(Value::as_str)
                .unwrap_or("state");
            census_stances.insert(prompt_id.to_owned(), format!("{pref}:{target_opt}"));
        }
        let meta_json = serde_json::to_string(&meta_val).unwrap_or_else(|_| "{}".to_owned());
        if kind == NodeKind::Meme {
            let norm = content.trim().trim_start_matches('#').to_lowercase();
            if !norm.is_empty() {
                memes_by_label.entry(norm).or_insert_with(|| id.to_owned());
            }
        }
        let node = Node {
            id: id.to_owned(),
            kind,
            author_pubkey: author_pubkey.to_owned(),
            author_role,
            parent_id,
            span_start: None,
            span_end: None,
            content,
            visibility: Visibility::Public,
            publish_after: None,
            meta_json,
            created_at,
            author_sig: val.get("sig").and_then(Value::as_str).map(str::to_owned),
            local_meta_json: "{}".to_owned(),
        };
        all_nodes.insert(id.to_owned(), node);
    }

    let mut all_arrows: BTreeMap<String, Arrow> = BTreeMap::new();
    for rec in &arrow_rows {
        let Ok(val) = serde_json::from_str::<Value>(&rec.jcs_json) else {
            continue;
        };
        let Some(id) = val.get("id").and_then(Value::as_str) else {
            continue;
        };
        if id != rec.record_id {
            continue;
        }
        let Some(author_pubkey) = val.get("author_pubkey").and_then(Value::as_str) else {
            continue;
        };
        if author_pubkey != rec.signer_pubkey {
            continue;
        }
        let standing = latest_standing.get(id);
        if standing.is_some_and(|s| matches!(s.standing.as_str(), "pruned" | "revoked")) {
            continue;
        }
        let created_at = val.get("created_at").and_then(Value::as_i64).unwrap_or(0);
        let valid_from = val.get("valid_from").and_then(Value::as_i64).unwrap_or(0);
        let valid_until = standing.and_then(|s| s.valid_until);
        if created_at < since || valid_from > until {
            continue;
        }
        if valid_until.is_some_and(|vu| vu <= until) {
            continue;
        }
        let is_root_authored = peer_root_pubkey.as_deref() == Some(author_pubkey);
        let is_valid_delegated = !is_root_authored
            && valid_delegations.get(author_pubkey).is_some_and(|entries| {
                entries.iter().any(|(_, expires_at)| {
                    expires_at.is_none_or(|exp| exp > created_at && exp > until)
                })
            });
        if !is_root_authored && !is_valid_delegated {
            continue;
        }
        let source_id = val
            .get("source_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let target_id = val
            .get("target_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if !all_nodes.contains_key(&source_id) || !all_nodes.contains_key(&target_id) {
            continue;
        }
        let Some(role) = val
            .get("role")
            .and_then(Value::as_str)
            .and_then(ArrowRole::parse)
        else {
            continue;
        };
        let Some(arrow_type) = val
            .get("type")
            .and_then(Value::as_str)
            .and_then(ArrowType::parse)
        else {
            continue;
        };
        let attested_canon = standing.is_some_and(|s| s.standing == "canon");
        let status = if is_root_authored || attested_canon {
            ArrowStatus::Canon
        } else {
            ArrowStatus::Proposed
        };
        let meta_val = val.get("meta").cloned().unwrap_or_else(|| json!({}));
        let meta_json = serde_json::to_string(&meta_val).unwrap_or_else(|_| "{}".to_owned());
        all_arrows.insert(
            id.to_owned(),
            Arrow {
                id: id.to_owned(),
                source_id,
                target_id,
                role,
                arrow_type,
                votes: 0,
                weight: 1.0,
                canon_hits: if status == ArrowStatus::Canon { 1 } else { 0 },
                ghost_hits: 0,
                author_pubkey: author_pubkey.to_owned(),
                status,
                valid_from,
                valid_until,
                meta_json,
                created_at,
                author_sig: val.get("sig").and_then(Value::as_str).map(str::to_owned),
            },
        );
    }

    let truncated = all_nodes.len() > MAX_SLICE_NODES || all_arrows.len() > MAX_SLICE_ARROWS;
    if all_nodes.len() > MAX_SLICE_NODES {
        let keep_keys: BTreeSet<String> = all_nodes.keys().take(MAX_SLICE_NODES).cloned().collect();
        all_nodes.retain(|k, _| keep_keys.contains(k));
        all_arrows
            .retain(|_, a| keep_keys.contains(&a.source_id) && keep_keys.contains(&a.target_id));
    }
    if all_arrows.len() > MAX_SLICE_ARROWS {
        let keep_arrows: BTreeSet<String> =
            all_arrows.keys().take(MAX_SLICE_ARROWS).cloned().collect();
        all_arrows.retain(|k, _| keep_arrows.contains(k));
    }

    let _ = KeyOrigin::RootSecp256k1;
    Ok(LoadedSliceGraph {
        nodes: all_nodes,
        arrows: all_arrows,
        memes_by_label,
        census_stances,
        truncated,
    })
}

fn load_solo_slice_graph(
    conn: &Connection,
    visible: &BTreeMap<String, Node>,
    since: i64,
    until: i64,
) -> Result<LoadedSliceGraph, StoreError> {
    let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
    let mut memes_by_label: BTreeMap<String, String> = BTreeMap::new();
    let mut census_stances: BTreeMap<String, String> = BTreeMap::new();

    for (id, node) in visible {
        if node.created_at < since || node.created_at > until {
            continue;
        }
        if node.kind == NodeKind::Meme {
            let norm = node.content.trim().trim_start_matches('#').to_lowercase();
            if !norm.is_empty() {
                memes_by_label.entry(norm).or_insert_with(|| id.clone());
            }
        }
        let meta = parse_json_object(&node.meta_json);
        if let Some(prompt_id) = meta
            .get("census_prompt_jcs_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let target_opt = meta
                .get("census_target_id")
                .and_then(Value::as_str)
                .unwrap_or(node.content.as_str());
            let pref = meta
                .get("census_preference")
                .and_then(Value::as_str)
                .unwrap_or("state");
            census_stances.insert(prompt_id.to_owned(), format!("{pref}:{target_opt}"));
        }
        nodes.insert(id.clone(), node.clone());
    }

    let mut stmt = conn.prepare(&format!(
        "SELECT {} FROM arrows \
         WHERE status <> 'pruned' AND weight > 0 AND created_at >= ?1 AND valid_from <= ?2 \
           AND (valid_until IS NULL OR valid_until > ?2) ORDER BY id",
        super::ARROW_COLUMNS
    ))?;
    let rows = stmt.query_map(params![since, until], super::row_to_arrow)?;
    let mut arrows: BTreeMap<String, Arrow> = BTreeMap::new();
    for row in rows {
        let arrow = row?;
        if nodes.contains_key(&arrow.source_id) && nodes.contains_key(&arrow.target_id) {
            arrows.insert(arrow.id.clone(), arrow);
        }
    }

    let truncated = nodes.len() > MAX_SLICE_NODES || arrows.len() > MAX_SLICE_ARROWS;
    if nodes.len() > MAX_SLICE_NODES {
        let keep_keys: BTreeSet<String> = nodes.keys().take(MAX_SLICE_NODES).cloned().collect();
        nodes.retain(|k, _| keep_keys.contains(k));
        arrows.retain(|_, a| keep_keys.contains(&a.source_id) && keep_keys.contains(&a.target_id));
    }
    if arrows.len() > MAX_SLICE_ARROWS {
        let keep_arrows: BTreeSet<String> = arrows.keys().take(MAX_SLICE_ARROWS).cloned().collect();
        arrows.retain(|k, _| keep_arrows.contains(k));
    }

    Ok(LoadedSliceGraph {
        nodes,
        arrows,
        memes_by_label,
        census_stances,
        truncated,
    })
}

fn cross_slice_superposition_in(
    conn: &Connection,
    request: &SuperpositionRequest,
    slice_b_name: &str,
    window: &TimeWindow,
) -> Result<Superposition, McpToolError> {
    let visible = readable_nodes(conn)?;
    let since = window.since.unwrap_or(0);
    let until = window.until.unwrap_or_else(now_ms);
    let explicit = window.since.is_some() || window.until.is_some();

    let graph_a = if request.slice_a == "solo" {
        load_solo_slice_graph(conn, &visible, since, until)?
    } else {
        load_peer_slice_graph(conn, &request.slice_a, since, until, window.until)?
    };
    let graph_b = if slice_b_name == "solo" {
        load_solo_slice_graph(conn, &visible, since, until)?
    } else {
        load_peer_slice_graph(conn, slice_b_name, since, until, window.until)?
    };

    let seed = match request.seed_meme.as_deref() {
        Some(seed_id) => {
            if let Some(n) = graph_a
                .nodes
                .get(seed_id)
                .or_else(|| graph_b.nodes.get(seed_id))
            {
                Some(SeedMeme {
                    id: n.id.clone(),
                    kind: n.kind.as_str().to_owned(),
                })
            } else {
                let local_node = require_readable(conn, seed_id)?;
                return Err(StoreError::InvalidInput(format!(
                    "seed_meme `{}` was not created inside time_window",
                    local_node.id
                ))
                .into());
            }
        }
        None => None,
    };

    // Align identical node IDs AND normalized `#meme` labels across slices.
    let mut constructive_memes: Vec<String> = Vec::new();
    let mut aligned_b_meme_ids: BTreeSet<String> = BTreeSet::new();
    let mut shared_node_set: BTreeSet<String> = BTreeSet::new();

    for id in graph_a.nodes.keys() {
        if graph_b.nodes.contains_key(id) {
            shared_node_set.insert(id.clone());
        }
    }
    for (label, id_a) in &graph_a.memes_by_label {
        if let Some(id_b) = graph_b.memes_by_label.get(label) {
            constructive_memes.push(label.clone());
            shared_node_set.insert(id_a.clone());
            aligned_b_meme_ids.insert(id_b.clone());
        }
    }

    let differential_a_minus_b: Vec<String> = graph_a
        .memes_by_label
        .keys()
        .filter(|l| !graph_b.memes_by_label.contains_key(*l))
        .cloned()
        .collect();
    let differential_b_minus_a: Vec<String> = graph_b
        .memes_by_label
        .keys()
        .filter(|l| !graph_a.memes_by_label.contains_key(*l))
        .cloned()
        .collect();

    // Detect fault lines: divergent Census prompt stances or conflicting `contradicts`/`rejects` on shared memes.
    let mut fault_lines: BTreeSet<String> = BTreeSet::new();
    for (prompt_id, stance_a) in &graph_a.census_stances {
        if let Some(stance_b) = graph_b.census_stances.get(prompt_id) {
            if stance_a != stance_b {
                fault_lines.insert(format!("census:{prompt_id}"));
            }
        }
    }
    for label in &constructive_memes {
        let id_a = &graph_a.memes_by_label[label];
        let id_b = &graph_b.memes_by_label[label];
        let neg_a = graph_a.arrows.values().any(|a| {
            (&a.source_id == id_a || &a.target_id == id_a)
                && matches!(a.arrow_type, ArrowType::Contradicts | ArrowType::Rejects)
        });
        let neg_b = graph_b.arrows.values().any(|a| {
            (&a.source_id == id_b || &a.target_id == id_b)
                && matches!(a.arrow_type, ArrowType::Contradicts | ArrowType::Rejects)
        });
        if neg_a != neg_b {
            fault_lines.insert(format!("#{label}"));
        }
    }

    let shared_arrows: Vec<String> = graph_a
        .arrows
        .keys()
        .filter(|aid| graph_b.arrows.contains_key(*aid))
        .cloned()
        .collect();

    let only_a_nodes: Vec<String> = graph_a
        .nodes
        .keys()
        .filter(|id| !shared_node_set.contains(*id))
        .cloned()
        .collect();
    let only_b_nodes: Vec<String> = graph_b
        .nodes
        .keys()
        .filter(|id| !graph_a.nodes.contains_key(*id) && !aligned_b_meme_ids.contains(*id))
        .cloned()
        .collect();
    let only_a_arrows: Vec<String> = graph_a
        .arrows
        .keys()
        .filter(|id| !graph_b.arrows.contains_key(*id))
        .cloned()
        .collect();
    let only_b_arrows: Vec<String> = graph_b
        .arrows
        .keys()
        .filter(|id| !graph_a.arrows.contains_key(*id))
        .cloned()
        .collect();

    let union_count = shared_node_set.len() + only_a_nodes.len() + only_b_nodes.len();
    let interference = if union_count == 0 {
        0.0
    } else {
        round4(shared_node_set.len() as f64 / union_count as f64)
    };

    let shared_nodes: Vec<String> = shared_node_set.into_iter().collect();
    let mut witnesses: Vec<WitnessOut> = Vec::new();
    if !shared_arrows.is_empty() {
        let mut stmt = conn.prepare(&format!(
            "SELECT w.content_node_id, w.arrow_id, w.session_day, w.survived \
             FROM arrow_witnesses w JOIN nodes n ON n.id = w.content_node_id \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE {READABLE_PREDICATE} ORDER BY w.arrow_id, w.content_node_id"
        ))?;
        let rows = stmt.query_map([], |row| {
            Ok(WitnessOut {
                content_node_id: row.get(0)?,
                arrow_id: row.get(1)?,
                session_day: row.get(2)?,
                survived: row.get::<_, i64>(3)? != 0,
            })
        })?;
        for row in rows {
            let witness = row?;
            if shared_arrows.contains(&witness.arrow_id) {
                witnesses.push(witness);
            }
        }
    }
    let witnessed: BTreeSet<String> = witnesses
        .iter()
        .filter(|w| w.survived)
        .map(|w| w.arrow_id.clone())
        .collect();
    witnesses.truncate(MAX_CITED_WITNESSES);
    let coherence = if shared_arrows.is_empty() {
        if constructive_memes.is_empty() {
            0.0
        } else {
            1.0
        }
    } else {
        round4(witnessed.len() as f64 / shared_arrows.len() as f64)
    };

    let mut slices = BTreeMap::new();
    slices.insert(
        "a".to_owned(),
        SliceView {
            slice_id: request.slice_a.clone(),
            nodes: graph_a.nodes.len(),
            arrows: graph_a.arrows.len(),
            truncated: graph_a.truncated,
        },
    );
    slices.insert(
        "b".to_owned(),
        SliceView {
            slice_id: slice_b_name.to_owned(),
            nodes: graph_b.nodes.len(),
            arrows: graph_b.arrows.len(),
            truncated: graph_b.truncated,
        },
    );

    let nodes: Vec<Node> = shared_nodes
        .iter()
        .filter_map(|id| {
            graph_a
                .nodes
                .get(id)
                .or_else(|| graph_b.nodes.get(id))
                .cloned()
        })
        .take(MAX_RETURNED_NODES)
        .collect();

    Ok(Superposition {
        slice_a: request.slice_a.clone(),
        slice_b: slice_b_name.to_owned(),
        mode: "cross_slice".to_owned(),
        p2p: true,
        deterministic: true,
        seed_meme: seed,
        time_window: TimeWindowOut {
            since,
            until,
            explicit,
        },
        slices,
        shared_nodes,
        shared_arrows,
        only_a: SliceIds {
            nodes: only_a_nodes,
            arrows: only_a_arrows,
        },
        only_b: SliceIds {
            nodes: only_b_nodes,
            arrows: only_b_arrows,
        },
        interference,
        coherence,
        witnesses,
        nodes,
        cross_slice_diff: Some(CrossSliceInterference {
            constructive_memes,
            fault_lines: fault_lines.into_iter().collect(),
            differential_a_minus_b,
            differential_b_minus_a,
        }),
    })
}

fn superposition_in(
    conn: &Connection,
    request: &SuperpositionRequest,
    window: &TimeWindow,
) -> Result<Superposition, StoreError> {
    let visible = readable_nodes(conn)?;
    let since = window.since.unwrap_or(0);
    let until = window.until.unwrap_or_else(now_ms);
    let explicit = window.since.is_some() || window.until.is_some();

    // Nodes created inside the window.
    let windowed: BTreeSet<String> = visible
        .values()
        .filter(|node| node.created_at >= since && node.created_at <= until)
        .map(|node| node.id.clone())
        .collect();

    // Active arrows at `until`, created not before `since`, between two windowed nodes.
    let mut stmt = conn.prepare(&format!(
        "SELECT {} FROM arrows \
         WHERE status <> 'pruned' AND weight > 0 AND created_at >= ?1 AND valid_from <= ?2 \
           AND (valid_until IS NULL OR valid_until > ?2) ORDER BY id",
        super::ARROW_COLUMNS
    ))?;
    let rows = stmt.query_map(params![since, until], super::row_to_arrow)?;
    let mut active: BTreeMap<String, (String, String)> = BTreeMap::new();
    for row in rows {
        let arrow = row?;
        if windowed.contains(&arrow.source_id) && windowed.contains(&arrow.target_id) {
            active.insert(arrow.id.clone(), (arrow.source_id, arrow.target_id));
        }
    }

    let seed = match request.seed_meme.as_deref() {
        Some(seed_id) => {
            let node = require_readable(conn, seed_id)?;
            if !windowed.contains(&node.id) {
                return Err(StoreError::InvalidInput(format!(
                    "seed_meme `{}` was not created inside time_window",
                    node.id
                )));
            }
            Some(SeedMeme {
                id: node.id.clone(),
                kind: node.kind.as_str().to_owned(),
            })
        }
        None => None,
    };

    // Both slices are the local view in Stage 1.
    let (view_nodes, view_arrows, truncated) = match &seed {
        Some(seed) => seeded_view(&seed.id, &windowed, &active),
        None => {
            let mut nodes: Vec<String> = windowed.iter().cloned().collect();
            nodes.truncate(MAX_SLICE_NODES);
            let node_set: BTreeSet<String> = nodes.into_iter().collect();
            let mut arrows: Vec<String> = active.keys().cloned().collect();
            arrows.truncate(MAX_SLICE_ARROWS);
            let arrow_set: BTreeSet<String> = arrows.into_iter().collect();
            let truncated = windowed.len() > MAX_SLICE_NODES || active.len() > MAX_SLICE_ARROWS;
            (node_set, arrow_set, truncated)
        }
    };

    let shared_nodes: Vec<String> = view_nodes.iter().cloned().collect();
    let shared_arrows: Vec<String> = view_arrows.iter().cloned().collect();

    // Witness citation for the shared arrows (visible content nodes only).
    let mut witnesses: Vec<WitnessOut> = Vec::new();
    if !shared_arrows.is_empty() {
        let mut stmt = conn.prepare(&format!(
            "SELECT w.content_node_id, w.arrow_id, w.session_day, w.survived \
             FROM arrow_witnesses w JOIN nodes n ON n.id = w.content_node_id \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE {READABLE_PREDICATE} ORDER BY w.arrow_id, w.content_node_id"
        ))?;
        let rows = stmt.query_map([], |row| {
            Ok(WitnessOut {
                content_node_id: row.get(0)?,
                arrow_id: row.get(1)?,
                session_day: row.get(2)?,
                survived: row.get::<_, i64>(3)? != 0,
            })
        })?;
        for row in rows {
            let witness = row?;
            if shared_arrows.contains(&witness.arrow_id) {
                witnesses.push(witness);
            }
        }
    }
    let witnessed: BTreeSet<String> = witnesses
        .iter()
        .filter(|witness| witness.survived)
        .map(|witness| witness.arrow_id.clone())
        .collect();
    witnesses.truncate(MAX_CITED_WITNESSES);
    let coherence = if shared_arrows.is_empty() {
        0.0
    } else {
        witnessed.len() as f64 / shared_arrows.len() as f64
    };

    let view = SliceView {
        slice_id: "solo".to_owned(),
        nodes: view_nodes.len(),
        arrows: view_arrows.len(),
        truncated,
    };
    let mut slices = BTreeMap::new();
    slices.insert("a".to_owned(), view.clone());
    slices.insert("b".to_owned(), view);
    let nodes: Vec<Node> = shared_nodes
        .iter()
        .filter_map(|id| visible.get(id).cloned())
        .take(MAX_RETURNED_NODES)
        .collect();
    Ok(Superposition {
        slice_a: "solo".to_owned(),
        slice_b: "solo".to_owned(),
        mode: "solo_only".to_owned(),
        p2p: false,
        deterministic: true,
        seed_meme: seed,
        time_window: TimeWindowOut {
            since,
            until,
            explicit,
        },
        slices,
        shared_nodes,
        shared_arrows,
        only_a: SliceIds::default(),
        only_b: SliceIds::default(),
        interference: 1.0,
        coherence,
        witnesses,
        nodes,
        cross_slice_diff: None,
    })
}

/// Breadth-first expansion from the seed over active arrows (both directions), bounded.
fn seeded_view(
    seed: &str,
    windowed: &BTreeSet<String>,
    active: &BTreeMap<String, (String, String)>,
) -> (BTreeSet<String>, BTreeSet<String>, bool) {
    let mut adjacency: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for (id, (source, target)) in active {
        adjacency
            .entry(source.as_str())
            .or_default()
            .push((target.as_str(), id.as_str()));
        adjacency
            .entry(target.as_str())
            .or_default()
            .push((source.as_str(), id.as_str()));
    }
    let mut nodes: BTreeSet<String> = BTreeSet::new();
    let mut arrows: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    queue.push_back((seed.to_owned(), 0));
    nodes.insert(seed.to_owned());
    let mut truncated = false;
    while let Some((current, depth)) = queue.pop_front() {
        if depth >= MAX_SEEDED_DEPTH {
            truncated = true;
            continue;
        }
        if let Some(neighbours) = adjacency.get(current.as_str()) {
            for (next, arrow_id) in neighbours {
                if !windowed.contains(*next) {
                    continue;
                }
                if nodes.len() >= MAX_SEEDED_NODES && !nodes.contains(*next) {
                    truncated = true;
                    continue;
                }
                if nodes.insert((*next).to_owned()) {
                    queue.push_back(((*next).to_owned(), depth + 1));
                }
                arrows.insert((*arrow_id).to_owned());
            }
        }
    }
    (nodes, arrows, truncated)
}

// ---- propose_margin_card ------------------------------------------------------------------

/// `propose_margin_card(node_id, target_block_id, anchor_tx_id, action, rationale, body)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewMarginCardProposal {
    /// The settled anchor: the document node.
    pub node_id: String,
    /// The live projection block the card is about.
    pub target_block_id: String,
    /// Must equal the block's current write anchor (`replay_node_lineage.current_anchor.value`).
    pub anchor_tx_id: i64,
    pub action: MarginCardAction,
    pub rationale: String,
    /// For `INLINE_EDIT`, the proposed replacement for the anchored block (never applied).
    pub body: String,
}

/// What the card asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarginCardAction {
    #[serde(rename = "COMMENT")]
    Comment,
    #[serde(rename = "INLINE_EDIT")]
    InlineEdit,
}

impl MarginCardAction {
    pub fn as_str(self) -> &'static str {
        match self {
            MarginCardAction::Comment => "COMMENT",
            MarginCardAction::InlineEdit => "INLINE_EDIT",
        }
    }
}

/// One row of `margin_card_proposals`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarginCardProposal {
    pub card_id: String,
    pub node_id: String,
    pub target_block_id: String,
    pub anchor_tx_id: i64,
    pub anchor_kind: String,
    pub anchor_head_hash: String,
    pub action: String,
    /// `comment` or `inline_edit` (the v7 spelling).
    pub kind: String,
    pub author_pubkey: String,
    pub body: String,
    pub rationale: String,
    pub status: String,
    pub created_at: i64,
    pub resolved_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_sig: Option<String>,
}

/// Result of `propose_margin_card`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarginCardOutcome {
    pub card: MarginCardProposal,
    /// `true` when an identical open proposal already existed and nothing new was written.
    pub idempotent_replay: bool,
}

static CARD_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

fn mint_card_id(node_id: &str, block_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(node_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(block_id.as_bytes());
    hasher.update(b"\0stet-v8-margin-card\0");
    hasher.update(now_ms().to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(
        CARD_ID_COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .to_le_bytes(),
    );
    format!("mc_{}", &hex::encode(hasher.finalize())[..24])
}

/// The v8 proposal ledger. Only `status`/`resolved_at` may ever change on a row, and only by a
/// human decision that this module does not perform.
const MARGIN_CARD_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS margin_card_proposals (
  card_id          TEXT PRIMARY KEY CHECK (length(card_id) > 0),
  node_id          TEXT NOT NULL REFERENCES nodes(id) ON DELETE RESTRICT,
  target_block_id  TEXT NOT NULL CHECK (length(target_block_id) > 0),
  anchor_tx_id     INTEGER NOT NULL CHECK (anchor_tx_id >= 1),
  anchor_kind      TEXT NOT NULL CHECK (anchor_kind IN ('tx_id','updated_at')),
  anchor_head_hash TEXT NOT NULL,
  action           TEXT NOT NULL CHECK (action IN ('COMMENT','INLINE_EDIT')),
  author_pubkey    TEXT NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  body             TEXT NOT NULL CHECK (length(trim(body)) > 0),
  rationale        TEXT NOT NULL CHECK (length(trim(rationale)) > 0),
  status           TEXT NOT NULL DEFAULT 'proposed'
                   CHECK (status IN ('proposed','accepted','modified','dismissed')),
  created_at       INTEGER NOT NULL CHECK (created_at >= 0),
  resolved_at      INTEGER,
  author_sig       BLOB CHECK (author_sig IS NULL OR length(author_sig) = 64),
  CHECK (resolved_at IS NULL OR resolved_at >= created_at),
  CHECK (status = 'proposed' OR resolved_at IS NOT NULL)
) STRICT;
CREATE INDEX IF NOT EXISTS margin_card_proposals_node_status
  ON margin_card_proposals(node_id, status, created_at);
CREATE TRIGGER IF NOT EXISTS margin_card_proposals_content_immutable
BEFORE UPDATE OF card_id, node_id, target_block_id, anchor_tx_id, anchor_kind, anchor_head_hash,
  action, author_pubkey, body, rationale, created_at, author_sig ON margin_card_proposals
BEGIN
  SELECT RAISE(ABORT, 'margin card proposal content is immutable');
END;
CREATE TRIGGER IF NOT EXISTS margin_card_proposals_no_delete
BEFORE DELETE ON margin_card_proposals
BEGIN
  SELECT RAISE(ABORT, 'margin card proposals are never deleted');
END;
"#;

/// Create the margin card proposal table if this file lacks it. Idempotent; safe inside a
/// transaction.
pub fn ensure_mcp_tables(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(MARGIN_CARD_DDL)?;
    Ok(())
}

const CARD_COLUMNS: &str = "\
     card_id, node_id, target_block_id, anchor_tx_id, anchor_kind, anchor_head_hash, action, \
     author_pubkey, body, rationale, status, created_at, resolved_at, author_sig";

fn row_to_card(row: &rusqlite::Row<'_>) -> rusqlite::Result<MarginCardProposal> {
    let action: String = row.get(6)?;
    let kind = match action.as_str() {
        "INLINE_EDIT" => "inline_edit",
        _ => "comment",
    };
    Ok(MarginCardProposal {
        card_id: row.get(0)?,
        node_id: row.get(1)?,
        target_block_id: row.get(2)?,
        anchor_tx_id: row.get(3)?,
        anchor_kind: row.get(4)?,
        anchor_head_hash: row.get(5)?,
        action,
        kind: kind.to_owned(),
        author_pubkey: row.get(7)?,
        body: row.get(8)?,
        rationale: row.get(9)?,
        status: row.get(10)?,
        created_at: row.get(11)?,
        resolved_at: row.get(12)?,
        author_sig: row.get::<_, Option<Vec<u8>>>(13)?.map(hex::encode),
    })
}

fn card_digest(
    card_id: &str,
    input: &NewMarginCardProposal,
    anchor_kind: &str,
    anchor_head_hash: &str,
    author_pubkey: &str,
    created_at: i64,
) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let payload = json!({
        "domain": "stet.margin_card.v1",
        "card_id": card_id,
        "node_id": input.node_id,
        "target_block_id": input.target_block_id,
        "anchor_tx_id": input.anchor_tx_id,
        "anchor_kind": anchor_kind,
        "anchor_head_hash": anchor_head_hash,
        "action": input.action.as_str(),
        "author_pubkey": author_pubkey,
        "rationale": input.rationale,
        "body": input.body,
        "created_at": created_at,
    });
    let bytes = serde_json::to_vec(&payload).expect("card digest payload is serializable");
    Sha256::digest(bytes).into()
}

fn propose_card_in(
    tx: &rusqlite::Transaction<'_>,
    input: &NewMarginCardProposal,
    author_pubkey: &str,
    normalized_model: Option<&str>,
    max_open_for_author: usize,
) -> Result<MarginCardOutcome, McpToolError> {
    require_readable(tx, &input.node_id)?;
    let block = load_block(tx, &input.node_id, &input.target_block_id)?.ok_or_else(|| {
        StoreError::PostNotFound(format!("{}/{}", input.node_id, input.target_block_id))
    })?;
    let (anchor_kind, anchor_value) = resolve_write_anchor(tx, &input.node_id, &block)?;
    if anchor_value != input.anchor_tx_id {
        return Err(McpToolError::StaleAnchor {
            given: input.anchor_tx_id,
            kind: anchor_kind,
            current: anchor_value,
        });
    }
    ensure_mcp_tables(tx)?;

    // Idempotent replay: an identical open proposal is returned, not duplicated.
    let existing = tx
        .query_row(
            &format!(
                "SELECT {CARD_COLUMNS} FROM margin_card_proposals \
                 WHERE node_id = ?1 AND target_block_id = ?2 AND anchor_tx_id = ?3 \
                   AND action = ?4 AND body = ?5 AND rationale = ?6 AND status = 'proposed' \
                 ORDER BY created_at, card_id LIMIT 1"
            ),
            params![
                input.node_id,
                input.target_block_id,
                input.anchor_tx_id,
                input.action.as_str(),
                input.body,
                input.rationale
            ],
            row_to_card,
        )
        .optional()?;
    if let Some(card) = existing {
        return Ok(MarginCardOutcome {
            card,
            idempotent_replay: true,
        });
    }

    let open: i64 = tx.query_row(
        "SELECT count(*) FROM margin_card_proposals \
         WHERE node_id = ?1 AND status = 'proposed'",
        params![input.node_id],
        |row| row.get(0),
    )?;
    if open.max(0) as usize >= MAX_OPEN_PROPOSALS_PER_NODE {
        return Err(McpToolError::OverBudget {
            node_id: input.node_id.clone(),
            open: open.max(0) as usize,
            max: MAX_OPEN_PROPOSALS_PER_NODE,
        });
    }
    if max_open_for_author < MAX_OPEN_PROPOSALS_PER_NODE {
        let author_open: usize = match normalized_model {
            Some(target_model) => {
                let matching_mcp: BTreeSet<String> = super::posture::matching_bot_actor_pubkeys_in(
                    tx,
                    author_pubkey,
                    Some(target_model),
                )?
                .into_iter()
                .collect();
                let mut stmt = tx.prepare(
                    "SELECT author_pubkey FROM margin_card_proposals \
                     WHERE node_id = ?1 AND status = 'proposed'",
                )?;
                let rows = stmt.query_map(params![input.node_id], |row| row.get::<_, String>(0))?;
                let mut count = 0usize;
                for row in rows {
                    let pk = row?;
                    if matching_mcp.contains(&pk)
                        || super::posture::model_for_actor_in(tx, &pk)?
                            .as_deref()
                            .is_some_and(|m| super::posture::model_matches(m, target_model))
                    {
                        count += 1;
                    }
                }
                count
            }
            None => open.max(0) as usize,
        };
        if author_open >= max_open_for_author {
            return Err(McpToolError::OverBudget {
                node_id: input.node_id.clone(),
                open: author_open,
                max: max_open_for_author,
            });
        }
    }

    let card_id = mint_card_id(&input.node_id, &input.target_block_id);
    let created_at = now_ms();
    let digest = card_digest(
        &card_id,
        input,
        anchor_kind,
        &block.head_hash,
        author_pubkey,
        created_at,
    );
    let author_sig = signing::sign_for_actor(tx, author_pubkey, &digest)?;
    tx.execute(
        "INSERT INTO margin_card_proposals(card_id, node_id, target_block_id, anchor_tx_id, \
                anchor_kind, anchor_head_hash, action, author_pubkey, body, rationale, \
                status, created_at, resolved_at, author_sig) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'proposed', ?11, NULL, ?12)",
        params![
            card_id,
            input.node_id,
            input.target_block_id,
            input.anchor_tx_id,
            anchor_kind,
            block.head_hash,
            input.action.as_str(),
            author_pubkey,
            input.body,
            input.rationale,
            created_at,
            author_sig.as_slice()
        ],
    )?;
    let card = tx
        .query_row(
            &format!("SELECT {CARD_COLUMNS} FROM margin_card_proposals WHERE card_id = ?1"),
            params![card_id],
            row_to_card,
        )
        .map_err(|_| StoreError::Internal("inserted margin card vanished".into()))?;
    Ok(MarginCardOutcome {
        card,
        idempotent_replay: false,
    })
}

/// Human decision over a proposed Margin Card (`resolve_margin_card`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarginCardDecision {
    #[serde(rename = "accept")]
    Accept,
    #[serde(rename = "modify")]
    Modify,
    #[serde(rename = "dismiss")]
    Dismiss,
}

/// Request to resolve a proposed Margin Card (`resolve_margin_card`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveMarginCardRequest {
    pub card_id: String,
    pub decision: MarginCardDecision,
    #[serde(default)]
    pub modified_text: Option<String>,
}

/// Outcome of `resolve_margin_card`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveMarginCardOutcome {
    pub card: MarginCardProposal,
    pub projection: Option<LiveProjection>,
    pub dpo_pair_id: Option<String>,
}

fn mint_dpo_id(card_id: &str, signal_source: &str, now: i64) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"stet.dpo.v1\0");
    hasher.update(card_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(signal_source.as_bytes());
    hasher.update(now.to_le_bytes());
    format!("dpo_{}", &hex::encode(hasher.finalize())[..24])
}

fn load_live_projection_row(
    conn: &Connection,
    doc_id: &str,
    block_id: &str,
) -> Result<Option<LiveProjection>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT doc_id, block_id, ordinal, kind, content, head_hash, updated_at \
             FROM live_projections WHERE doc_id = ?1 AND block_id = ?2",
            params![doc_id, block_id],
            |row| {
                Ok(LiveProjection {
                    doc_id: row.get(0)?,
                    block_id: row.get(1)?,
                    ordinal: row.get(2)?,
                    kind: ProjectionKind::from_stored(&row.get::<_, String>(3)?)
                        .map_err(super::stored_err)?,
                    content: row.get(4)?,
                    head_hash: row.get(5)?,
                    updated_at: row.get(6)?,
                })
            },
        )
        .optional()?)
}

fn mark_agent_block_in_local_meta(
    tx: &rusqlite::Transaction<'_>,
    doc_id: &str,
    block_id: &str,
) -> Result<(), StoreError> {
    let current_local_meta: Option<String> = tx
        .query_row(
            "SELECT local_meta_json FROM nodes WHERE id = ?1",
            params![doc_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(current_local_meta) = current_local_meta else {
        return Ok(());
    };
    let mut agent_blocks = super::protocol::read_agent_blocks_from_local_meta(&current_local_meta);
    if !agent_blocks.insert(block_id.to_owned()) {
        return Ok(());
    }
    let mut map = match serde_json::from_str::<Value>(&current_local_meta) {
        Ok(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    map.remove("agent_blocks_patch");
    map.insert(
        "agent_blocks".into(),
        Value::Array(agent_blocks.into_iter().map(Value::String).collect()),
    );
    let updated_local_meta = serde_json::to_string(&Value::Object(map))
        .map_err(|err| StoreError::Internal(err.to_string()))?;
    tx.execute(
        "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
        params![updated_local_meta, doc_id],
    )?;
    Ok(())
}

fn resolve_card_in(
    tx: &rusqlite::Transaction<'_>,
    request: &ResolveMarginCardRequest,
) -> Result<ResolveMarginCardOutcome, StoreError> {
    ensure_mcp_tables(tx)?;
    let card_id = request.card_id.trim();
    if card_id.is_empty() {
        return Err(StoreError::InvalidInput(
            "card_id must be a non-empty string".into(),
        ));
    }
    let card = tx
        .query_row(
            &format!("SELECT {CARD_COLUMNS} FROM margin_card_proposals WHERE card_id = ?1"),
            params![card_id],
            row_to_card,
        )
        .optional()?
        .ok_or_else(|| StoreError::PostNotFound(card_id.to_owned()))?;
    if card.status != "proposed" {
        return Err(StoreError::InvalidInput(format!(
            "margin card `{card_id}` is already resolved with status `{}`",
            card.status
        )));
    }
    let current_projection = load_live_projection_row(tx, &card.node_id, &card.target_block_id)?;
    let now = now_ms()
        .max(card.created_at)
        .max(
            current_projection
                .as_ref()
                .map(|p| p.updated_at.saturating_add(1))
                .unwrap_or(1),
        )
        .max(1);
    let mut dpo_pair_id: Option<String> = None;

    match request.decision {
        MarginCardDecision::Accept => {
            tx.execute(
                "UPDATE margin_card_proposals SET status = 'accepted', resolved_at = ?1 \
                 WHERE card_id = ?2",
                params![now, card_id],
            )?;
            if card.action == "INLINE_EDIT" && current_projection.is_some() {
                let head_hash = super::schema::sha256_hex(card.body.as_bytes());
                tx.execute(
                    "UPDATE live_projections SET content = ?1, head_hash = ?2, updated_at = ?3 \
                     WHERE doc_id = ?4 AND block_id = ?5",
                    params![
                        card.body,
                        head_hash,
                        now,
                        card.node_id,
                        card.target_block_id
                    ],
                )?;
                mark_agent_block_in_local_meta(tx, &card.node_id, &card.target_block_id)?;
            }
        }
        MarginCardDecision::Modify => {
            let modified = request
                .modified_text
                .as_deref()
                .filter(|text| !text.trim().is_empty())
                .ok_or_else(|| {
                    StoreError::InvalidInput(
                        "modified_text must be a non-empty string when decision is `modify`".into(),
                    )
                })?;
            tx.execute(
                "UPDATE margin_card_proposals SET status = 'accepted', resolved_at = ?1 \
                 WHERE card_id = ?2",
                params![now, card_id],
            )?;
            if current_projection.is_some() {
                let head_hash = super::schema::sha256_hex(modified.as_bytes());
                tx.execute(
                    "UPDATE live_projections SET content = ?1, head_hash = ?2, updated_at = ?3 \
                     WHERE doc_id = ?4 AND block_id = ?5",
                    params![modified, head_hash, now, card.node_id, card.target_block_id],
                )?;
            }
            if modified != card.body {
                super::posture::ensure_dpo_model_columns(tx)?;
                let card_model = super::posture::model_for_actor_in(tx, &card.author_pubkey)?;
                let id = mint_dpo_id(card_id, "human_edit_of_ai", now);
                tx.execute(
                    "INSERT INTO dpo_pairs(id, meme_or_node_id, prompt_context, preferred_text, \
                                           rejected_text, signal_source, weight, created_at, \
                                           card_id, proposer_pubkey, model_id) \
                     VALUES (?1, ?2, ?3, ?4, ?5, 'human_edit_of_ai', 1.0, ?6, ?7, ?8, ?9)",
                    params![
                        id,
                        card.node_id,
                        card.rationale,
                        modified,
                        card.body,
                        now,
                        card_id,
                        card.author_pubkey,
                        card_model
                    ],
                )?;
                dpo_pair_id = Some(id);
            }
        }
        MarginCardDecision::Dismiss => {
            tx.execute(
                "UPDATE margin_card_proposals SET status = 'dismissed', resolved_at = ?1 \
                 WHERE card_id = ?2",
                params![now, card_id],
            )?;
            if card.action == "INLINE_EDIT" {
                if let Some(ref block) = current_projection {
                    if block.content != card.body {
                        super::posture::ensure_dpo_model_columns(tx)?;
                        let card_model =
                            super::posture::model_for_actor_in(tx, &card.author_pubkey)?;
                        let id = mint_dpo_id(card_id, "ai_rejection", now);
                        tx.execute(
                            "INSERT INTO dpo_pairs(id, meme_or_node_id, prompt_context, \
                                                   preferred_text, rejected_text, signal_source, \
                                                   weight, created_at, card_id, proposer_pubkey, \
                                                   model_id) \
                             VALUES (?1, ?2, ?3, ?4, ?5, 'ai_rejection', 1.0, ?6, ?7, ?8, ?9)",
                            params![
                                id,
                                card.node_id,
                                card.rationale,
                                block.content,
                                card.body,
                                now,
                                card_id,
                                card.author_pubkey,
                                card_model
                            ],
                        )?;
                        dpo_pair_id = Some(id);
                    }
                }
            }
        }
    }

    let updated_card = tx
        .query_row(
            &format!("SELECT {CARD_COLUMNS} FROM margin_card_proposals WHERE card_id = ?1"),
            params![card_id],
            row_to_card,
        )
        .map_err(|_| StoreError::Internal("resolved margin card vanished".into()))?;
    super::active::record_margin_card_taste_evidence_in_tx(
        tx,
        &updated_card,
        request.decision,
        request.modified_text.as_deref(),
        now,
    )?;
    let updated_projection =
        load_live_projection_row(tx, &updated_card.node_id, &updated_card.target_block_id)?;
    Ok(ResolveMarginCardOutcome {
        card: updated_card,
        projection: updated_projection,
        dpo_pair_id,
    })
}

// ---- Vault methods ------------------------------------------------------------------------

impl Vault {
    /// List all margin card proposals in creation order (empty if table does not exist yet).
    pub fn list_margin_cards(&self) -> Result<Vec<MarginCardProposal>, StoreError> {
        self.writer.read(|conn| {
            if !table_exists(conn, "margin_card_proposals")? {
                return Ok(Vec::new());
            }
            let mut stmt = conn.prepare(&format!(
                "SELECT {CARD_COLUMNS} FROM margin_card_proposals ORDER BY created_at, card_id"
            ))?;
            let rows = stmt.query_map([], row_to_card)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Resolve a proposed margin card (`accept`, `modify`, or `dismiss`), updating
    /// `live_projections`, recording `dpo_pairs` and `taste_evidence`, and synchronizing the
    /// session-local `ActiveModeRunner` (budget + post-dismissal mute).
    pub fn resolve_margin_card(
        &self,
        request: ResolveMarginCardRequest,
    ) -> Result<ResolveMarginCardOutcome, StoreError> {
        let dismissed = request.decision == MarginCardDecision::Dismiss;
        let outcome = self
            .writer
            .write_value(move |tx| resolve_card_in(tx, &request))?;
        self.sync_resolved_margin_card_to_runner(&outcome.card.card_id, dismissed);
        Ok(outcome)
    }

    /// Create the margin card proposal table if this file lacks it.
    pub fn ensure_mcp_tables(&self) -> Result<(), StoreError> {
        self.writer.write(|tx| ensure_mcp_tables(tx)).map(|_| ())
    }

    /// `replay_node_lineage`: one visible block's classified history and transaction anchors.
    pub fn replay_node_lineage(
        &self,
        request: LineageRequest,
    ) -> Result<NodeLineage, McpToolError> {
        validate_id(&request.doc_id, "doc_id")?;
        validate_id(&request.block_id, "block_id")?;
        self.writer
            .read(move |conn| lineage_in(conn, &request))
            .map_err(McpToolError::from)
    }

    /// `get_recent_friction_events`: the newest stored bursts of one visible document.
    pub fn get_recent_friction_events(
        &self,
        request: FrictionRequest,
    ) -> Result<FrictionEvents, McpToolError> {
        validate_id(&request.doc_id, "doc_id")?;
        if let Some(limit) = request.limit {
            if !(1..=100).contains(&limit) {
                return Err(StoreError::InvalidInput("limit must be in 1..=100".into()).into());
            }
        }
        self.writer
            .read(move |conn| friction_in(conn, &request))
            .map_err(McpToolError::from)
    }

    /// `get_taste_profile`: the latest taste snapshots, active rules and evidence counts.
    pub fn get_taste_profile(&self) -> Result<TasteProfile, McpToolError> {
        self.writer.read(taste_in).map_err(McpToolError::from)
    }

    /// `get_cognitive_profile`: deterministic, cited metrics about one actor's visible rows.
    pub fn get_cognitive_profile(
        &self,
        request: CognitiveProfileRequest,
    ) -> Result<CognitiveProfile, McpToolError> {
        self.get_cognitive_profile_for_model(request, None)
    }

    /// `get_cognitive_profile` with optional per-model `ai_posture_by_model` filter.
    pub fn get_cognitive_profile_for_model(
        &self,
        request: CognitiveProfileRequest,
        model: Option<&str>,
    ) -> Result<CognitiveProfile, McpToolError> {
        let model_filter = super::posture::normalize_optional_model_id(model)?;
        let pubkey = match (request.scope, request.pubkey.as_deref()) {
            (ProfileScope::Peer, None) => {
                return Err(StoreError::InvalidInput("scope `peer` requires pubkey".into()).into())
            }
            (ProfileScope::Peer, Some(pubkey)) => {
                if !is_hex64(pubkey) {
                    return Err(StoreError::InvalidInput(
                        "pubkey must be 64 lowercase hex characters".into(),
                    )
                    .into());
                }
                pubkey.to_owned()
            }
            (ProfileScope::Own, Some(_)) => {
                return Err(StoreError::InvalidInput("scope `self` must omit pubkey".into()).into())
            }
            (ProfileScope::Own, None) => self.root_actor()?.pubkey,
        };
        let scope = request.scope;
        flatten(
            self.writer
                .read(move |conn| Ok(cognitive_in(conn, scope, &pubkey, model_filter.as_deref()))),
        )
    }

    /// `list_peer_slices`: strictly read-only enumeration of cryptographically verified peer
    /// slices stored in isolated `peer_slice_records` under `trust = "untrusted_peer"`.
    pub fn list_peer_slices(
        &self,
        request: ListPeerSlicesRequest,
    ) -> Result<ListPeerSlicesOutcome, McpToolError> {
        let filter_slice = request
            .slice_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let include_records = request.include_records.unwrap_or(true);
        let max_records = request.limit.unwrap_or(200).clamp(1, 500);
        let until = now_ms();

        flatten(self.read_only(
            move |conn| -> Result<Result<ListPeerSlicesOutcome, McpToolError>, StoreError> {
                if !table_exists(conn, "peer_slice_records")? {
                    return Ok(Ok(ListPeerSlicesOutcome { slices: Vec::new() }));
                }
                let slice_ids: Vec<String> = if let Some(ref only) = filter_slice {
                    let exists: i64 = conn.query_row(
                        "SELECT count(*) FROM peer_slice_records WHERE slice_id = ?1",
                        params![only],
                        |row| row.get(0),
                    )?;
                    if exists > 0 {
                        vec![only.clone()]
                    } else {
                        Vec::new()
                    }
                } else {
                    let mut stmt = conn.prepare(
                        "SELECT DISTINCT slice_id FROM peer_slice_records ORDER BY slice_id",
                    )?;
                    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };

                let mut slices = Vec::new();
                for slice_id in slice_ids {
                    let graph = match load_peer_slice_graph(conn, &slice_id, 0, until, None) {
                        Ok(g) => g,
                        Err(McpToolError::SliceUnavailable) => continue,
                        Err(other) => return Ok(Err(other)),
                    };
                    let peer_pubkey = graph
                        .nodes
                        .values()
                        .find(|n| n.author_role == AuthorRole::Human)
                        .or_else(|| graph.nodes.values().next())
                        .map(|n| n.author_pubkey.clone())
                        .or_else(|| {
                            graph
                                .arrows
                                .values()
                                .next()
                                .map(|a| a.author_pubkey.clone())
                        });

                    let mut memes_by_node: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
                    for arrow in graph.arrows.values() {
                        if arrow.role == ArrowRole::Associative
                            && arrow.arrow_type == ArrowType::TaggedWith
                        {
                            if let Some(target) = graph.nodes.get(&arrow.target_id) {
                                if target.kind == NodeKind::Meme {
                                    let label = target
                                        .content
                                        .trim()
                                        .trim_start_matches('#')
                                        .to_ascii_lowercase();
                                    if !label.is_empty() {
                                        memes_by_node
                                            .entry(arrow.source_id.clone())
                                            .or_default()
                                            .insert(label);
                                    }
                                }
                            }
                        }
                    }

                    let node_count = graph.nodes.len();
                    let arrow_count = graph.arrows.len();
                    let memes: Vec<String> = graph.memes_by_label.keys().cloned().collect();

                    let mut nodes = Vec::new();
                    let mut arrows = Vec::new();
                    if include_records {
                        let mut ordered_nodes: Vec<&Node> = graph.nodes.values().collect();
                        ordered_nodes.sort_by(|a, b| {
                            b.created_at
                                .cmp(&a.created_at)
                                .then_with(|| a.id.cmp(&b.id))
                        });
                        for n in ordered_nodes.into_iter().take(max_records) {
                            nodes.push(PeerSliceNodeView {
                                id: n.id.clone(),
                                kind: n.kind.as_str().to_owned(),
                                author_pubkey: n.author_pubkey.clone(),
                                author_role: n.author_role.as_str().to_owned(),
                                parent_id: n.parent_id.clone(),
                                content: n.content.clone(),
                                created_at: n.created_at,
                                memes: memes_by_node
                                    .get(&n.id)
                                    .map(|s| s.iter().cloned().collect())
                                    .unwrap_or_default(),
                            });
                        }
                        let mut ordered_arrows: Vec<&Arrow> = graph.arrows.values().collect();
                        ordered_arrows.sort_by(|a, b| {
                            b.created_at
                                .cmp(&a.created_at)
                                .then_with(|| a.id.cmp(&b.id))
                        });
                        for a in ordered_arrows.into_iter().take(max_records) {
                            let meta = parse_json_object(&a.meta_json);
                            let rationale = meta
                                .get("rationale")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned);
                            arrows.push(PeerSliceArrowView {
                                id: a.id.clone(),
                                source_id: a.source_id.clone(),
                                target_id: a.target_id.clone(),
                                role: a.role.as_str().to_owned(),
                                arrow_type: a.arrow_type.as_str().to_owned(),
                                status: a.status.as_str().to_owned(),
                                rationale,
                            });
                        }
                    }

                    slices.push(PeerSliceView {
                        label: slice_id.trim_start_matches('@').to_owned(),
                        slice_id,
                        peer_pubkey,
                        trust: "untrusted_peer".to_owned(),
                        node_count,
                        arrow_count,
                        truncated: graph.truncated
                            || node_count > max_records
                            || arrow_count > max_records,
                        memes,
                        nodes,
                        arrows,
                    });
                }

                Ok(Ok(ListPeerSlicesOutcome { slices }))
            },
        ))
    }

    /// `compute_superposition`: overlay two slice views of the visible graph (`solo` vs `solo`, or
    /// `solo` vs a cryptographically verified peer slice imported via `import_peer_jsonl`).
    pub fn compute_superposition(
        &self,
        request: SuperpositionRequest,
    ) -> Result<Superposition, McpToolError> {
        let slice_a = request.slice_a.trim();
        if slice_a.is_empty() {
            return Err(
                StoreError::InvalidInput("slice_a must be a non-empty string".into()).into(),
            );
        }
        let slice_b = request
            .slice_b
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("solo")
            .to_owned();
        if let Some(seed) = request.seed_meme.as_deref() {
            validate_id(seed, "seed_meme")?;
        }
        let window = request.time_window.clone().unwrap_or(TimeWindow {
            since: None,
            until: None,
        });
        for bound in [window.since, window.until].into_iter().flatten() {
            if bound < 0 {
                return Err(StoreError::InvalidInput(
                    "time_window bounds must be non-negative".into(),
                )
                .into());
            }
        }
        if let (Some(since), Some(until)) = (window.since, window.until) {
            if since > until {
                return Err(StoreError::InvalidInput(
                    "time_window.since must be <= time_window.until".into(),
                )
                .into());
            }
        }
        if slice_a == "solo" && slice_b == "solo" {
            self.writer
                .read(move |conn| superposition_in(conn, &request, &window))
                .map_err(McpToolError::from)
        } else {
            flatten(self.writer.read(move |conn| {
                Ok(cross_slice_superposition_in(
                    conn, &request, &slice_b, &window,
                ))
            }))
        }
    }

    /// `propose_margin_card`: write one proposal-only card as the derived bot author. Never
    /// touches node text, projections, or standing; a human decides later.
    pub fn propose_margin_card(
        &self,
        input: NewMarginCardProposal,
    ) -> Result<MarginCardOutcome, McpToolError> {
        self.propose_margin_card_for_model(input, "stet-mcp", None)
    }

    /// `propose_margin_card` attributed to a specific derived actor prefix (`"stet-mcp"` or
    /// `"active"`) and optional `model`, enforcing per-model `comment_only` and `max_open_cards`
    /// posture policies when `model` is specified.
    pub fn propose_margin_card_for_model(
        &self,
        input: NewMarginCardProposal,
        actor_prefix: &str,
        model: Option<&str>,
    ) -> Result<MarginCardOutcome, McpToolError> {
        validate_id(&input.node_id, "node_id")?;
        validate_id(&input.target_block_id, "target_block_id")?;
        validate_text(&input.rationale, "rationale", 2048)?;
        validate_text(&input.body, "body", 16384)?;
        if input.anchor_tx_id < 1 {
            return Err(StoreError::InvalidInput("anchor_tx_id must be >= 1".into()).into());
        }
        let (normalized_model, max_open_for_author) = if let Some(raw_model) = model {
            let eff = self.effective_model_policy(raw_model)?;
            if eff.comment_only && input.action == MarginCardAction::InlineEdit {
                return Err(StoreError::InvalidInput(format!(
                    "model policy restricts `{}` to COMMENT margin cards",
                    eff.model
                ))
                .into());
            }
            (Some(eff.model), eff.max_open_cards)
        } else {
            let overview = self.get_model_posture_policies()?;
            let wildcard_policy = overview
                .policies
                .iter()
                .find(|p| p.model == "*" || p.model == "default");
            let restricted_comment_only = wildcard_policy.is_some_and(|p| p.comment_only)
                || overview.models.iter().any(|m| m.comment_only);
            if restricted_comment_only && input.action == MarginCardAction::InlineEdit {
                return Err(StoreError::InvalidInput(
                    "unattributed margin card proposals are restricted to COMMENT while a model posture restriction is active; specify an authorized `model`".into(),
                )
                .into());
            }
            let wildcard_max = wildcard_policy.and_then(|p| p.max_open_cards);
            let restricted_model_max = overview
                .models
                .iter()
                .filter(|m| {
                    m.auto_adapted
                        || m.explicit_policy
                            .as_ref()
                            .and_then(|p| p.max_open_cards)
                            .is_some()
                })
                .map(|m| m.max_open_cards)
                .min();
            let effective_cap = match (wildcard_max, restricted_model_max) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => MAX_OPEN_PROPOSALS_PER_NODE,
            };
            (None, effective_cap)
        };
        let label = super::posture::derived_bot_label(actor_prefix, model)?;
        // Derived outside the proposal transaction: the writer is single-threaded, so the actor
        // must not be minted from inside a writer job.
        let author = self.ensure_derived_actor(AuthorRole::Bot, &label)?;
        flatten(self.writer.write_value(move |tx| {
            Ok(propose_card_in(
                tx,
                &input,
                &author.pubkey,
                normalized_model.as_deref(),
                max_open_for_author,
            ))
        }))
    }
}
