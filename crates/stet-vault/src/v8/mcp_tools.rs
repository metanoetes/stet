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
    canonical_heads, Actor, Arrow, ArrowStatus, AuthorRole, LiveProjection, Node, ProjectionKind,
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

/// The retrieval module's readable predicate, reproduced (that const is private). `vault_only`
/// through self or an ancestor, a pruned `ui_state`, or a pruned `replies_to` tombstone all hide a
/// node from every tool in this module.
const READABLE_PREDICATE: &str = "\
     ev.effective_visibility <> 'vault_only' \
     AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
     AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
     AND NOT EXISTS ( \
       SELECT 1 FROM arrows prune_a \
       WHERE prune_a.source_id = n.id AND prune_a.role = 'causal' \
         AND prune_a.type = 'replies_to' AND prune_a.status = 'pruned' \
     )";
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

fn readable_nodes(conn: &Connection) -> Result<BTreeMap<String, Node>, StoreError> {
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

fn table_exists(conn: &Connection, name: &str) -> Result<bool, StoreError> {
    let kind: Option<String> = conn
        .query_row(
            "SELECT type FROM sqlite_master WHERE name = ?1",
            params![name],
            |row| row.get(0),
        )
        .optional()?;
    Ok(kind.as_deref() == Some("table"))
}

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

fn is_hex64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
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
            let events: Vec<FrictionEvent> = rows.collect::<rusqlite::Result<_>>()?;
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TasteProfile {
    /// `true` when a global snapshot exists.
    pub available: bool,
    /// Latest global snapshot.
    pub global: Option<TasteSnapshotOut>,
    /// Latest snapshot per project/document scope (document scopes only when visible).
    pub scoped: Vec<TasteSnapshotOut>,
    /// Active rules (document-scoped rules only when the document is visible).
    pub rules: Vec<TasteRuleOut>,
    pub evidence_counts: Vec<TasteEvidenceCount>,
    pub evidence_cited: Vec<TasteEvidenceCited>,
    pub legacy_tables: BTreeMap<String, bool>,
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

    let mut evidence_counts: Vec<TasteEvidenceCount> = Vec::new();
    let mut evidence_cited: Vec<TasteEvidenceCited> = Vec::new();
    if has_evidence {
        let mut stmt = conn.prepare(
            "SELECT kind, polarity, count(*) FROM taste_evidence \
             GROUP BY kind, polarity ORDER BY kind, polarity",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(TasteEvidenceCount {
                kind: row.get(0)?,
                polarity: row.get(1)?,
                count: row.get::<_, i64>(2)?.max(0) as usize,
            })
        })?;
        for row in rows {
            evidence_counts.push(row?);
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

    let mut legacy_tables = BTreeMap::new();
    legacy_tables.insert("taste_snapshots".to_owned(), has_snapshots);
    legacy_tables.insert("taste_rules".to_owned(), has_rules);
    legacy_tables.insert("taste_evidence".to_owned(), has_evidence);

    Ok(TasteProfile {
        available: global.is_some(),
        global,
        scoped,
        rules,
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

/// Result of `get_cognitive_profile`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CognitiveProfile {
    pub scope: String,
    pub pubkey: String,
    pub actor: Actor,
    /// `stage1_deterministic`: computed from stored rows only, no model involved.
    pub stage: String,
    pub metrics: ProfileMetrics,
    pub claims: Vec<ProfileClaim>,
    pub limits: Vec<String>,
}

fn cognitive_in(
    conn: &Connection,
    scope: ProfileScope,
    pubkey: &str,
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
    let visible = readable_nodes(conn)?;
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

    // Arrows authored by the actor. Counts cover every authored arrow (no content there); only
    // arrows whose node endpoints are all visible are citable.
    let mut citable_arrows: Vec<Arrow> = Vec::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM arrows WHERE author_pubkey = ?1 ORDER BY created_at, id",
            super::ARROW_COLUMNS
        ))?;
        let rows = stmt.query_map(params![pubkey], super::row_to_arrow)?;
        for row in rows {
            let arrow = row?;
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
            let endpoints_visible = [&arrow.source_id, &arrow.target_id]
                .into_iter()
                .all(|endpoint| !all_node_ids.contains(endpoint) || visible.contains_key(endpoint));
            if endpoints_visible {
                citable_arrows.push(arrow);
            }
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

/// Result of `compute_superposition`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Superposition {
    pub slice_a: String,
    pub slice_b: String,
    /// `solo_only`: Stage 1 has no P2P slice data, so both slices are the local view.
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
    /// Jaccard similarity of the two node sets (`|A∩B| / |A∪B|`); identical views give `1.0`.
    pub interference: f64,
    /// Fraction of shared arrows with at least one surviving witness on a visible node.
    pub coherence: f64,
    pub witnesses: Vec<WitnessOut>,
    /// The shared node DTOs, capped.
    pub nodes: Vec<Node>,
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

    /// The v7 `margin_cards.kind` spelling, for UI parity.
    pub fn legacy_kind(self) -> &'static str {
        match self {
            MarginCardAction::Comment => "comment",
            MarginCardAction::InlineEdit => "inline_edit",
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
    let now = now_ms().max(card.created_at).max(1);
    let current_projection = load_live_projection_row(tx, &card.node_id, &card.target_block_id)?;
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
                let id = mint_dpo_id(card_id, "human_edit_of_ai", now);
                tx.execute(
                    "INSERT INTO dpo_pairs(id, meme_or_node_id, prompt_context, preferred_text, \
                                           rejected_text, signal_source, weight, created_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, 'human_edit_of_ai', 1.0, ?6)",
                    params![id, card.node_id, card.rationale, modified, card.body, now],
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
                        let id = mint_dpo_id(card_id, "ai_rejection", now);
                        tx.execute(
                            "INSERT INTO dpo_pairs(id, meme_or_node_id, prompt_context, \
                                                   preferred_text, rejected_text, signal_source, \
                                                   weight, created_at) \
                             VALUES (?1, ?2, ?3, ?4, ?5, 'ai_rejection', 1.0, ?6)",
                            params![
                                id,
                                card.node_id,
                                card.rationale,
                                block.content,
                                card.body,
                                now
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
    /// `live_projections` and recording `dpo_pairs` preference signals where applicable.
    pub fn resolve_margin_card(
        &self,
        request: ResolveMarginCardRequest,
    ) -> Result<ResolveMarginCardOutcome, StoreError> {
        self.writer
            .write_value(move |tx| resolve_card_in(tx, &request))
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
                .read(move |conn| Ok(cognitive_in(conn, scope, &pubkey))),
        )
    }

    /// `compute_superposition`: overlay two slice views of the visible graph. Stage 1 has one
    /// slice (`solo`), so both views are the local graph and the result says so.
    pub fn compute_superposition(
        &self,
        request: SuperpositionRequest,
    ) -> Result<Superposition, McpToolError> {
        for slice in [Some(&request.slice_a), request.slice_b.as_ref()]
            .into_iter()
            .flatten()
        {
            if slice != "solo" {
                return Err(McpToolError::SliceUnavailable);
            }
        }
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
        self.writer
            .read(move |conn| superposition_in(conn, &request, &window))
            .map_err(McpToolError::from)
    }

    /// `propose_margin_card`: write one proposal-only card as the derived bot author. Never
    /// touches node text, projections, or standing; a human decides later.
    pub fn propose_margin_card(
        &self,
        input: NewMarginCardProposal,
    ) -> Result<MarginCardOutcome, McpToolError> {
        validate_id(&input.node_id, "node_id")?;
        validate_id(&input.target_block_id, "target_block_id")?;
        validate_text(&input.rationale, "rationale", 2048)?;
        validate_text(&input.body, "body", 16384)?;
        if input.anchor_tx_id < 1 {
            return Err(StoreError::InvalidInput("anchor_tx_id must be >= 1".into()).into());
        }
        // Derived outside the proposal transaction: the writer is single-threaded, so the actor
        // must not be minted from inside a writer job.
        let author = self.ensure_derived_actor(AuthorRole::Bot, "stet-mcp")?;
        flatten(
            self.writer
                .write_value(move |tx| Ok(propose_card_in(tx, &input, &author.pubkey))),
        )
    }
}
