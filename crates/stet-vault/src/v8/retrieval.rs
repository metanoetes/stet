//! Field retrieval over the v8/v8.1 graph: three-way RRF entry, homogeneous vector indexing,
//! read-only WAL `ReaderPool` execution, epoch-cached `TopologySnapshot`, stance-aware PPR with
//! topological lenses (`default` | `spar` | `crossover` | `lineage`), and local subgraphs.
//!
//! Read queries execute on `Vault::read_only` (`ReaderPool` on file-backed WAL vaults) with zero
//! writer-queue blocking and zero lazy index writes. Candidate scoring lives in pure `crate::field`.
//! Every read applies the recursive effective visibility gate, the prune admission rule, `as_of`
//! validity, the macro/semantic retrieval floor (`DEFAULT_RETRIEVAL_KINDS`), and the explicit
//! abstention floor.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::field::ppr::{ppr_with_stance, EdgeStance, PprOptions, SignedPprEdge};
use crate::field::rrf::{fuse, FuseOptions, Route, RouteCandidate, RouteList, RouteRank};
use crate::store::{DurableAck, StoreError};

use super::embedding::{
    cosine_similarity, hash_embedding_384, is_zero_vector, normalize_embedding_model_id,
    vector_blob, vector_from_blob, ACTIVE_EMBEDDING_SPACE_KEY, DEFAULT_EMBEDDING_SPACE,
    EMBEDDING_DIM,
};
use super::model::{
    Arrow, ArrowRole, ArrowStatus, ArrowType, ArrowWitness, AuthorRole, Node, NodeKind,
};
use super::{row_to_node, Vault};

/// Cosine floor a `nodes_vec` / `nodes_semantic_vec` candidate must clear to enter the vector route.
pub const VECTOR_MIN_SIMILARITY: f64 = 0.25;

/// Default Macro + Semantic retrieval floor when `kinds` is omitted (`SPEC.md` §3.1, `WP-U2`).
///
/// Excludes intermediate 4.1s `l2_burst` `snapshot` drafts and `tool_run` logs unless explicitly
/// requested via `kinds`.
pub const DEFAULT_RETRIEVAL_KINDS: &[NodeKind] = &[
    NodeKind::TurnUser,
    NodeKind::TurnAssistant,
    NodeKind::Block,
    NodeKind::Span,
    NodeKind::TraceGloss,
    NodeKind::Meme,
    NodeKind::Motif,
];

const READABLE_JOIN: &str = "JOIN node_effective_visibility ev ON ev.node_id = n.id";

/// Scoped SQLite `EXISTS (...)` predicate matching a pruned human-or-self-authored
/// `causal.replies_to` tombstone for node alias `n`.
pub(crate) const PRUNED_REPLY_TOMBSTONE_EXISTS: &str = "\
     EXISTS ( \
       SELECT 1 FROM arrows prune_a \
       WHERE prune_a.source_id = n.id AND prune_a.role = 'causal' \
         AND prune_a.type = 'replies_to' AND prune_a.status = 'pruned' \
         AND (prune_a.author_pubkey = n.author_pubkey \
              OR prune_a.author_pubkey IN (SELECT pubkey FROM actors WHERE author_role = 'human')) \
     )";

/// Canonical fail-closed SQLite readability predicate for node alias `n` joined with
/// `node_effective_visibility ev`. Excludes `vault_only`, `ui_state = 'pruned'`, truthy
/// `off_the_record`, and human/self-pruned `causal.replies_to` tombstones.
pub(crate) const READABLE_PREDICATE: &str = "\
     ev.effective_visibility <> 'vault_only' \
     AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
     AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
     AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0 \
     AND NOT EXISTS ( \
       SELECT 1 FROM arrows prune_a \
       WHERE prune_a.source_id = n.id AND prune_a.role = 'causal' \
         AND prune_a.type = 'replies_to' AND prune_a.status = 'pruned' \
         AND (prune_a.author_pubkey = n.author_pubkey \
              OR prune_a.author_pubkey IN (SELECT pubkey FROM actors WHERE author_role = 'human')) \
     )";

const NODE_READ_COLUMNS: &str = "\
     n.id, n.kind, n.author_pubkey, n.author_role, n.parent_id, n.span_start, n.span_end, \
     n.content, n.visibility, n.publish_after, n.meta_json, n.created_at, n.author_sig, \
     n.local_meta_json";

/// Topological PPR edge-reweighting lens (`SPEC.md` §5.4, `WP-U5`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopologyLens {
    /// Standard `session_day`-spread conductance over active (`valid_until IS NULL`) edges.
    #[default]
    Default,
    /// Grounded adversarial sparring: `3.0x` on `contradicts` & `rejects`, boosts `#meme`s with
    /// `ghost_hits >= 2`, and surfaces unbacked load-bearing claims.
    Spar,
    /// Cross-notebook synthesis: `2.5x` across `motif` hubs, `synthesizes`, `abstracts`, `aliases`,
    /// and bridging `#meme` hubs while dampening local `contains`/`replies_to`.
    Crossover,
    /// Full intellectual biography: traverses `causal`, `compilation`, and `associative.supersedes`
    /// while including retired (`valid_until IS NOT NULL`) edges and `snapshot` nodes.
    Lineage,
}

impl TopologyLens {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Spar => "spar",
            Self::Crossover => "crossover",
            Self::Lineage => "lineage",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" | "" => Some(Self::Default),
            "spar" => Some(Self::Spar),
            "crossover" => Some(Self::Crossover),
            "lineage" => Some(Self::Lineage),
            _ => None,
        }
    }
}

fn default_lens_name() -> String {
    "default".to_owned()
}

/// Input to `search_field`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SearchFieldRequest {
    /// Full-text query; non-blank, at most 4096 characters.
    pub query: String,
    /// Optional kind filter (defaults to [`DEFAULT_RETRIEVAL_KINDS`] when `None`).
    #[serde(default)]
    pub kinds: Option<Vec<NodeKind>>,
    /// Point-in-time bound. Nodes created after this are excluded.
    #[serde(default)]
    pub as_of: Option<i64>,
    /// Minimum normalized fused score, inclusive. Default 0.20.
    #[serde(default)]
    pub min_score: Option<f64>,
    /// Maximum returned hits, 1..=100. Default 10.
    #[serde(default)]
    pub limit: Option<usize>,
    /// A precomputed query vector. MCP does not accept this field; hosts may supply a local model
    /// embedding. When absent `stet-vaultd` consults [`super::EmbedderGate`] and falls back cleanly
    /// to homogeneous `nodes_vec` (`fnv1a-384-v1`).
    #[serde(default, skip_serializing)]
    pub query_embedding: Option<Vec<f32>>,
}

/// One route's rank/similarity for a returned candidate.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchRouteRank {
    /// `bm25`, `vector`, or `meme`.
    pub route: String,
    /// One-based rank in that route.
    pub rank: usize,
    /// Normalized route similarity in [0,1].
    pub similarity: f64,
}

/// One search result.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchHit {
    /// The immutable node payload.
    pub node: Node,
    /// Normalized weighted RRF score.
    pub score: f64,
    /// Best per-route similarity.
    pub confidence: f64,
    /// Per-route evidence.
    pub routes: Vec<SearchRouteRank>,
}

/// Result of `search_field`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchFieldResult {
    /// Fused hits, best first.
    pub items: Vec<SearchHit>,
    /// True when no hit cleared the floor (or no route had a usable candidate).
    pub abstained: bool,
    /// Applied point-in-time bound.
    pub as_of: i64,
    /// Applied score floor.
    pub min_score: f64,
    /// Applied result cap.
    pub limit: usize,
    /// Candidates considered across all three routes before the floor/limit.
    pub candidate_count: usize,
    /// Number of full-text terms after query tokenization.
    pub terms: usize,
}

/// Input to `walk_arrows`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WalkArrowsRequest {
    /// Content-node seeds. One to sixteen; duplicates are ignored.
    pub seed_ids: Vec<String>,
    /// Optional role filter.
    #[serde(default)]
    pub roles: Option<Vec<ArrowRole>>,
    /// Optional type filter.
    #[serde(default)]
    pub types: Option<Vec<ArrowType>>,
    /// Topological PPR reweighting lens (`default` | `spar` | `crossover` | `lineage`).
    #[serde(default)]
    pub lens: Option<TopologyLens>,
    /// Point-in-time bound.
    #[serde(default)]
    pub as_of: Option<i64>,
    /// Absolute PPR-mass floor, inclusive. Default 0.01.
    #[serde(default)]
    pub min_score: Option<f64>,
    /// Maximum returned content nodes, 1..=100. Default 30.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// A shortest seed-to-result path over active arrows.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WalkPath {
    /// Node ids in order from seed to result.
    pub node_ids: Vec<String>,
    /// Arrow ids used between consecutive node ids.
    pub arrow_ids: Vec<String>,
}

/// One PPR result node.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WalkNode {
    /// Immutable node payload.
    pub node: Node,
    /// Personalized PageRank mass.
    pub score: f64,
    /// Deterministic shortest path from a seed (a seeded node has empty paths).
    pub path: WalkPath,
    /// Epistemic stance bucket relative to query seeds (`"endorsed"` | `"contested"` | `"superseded"`).
    #[serde(default = "default_endorsed_stance")]
    pub stance: String,
    /// Net signed stance polarity in `[-1.0, 1.0]`.
    #[serde(default = "default_positive_polarity")]
    pub polarity: f64,
}

fn default_endorsed_stance() -> String {
    "endorsed".to_owned()
}

fn default_positive_polarity() -> f64 {
    1.0
}

/// Result of `walk_arrows`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WalkArrowsResult {
    /// PPR nodes that cleared the floor, best first.
    pub nodes: Vec<WalkNode>,
    /// The arrows used by those shortest paths.
    pub arrows: Vec<Arrow>,
    /// Witness rows for those arrows.
    pub witnesses: Vec<ArrowWitness>,
    /// True when no node cleared the floor or no seed survived.
    pub abstained: bool,
    /// Applied point-in-time bound.
    pub as_of: i64,
    /// Applied PPR mass floor.
    pub min_score: f64,
    /// Number of requested seeds that were missing, hidden or pruned.
    pub dropped_seeds: usize,
    /// PPR iterations executed.
    pub iterations: usize,
    /// Final L1 iteration delta.
    pub delta: f64,
    /// Applied topological lens (`"default"` | `"spar"` | `"crossover"` | `"lineage"`).
    #[serde(default = "default_lens_name")]
    pub lens: String,
    /// Under `lens = "spar"`, walked claims carrying incoming structure/abstraction without any
    /// incoming `supports` arrow ("unbacked load-bearing claims").
    #[serde(default)]
    pub unbacked_claims: Vec<String>,
    /// Unread/surfaced salient crawler findings anchored directly to the walked region.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subconscious_inbox: Vec<super::memome::RegionInboxItem>,
}

/// One arrow in a node's local graph.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubgraphArrow {
    /// The Arrow row.
    pub arrow: Arrow,
    /// `out`, `in`, or `witness` when this node asserts the relation but is not an endpoint.
    pub direction: String,
    /// Witness rows for this arrow.
    pub witnesses: Vec<ArrowWitness>,
}

/// Local directional meme-graph for one node.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeSubgraph {
    /// The content node.
    pub node: Node,
    /// Arrows incident to or witnessed by the node (only visible endpoints retained).
    pub arrows: Vec<SubgraphArrow>,
    /// Distinct UTC session days present in the returned witnesses.
    pub session_days: Vec<String>,
    /// Unread/surfaced salient crawler findings anchored to this node or its incident arrows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subconscious_inbox: Vec<super::memome::RegionInboxItem>,
}

/// Request to upsert a 384-d embedding vector (`upsert_embedding` RPC).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertEmbeddingRequest {
    pub node_id: String,
    pub embedding: Vec<f32>,
    #[serde(default)]
    pub model: Option<String>,
}

/// Request to list readable (non-`vault_only`) nodes needing async semantic embedding backfill.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListUnembeddedNodesRequest {
    pub model: String,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// One readable node returned by `list_unembedded_nodes`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSemanticNode {
    pub node_id: String,
    pub kind: NodeKind,
    pub content: String,
}

/// Outcome of `list_unembedded_nodes`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListUnembeddedNodesOutcome {
    pub model: String,
    pub items: Vec<PendingSemanticNode>,
}

// ---- Epoch-Invalidated Compact Topology Snapshot (`WP-U2`) ---------------------------------

#[derive(Clone, Debug)]
pub(crate) struct CompactNodeMeta {
    pub id: String,
    pub kind: NodeKind,
    pub author_role: AuthorRole,
    pub parent_id: Option<String>,
    pub created_at: i64,
    pub readable: bool,
    pub is_l2_burst: bool,
    pub is_crawler_finding: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct CompactArrowMeta {
    pub id: String,
    pub source_id: String,
    pub target_id: String,
    pub role: ArrowRole,
    pub arrow_type: ArrowType,
    pub status: ArrowStatus,
    pub weight: f64,
    pub canon_hits: i64,
    pub ghost_hits: i64,
    pub valid_from: i64,
    pub valid_until: Option<i64>,
    pub created_at: i64,
}

/// Heap-light in-memory graph topology snapshot (`WP-U2`): zero `content` or `automerge_doc` blobs.
#[derive(Clone, Debug)]
pub(crate) struct TopologySnapshot {
    pub epoch: u64,
    pub external_epoch: u64,
    pub nodes: Vec<CompactNodeMeta>,
    pub node_index: BTreeMap<String, u32>,
    pub arrows: Vec<CompactArrowMeta>,
    pub semantic_meta: BTreeMap<String, String>,
    pub active_embedding_space: Option<String>,
}

struct ReadTxGuard<'a> {
    conn: &'a Connection,
    active: bool,
}

impl<'a> ReadTxGuard<'a> {
    fn begin(conn: &'a Connection) -> Result<Self, StoreError> {
        if conn.is_autocommit() {
            conn.execute_batch("BEGIN DEFERRED;")?;
            Ok(Self { conn, active: true })
        } else {
            Ok(Self {
                conn,
                active: false,
            })
        }
    }

    fn finish(mut self) -> Result<(), StoreError> {
        if self.active {
            let res = self.conn.execute_batch("COMMIT;");
            if res.is_ok() {
                self.active = false;
            }
            res?;
        }
        Ok(())
    }
}

impl Drop for ReadTxGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.conn.execute_batch("ROLLBACK;");
            self.active = false;
        }
    }
}

impl TopologySnapshot {
    pub(crate) fn load(
        conn: &Connection,
        epoch: u64,
        external_epoch: u64,
    ) -> Result<Self, StoreError> {
        let read_tx = ReadTxGuard::begin(conn)?;

        let pruned_reply_sources: BTreeSet<String> = {
            let mut stmt = conn.prepare(
                "SELECT a.source_id FROM arrows a \
                 JOIN nodes n ON n.id = a.source_id \
                 WHERE a.role = 'causal' AND a.type = 'replies_to' AND a.status = 'pruned' \
                   AND (a.author_pubkey = n.author_pubkey \
                        OR a.author_pubkey IN (SELECT pubkey FROM actors WHERE author_role = 'human'))",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
        };

        let mut nodes = Vec::new();
        let mut node_index = BTreeMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT n.id, n.kind, n.author_role, n.parent_id, n.created_at, \
                        ev.effective_visibility, \
                        COALESCE(json_extract(n.meta_json, '$.ui_state'), ''), \
                        COALESCE(json_extract(n.local_meta_json, '$.ui_state'), ''), \
                        COALESCE(json_extract(n.meta_json, '$.snapshot_role'), ''), \
                        (COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) <> 0), \
                        (COALESCE(json_extract(n.meta_json, '$.crawler_finding'), 0) <> 0) \
                 FROM nodes n \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 ORDER BY n.created_at, n.id",
            )?;
            let rows = stmt.query_map([], |row| {
                let id: String = row.get(0)?;
                let kind =
                    NodeKind::from_stored(&row.get::<_, String>(1)?).map_err(super::stored_err)?;
                let author_role = AuthorRole::from_stored(&row.get::<_, String>(2)?)
                    .map_err(super::stored_err)?;
                let parent_id: Option<String> = row.get(3)?;
                let created_at: i64 = row.get(4)?;
                let eff_vis: String = row.get(5)?;
                let meta_ui: String = row.get(6)?;
                let local_ui: String = row.get(7)?;
                let snap_role: String = row.get(8)?;
                let is_otr: bool = row.get::<_, i64>(9)? != 0;
                let is_crawler_finding: bool = row.get::<_, i64>(10)? != 0;
                Ok((
                    id,
                    kind,
                    author_role,
                    parent_id,
                    created_at,
                    eff_vis,
                    meta_ui,
                    local_ui,
                    snap_role,
                    is_otr,
                    is_crawler_finding,
                ))
            })?;
            for row in rows {
                let (
                    id,
                    kind,
                    author_role,
                    parent_id,
                    created_at,
                    eff_vis,
                    meta_ui,
                    local_ui,
                    snap_role,
                    is_otr,
                    is_crawler_finding,
                ) = row?;
                let readable = eff_vis != "vault_only"
                    && meta_ui != "pruned"
                    && local_ui != "pruned"
                    && !is_otr
                    && !pruned_reply_sources.contains(&id);
                let is_l2_burst = kind == NodeKind::Snapshot && snap_role == "l2_burst";
                let idx = nodes.len() as u32;
                node_index.insert(id.clone(), idx);
                nodes.push(CompactNodeMeta {
                    id,
                    kind,
                    author_role,
                    parent_id,
                    created_at,
                    readable,
                    is_l2_burst,
                    is_crawler_finding,
                });
            }
        }

        let arrows = {
            let mut stmt = conn.prepare(
                "SELECT id, source_id, target_id, role, type, status, weight, \
                        canon_hits, ghost_hits, valid_from, valid_until, created_at \
                 FROM arrows ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(CompactArrowMeta {
                    id: row.get(0)?,
                    source_id: row.get(1)?,
                    target_id: row.get(2)?,
                    role: ArrowRole::from_stored(&row.get::<_, String>(3)?)
                        .map_err(super::stored_err)?,
                    arrow_type: ArrowType::from_stored(&row.get::<_, String>(4)?)
                        .map_err(super::stored_err)?,
                    status: ArrowStatus::from_stored(&row.get::<_, String>(5)?)
                        .map_err(super::stored_err)?,
                    weight: row.get(6)?,
                    canon_hits: row.get(7)?,
                    ghost_hits: row.get(8)?,
                    valid_from: row.get(9)?,
                    valid_until: row.get(10)?,
                    created_at: row.get(11)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let semantic_meta = semantic_embedding_models(conn)?;
        let active_embedding_space = read_active_embedding_space(conn)?;
        read_tx.finish()?;

        Ok(Self {
            epoch,
            external_epoch,
            nodes,
            node_index,
            arrows,
            semantic_meta,
            active_embedding_space,
        })
    }

    #[inline]
    pub(crate) fn readable_node_at(&self, id: &str, as_of: i64) -> Option<&CompactNodeMeta> {
        let idx = *self.node_index.get(id)?;
        let meta = self.nodes.get(idx as usize)?;
        (meta.readable && meta.created_at <= as_of).then_some(meta)
    }

    pub(crate) fn readable_id_set(&self, as_of: i64) -> BTreeSet<String> {
        self.nodes
            .iter()
            .filter(|n| n.readable && n.created_at <= as_of)
            .map(|n| n.id.clone())
            .collect()
    }
}

pub(crate) fn read_active_embedding_space(conn: &Connection) -> Result<Option<String>, StoreError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM vault_meta WHERE key = ?1",
            params![ACTIVE_EMBEDDING_SPACE_KEY],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let parsed: Option<String> = serde_json::from_str(&raw).ok();
    Ok(parsed
        .map(|s| normalize_embedding_model_id(&s))
        .filter(|s| !s.is_empty()))
}

/// True when `(kind, meta_json)` is eligible for vector indexing (`SPEC.md` §5.1).
///
/// Raw `l2_burst` snapshots and `tool_run` logs are excluded from both `nodes_vec` and
/// `nodes_semantic_vec`.
pub(crate) fn is_vector_indexable_meta(kind: NodeKind, meta_json: &str) -> bool {
    if kind == NodeKind::ToolRun {
        return false;
    }
    if kind == NodeKind::Snapshot {
        if let Ok(v) = serde_json::from_str::<Value>(meta_json) {
            if v.get("snapshot_role").and_then(Value::as_str) == Some("l2_burst") {
                return false;
            }
        }
    }
    true
}

fn query_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    for ch in query.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() || ch == '_' {
            current.push(ch);
        } else if !current.is_empty() {
            let term = std::mem::take(&mut current);
            if !terms.contains(&term) {
                terms.push(term);
            }
            if terms.len() == 32 {
                break;
            }
        }
    }
    if terms.len() < 32 && !current.is_empty() && !terms.contains(&current) {
        terms.push(current);
    }
    terms
}

fn fts_expression(terms: &[String]) -> Option<String> {
    if terms.is_empty() {
        return None;
    }
    Some(
        terms
            .iter()
            .map(|term| {
                let safe: String = term
                    .chars()
                    .filter(|ch| ch.is_alphanumeric() || *ch == '_')
                    .collect();
                format!("\"{safe}\"")
            })
            .collect::<Vec<_>>()
            .join(" OR "),
    )
}

fn bm25_similarity(bm25: f64) -> f64 {
    if !bm25.is_finite() {
        return 0.0;
    }
    // SQLite FTS5 `bm25()` is smaller (more negative) for stronger hits, but when a term appears in
    // >= 50% of a small corpus its Robertson-Sparck Jones IDF `ln((N - df + 0.5)/(df + 0.5))` goes
    // >= 0, making `bm25() >= 0` even on exact lexical matches. A clamped logistic sigmoid maps
    // `(-inf, +inf) -> (0, 1]` strictly monotonically without dropping genuine FTS5 matches.
    let clamped = bm25.clamp(-40.0, 40.0);
    (1.0 / (1.0 + clamped.exp())).clamp(1e-9, 1.0)
}

fn effective_search_kinds(kinds: &Option<Vec<NodeKind>>) -> BTreeSet<String> {
    match kinds {
        Some(values) => values.iter().map(|kind| kind.as_str().to_owned()).collect(),
        None => DEFAULT_RETRIEVAL_KINDS
            .iter()
            .map(|kind| kind.as_str().to_owned())
            .collect(),
    }
}

fn hydrate_nodes_by_ids(
    conn: &Connection,
    ids: &[String],
) -> Result<BTreeMap<String, Node>, StoreError> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let placeholders = (1..=ids.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("SELECT {NODE_READ_COLUMNS} FROM nodes n WHERE n.id IN ({placeholders})");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(ids.iter()), row_to_node)?;
    let mut out = BTreeMap::new();
    for row in rows {
        let node = row?;
        out.insert(node.id.clone(), node);
    }
    Ok(out)
}

fn hydrate_arrows_by_ids(
    conn: &Connection,
    ids: &BTreeSet<String>,
) -> Result<Vec<Arrow>, StoreError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = (1..=ids.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT id, source_id, target_id, role, type, votes, weight, canon_hits, ghost_hits, \
                author_pubkey, status, valid_from, valid_until, meta_json, created_at, author_sig \
         FROM arrows WHERE id IN ({placeholders}) ORDER BY id"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(ids.iter()), super::row_to_arrow)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Raw KNN neighbours from a homogeneous `vec0` table (`nodes_vec` or `nodes_semantic_vec`).
fn knn_rows_from_table(
    conn: &Connection,
    table_name: &'static str,
    query_vector: &[f32],
    pool: usize,
) -> Result<Vec<(String, [f32; EMBEDDING_DIM])>, StoreError> {
    if is_zero_vector(query_vector) {
        return Ok(Vec::new());
    }
    let blob = vector_blob(query_vector).map_err(StoreError::InvalidInput)?;
    let sql =
        format!("SELECT node_id, embedding FROM {table_name} WHERE embedding MATCH ?1 AND k = ?2");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![blob, pool as i64], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, stored) = row?;
        match vector_from_blob(&stored) {
            Some(vector) => out.push((id, vector)),
            None => {
                return Err(StoreError::Internal(format!(
                    "{table_name} row {id} is not a {EMBEDDING_DIM}-f32 blob"
                )))
            }
        }
    }
    Ok(out)
}

/// Vector-route candidates from `table_name` whose true cosine clears [`VECTOR_MIN_SIMILARITY`].
fn vector_candidates_from_table(
    conn: &Connection,
    table_name: &'static str,
    query_vector: &[f32],
    pool: usize,
) -> Result<Vec<(String, f64)>, StoreError> {
    Ok(knn_rows_from_table(conn, table_name, query_vector, pool)?
        .into_iter()
        .filter_map(|(id, stored)| {
            let cosine = cosine_similarity(query_vector, &stored);
            (cosine >= VECTOR_MIN_SIMILARITY).then_some((id, cosine.max(0.0)))
        })
        .collect())
}

/// `(id, content)` of every vector-eligible node that has no `nodes_vec` row, in id order.
pub(crate) fn nodes_missing_vectors(
    conn: &Connection,
) -> Result<Vec<(String, String)>, StoreError> {
    let indexed: BTreeSet<String> = {
        let mut stmt = conn.prepare("SELECT node_id FROM nodes_vec")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
    };
    let mut missing = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id FROM nodes \
             WHERE kind <> 'tool_run' \
               AND COALESCE(json_extract(meta_json, '$.snapshot_role'), '') <> 'l2_burst' \
             ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for id in rows {
            let id = id?;
            if !indexed.contains(&id) {
                missing.push(id);
            }
        }
    }
    let mut out = Vec::with_capacity(missing.len());
    let mut stmt = conn.prepare("SELECT content FROM nodes WHERE id = ?1")?;
    for id in missing {
        let content = stmt.query_row(params![id], |row| row.get::<_, String>(0))?;
        out.push((id, content));
    }
    Ok(out)
}

/// Write the deterministic local `fnv1a-384-v1` embedding of one node's content into `nodes_vec`.
pub(crate) fn index_node_vector(
    conn: &Connection,
    node_id: &str,
    content: &str,
) -> Result<bool, StoreError> {
    let vector = hash_embedding_384(content);
    if is_zero_vector(&vector) {
        return Ok(false);
    }
    let blob = vector_blob(&vector).map_err(StoreError::Internal)?;
    conn.execute("DELETE FROM nodes_vec WHERE node_id = ?1", params![node_id])?;
    conn.execute(
        "INSERT INTO nodes_vec(node_id, embedding) VALUES (?1, ?2)",
        params![node_id, blob],
    )?;
    Ok(true)
}

/// Index `node_id` into `nodes_vec` inside its creation transaction if eligible (`WP-U1`).
pub(crate) fn index_node_vector_if_eligible(
    conn: &Connection,
    node_id: &str,
    kind: NodeKind,
    meta_json: &str,
    content: &str,
) -> Result<bool, StoreError> {
    if !is_vector_indexable_meta(kind, meta_json) {
        return Ok(false);
    }
    index_node_vector(conn, node_id, content)
}

/// Indexed `#meme` candidate recall using `idx_arrows_target` (`WP-U2`).
fn meme_candidates_indexed(
    conn: &Connection,
    terms: &[String],
    snapshot: &TopologySnapshot,
    allowed_kinds: &BTreeSet<String>,
    as_of: i64,
) -> Result<Vec<(String, f64)>, StoreError> {
    let Some(expr) = fts_expression(terms) else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare(
        "SELECT id, bm25(nodes_fts) FROM nodes_fts \
         WHERE nodes_fts MATCH ?1 ORDER BY bm25(nodes_fts) LIMIT 32",
    )?;
    let rows = stmt.query_map(params![expr], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
    })?;
    let mut memes: BTreeMap<String, f64> = BTreeMap::new();
    for row in rows {
        let (id, bm) = row?;
        if let Some(meta) = snapshot.readable_node_at(&id, as_of) {
            if meta.kind == NodeKind::Meme {
                memes.insert(id, bm25_similarity(bm));
            }
        }
    }
    if memes.is_empty() {
        return Ok(Vec::new());
    }

    let mut candidates: BTreeMap<String, f64> = BTreeMap::new();
    let include_memes = allowed_kinds.contains(NodeKind::Meme.as_str());
    let mut tag_stmt = conn.prepare(
        "SELECT source_id FROM arrows \
         WHERE target_id = ?1 AND role = 'associative' AND type = 'tagged_with' \
           AND status <> 'pruned' AND weight > 0 \
           AND valid_from <= ?2 AND (valid_until IS NULL OR valid_until > ?2)",
    )?;
    for (meme_id, similarity) in &memes {
        if include_memes {
            let entry = candidates.entry(meme_id.clone()).or_insert(0.0);
            *entry = entry.max(*similarity);
        }
        let tagged_rows = tag_stmt.query_map(params![meme_id, as_of], |r| r.get::<_, String>(0))?;
        for tagged_src in tagged_rows {
            let src_id = tagged_src?;
            let Some(source_meta) = snapshot.readable_node_at(&src_id, as_of) else {
                continue;
            };
            if !allowed_kinds.contains(source_meta.kind.as_str()) {
                continue;
            }
            let entry = candidates.entry(src_id).or_insert(0.0);
            *entry = entry.max(0.8 * *similarity);
        }
    }
    Ok(candidates.into_iter().collect())
}

fn sorted_candidates(mut values: Vec<(String, f64)>) -> Vec<RouteCandidate> {
    values.retain(|(_, similarity)| similarity.is_finite() && *similarity > 0.0);
    values.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    values
        .into_iter()
        .map(|(id, similarity)| RouteCandidate { id, similarity })
        .collect()
}

/// Read `node_id -> model` map from `v8_embedding_meta`.
pub(crate) fn semantic_embedding_models(
    conn: &Connection,
) -> Result<BTreeMap<String, String>, StoreError> {
    let mut stmt = conn.prepare("SELECT node_id, model FROM v8_embedding_meta")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (nid, model) = row?;
        out.insert(nid, normalize_embedding_model_id(&model));
    }
    Ok(out)
}

impl Vault {
    /// Return (or atomically refresh on `ReaderPool`) the epoch-stamped [`TopologySnapshot`] (`WP-U2`),
    /// invalidating automatically on both in-process writes (`writer.epoch()`) and cross-process
    /// SQLite commits (`PRAGMA data_version`).
    pub(crate) fn topology_snapshot(&self) -> Result<Arc<TopologySnapshot>, StoreError> {
        let target_epoch = self.writer.epoch();
        let target_ext_epoch = self.readers.external_epoch()?;
        if let Ok(guard) = self.topology_cache.lock() {
            if let Some(existing) = &*guard {
                if existing.epoch == target_epoch && existing.external_epoch == target_ext_epoch {
                    return Ok(Arc::clone(existing));
                }
            }
        }
        let built = self
            .read_only(move |conn| TopologySnapshot::load(conn, target_epoch, target_ext_epoch))?;
        let arc = Arc::new(built);
        if let Ok(mut guard) = self.topology_cache.lock() {
            let live_epoch = self.writer.epoch();
            let live_ext_epoch = self.readers.current_external_epoch();
            let cached_is_strictly_newer = guard.as_ref().is_some_and(|existing| {
                (existing.epoch, existing.external_epoch) > (target_epoch, target_ext_epoch)
            });
            if live_epoch == target_epoch
                && live_ext_epoch == target_ext_epoch
                && !cached_is_strictly_newer
            {
                *guard = Some(Arc::clone(&arc));
            }
        }
        Ok(arc)
    }

    /// Return the vault's active neural embedding space (or `"fnv1a-384-v1"` when none is set).
    pub fn active_embedding_space(&self) -> Result<String, StoreError> {
        let snap = self.topology_snapshot()?;
        Ok(snap
            .active_embedding_space
            .clone()
            .unwrap_or_else(|| DEFAULT_EMBEDDING_SPACE.to_owned()))
    }

    /// Store (or replace) one node's 384-d lexical/raw vector in `nodes_vec`.
    pub fn upsert_embedding(
        &self,
        node_id: &str,
        vector: &[f32],
    ) -> Result<DurableAck, StoreError> {
        if vector.len() != EMBEDDING_DIM {
            return Err(StoreError::InvalidInput(format!(
                "embedding must contain {EMBEDDING_DIM} dimensions"
            )));
        }
        let blob = vector_blob(vector).map_err(StoreError::InvalidInput)?;
        let node_id = node_id.to_owned();
        self.writer.write(move |tx| {
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT kind, meta_json FROM nodes WHERE id = ?1",
                    params![node_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((kind_raw, meta_json)) = row else {
                return Err(StoreError::PostNotFound(node_id.clone()));
            };
            let kind = NodeKind::from_stored(&kind_raw).map_err(super::stored_err)?;
            if !is_vector_indexable_meta(kind, &meta_json) {
                return Err(StoreError::InvalidInput(
                    "l2_burst snapshots and tool_run nodes cannot be vector-indexed".into(),
                ));
            }
            tx.execute("DELETE FROM nodes_vec WHERE node_id = ?1", params![node_id])?;
            tx.execute(
                "INSERT INTO nodes_vec(node_id, embedding) VALUES (?1, ?2)",
                params![node_id, blob],
            )?;
            Ok(())
        })
    }

    /// Store (or replace) one node's 384-d semantic vector in homogeneous `nodes_semantic_vec`
    /// under `model` (`WP-U1`).
    ///
    /// - Enforces single `active_embedding_space`: switching to a new `model` atomically clears
    ///   stale vectors from the previous neural model so two neural spaces never mix.
    /// - Leaves `nodes_vec` (`fnv1a-384-v1`) intact for instant zero-scan offline fallback.
    /// - Fails closed on `vault_only` nodes and refuses `l2_burst` / `tool_run` rows.
    pub fn upsert_semantic_embedding(
        &self,
        node_id: &str,
        vector: &[f32],
        model: &str,
    ) -> Result<DurableAck, StoreError> {
        let clean_model = normalize_embedding_model_id(model);
        if clean_model.is_empty() {
            return Err(StoreError::InvalidInput(
                "semantic embedding model must not be empty".into(),
            ));
        }
        if vector.len() != EMBEDDING_DIM {
            return Err(StoreError::InvalidInput(format!(
                "embedding must contain {EMBEDDING_DIM} dimensions"
            )));
        }
        let blob = vector_blob(vector).map_err(StoreError::InvalidInput)?;
        let node_id = node_id.trim().to_owned();
        if node_id.is_empty() {
            return Err(StoreError::InvalidInput("node_id must not be empty".into()));
        }
        self.writer.write(move |tx| {
            let row: Option<(String, String, String, String)> = tx
                .query_row(
                    "SELECT n.content, n.kind, n.meta_json, ev.effective_visibility \
                     FROM nodes n JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.id = ?1",
                    params![node_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((content, kind_raw, meta_json, eff_vis)) = row else {
                return Err(StoreError::PostNotFound(node_id.clone()));
            };
            if eff_vis == "vault_only" {
                return Err(StoreError::VaultOnly(node_id.clone()));
            }
            let kind = NodeKind::from_stored(&kind_raw).map_err(super::stored_err)?;
            if !is_vector_indexable_meta(kind, &meta_json) {
                return Err(StoreError::InvalidInput(
                    "l2_burst snapshots and tool_run nodes cannot be semantically embedded".into(),
                ));
            }

            let prev_space = read_active_embedding_space(tx)?;
            if prev_space.as_deref() != Some(clean_model.as_str()) {
                tx.execute("DELETE FROM nodes_semantic_vec", [])?;
                tx.execute("DELETE FROM v8_embedding_meta", [])?;
                let space_json = serde_json::to_string(&clean_model)
                    .map_err(|e| StoreError::Internal(e.to_string()))?;
                tx.execute(
                    "INSERT INTO vault_meta(key, value) VALUES (?1, ?2) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![ACTIVE_EMBEDDING_SPACE_KEY, space_json],
                )?;
            }

            let content_hash = super::schema::sha256_hex(content.as_bytes());
            let now = super::now_ms();
            tx.execute(
                "DELETE FROM nodes_semantic_vec WHERE node_id = ?1",
                params![node_id],
            )?;
            tx.execute(
                "INSERT INTO nodes_semantic_vec(node_id, embedding) VALUES (?1, ?2)",
                params![node_id, blob],
            )?;
            tx.execute(
                "INSERT INTO v8_embedding_meta(node_id, model, content_hash, updated_at) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(node_id) DO UPDATE SET \
                   model = excluded.model, \
                   content_hash = excluded.content_hash, \
                   updated_at = excluded.updated_at",
                params![node_id, clean_model, content_hash, now],
            )?;
            Ok(())
        })
    }

    /// Backfill up to `limit` readable non-`vault_only` nodes using the daemon-owned [`super::EmbedderGate`].
    pub fn backfill_semantic_embeddings(&self, limit: Option<usize>) -> Result<usize, StoreError> {
        let Some(model) = self.embedder.active_model() else {
            return Ok(0);
        };
        let pending = self.list_unembedded_nodes(ListUnembeddedNodesRequest { model, limit })?;
        if pending.items.is_empty() {
            return Ok(0);
        }
        let texts: Vec<String> = pending.items.iter().map(|i| i.content.clone()).collect();
        let Some((resolved_model, vectors)) = self
            .embedder
            .embed_non_vault_only_batch(&texts)
            .map_err(StoreError::Internal)?
        else {
            return Ok(0);
        };
        let mut written = 0usize;
        for (item, vec) in pending.items.iter().zip(vectors.iter()) {
            self.upsert_semantic_embedding(&item.node_id, vec, &resolved_model)?;
            written += 1;
        }
        Ok(written)
    }

    /// Return up to `limit` readable (strictly non-`vault_only`) nodes with substantive text that
    /// have not yet been embedded under `request.model`.
    pub fn list_unembedded_nodes(
        &self,
        request: ListUnembeddedNodesRequest,
    ) -> Result<ListUnembeddedNodesOutcome, StoreError> {
        let model = normalize_embedding_model_id(&request.model);
        if model.is_empty() {
            return Err(StoreError::InvalidInput("model must not be empty".into()));
        }
        let limit = request.limit.unwrap_or(16).clamp(1, 128);
        self.read_only(move |conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT n.id, n.kind, n.content, n.meta_json, n.local_meta_json, em.model, em.content_hash \
                 FROM nodes n {READABLE_JOIN} \
                 LEFT JOIN v8_embedding_meta em ON em.node_id = n.id \
                 WHERE {READABLE_PREDICATE} \
                   AND length(trim(n.content)) > 0 \
                   AND n.kind <> 'tool_run' \
                   AND COALESCE(json_extract(n.meta_json, '$.snapshot_role'), '') <> 'l2_burst' \
                 ORDER BY CASE WHEN n.kind = 'meme' THEN 0 WHEN n.kind = 'motif' THEN 1 ELSE 2 END, \
                          n.created_at DESC, n.id ASC"
            ))?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    NodeKind::from_stored(&row.get::<_, String>(1)?).map_err(super::stored_err)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ))
            })?;
            let mut items = Vec::new();
            for row in rows {
                let (
                    node_id,
                    kind,
                    content,
                    meta_json,
                    local_meta_json,
                    existing_model,
                    existing_hash,
                ) = row?;
                // Low-entropy micro turns without composition friction (`"go"`, `"ok"`, `"y"`) stay
                // losslessly stored and FTS5-searchable without burning neural embedding calls.
                if kind == NodeKind::TurnUser
                    && super::credo_prompts::is_micro_turn_node(
                        &content,
                        &meta_json,
                        &local_meta_json,
                    )
                {
                    continue;
                }
                let c_hash = super::schema::sha256_hex(content.as_bytes());
                let normalized_existing_model = existing_model
                    .as_deref()
                    .map(normalize_embedding_model_id);
                if normalized_existing_model.as_deref() == Some(model.as_str())
                    && existing_hash.as_deref() == Some(c_hash.as_str())
                {
                    continue;
                }
                items.push(PendingSemanticNode {
                    node_id,
                    kind,
                    content,
                });
                if items.len() >= limit {
                    break;
                }
            }
            Ok(ListUnembeddedNodesOutcome { model, items })
        })
    }

    /// Three-way entry recall (BM25 + homogeneous sqlite-vec KNN + active meme tags), RRF and abstention.
    pub fn search_field(
        &self,
        request: SearchFieldRequest,
    ) -> Result<SearchFieldResult, StoreError> {
        if request.query.trim().is_empty() {
            return Err(StoreError::InvalidInput("query must not be blank".into()));
        }
        if request.query.chars().count() > 4096 {
            return Err(StoreError::InvalidInput(
                "query must be at most 4096 characters".into(),
            ));
        }
        let limit = request.limit.unwrap_or(10);
        if !(1..=100).contains(&limit) {
            return Err(StoreError::InvalidInput("limit must be in 1..=100".into()));
        }
        let min_score = request.min_score.unwrap_or(0.20);
        if !(min_score.is_finite() && (0.0..=1.0).contains(&min_score)) {
            return Err(StoreError::InvalidInput(
                "min_score must be in [0,1]".into(),
            ));
        }
        if let Some(explicit) = &request.query_embedding {
            if explicit.len() != EMBEDDING_DIM {
                return Err(StoreError::InvalidInput(format!(
                    "query_embedding must contain {EMBEDDING_DIM} dimensions"
                )));
            }
        }

        let as_of = request.as_of.unwrap_or_else(super::now_ms);
        let terms = query_terms(&request.query);
        let explicit_trace_gloss = request
            .kinds
            .as_ref()
            .is_some_and(|ks| ks.contains(&NodeKind::TraceGloss));
        let allowed_kinds = effective_search_kinds(&request.kinds);
        let snapshot = self.topology_snapshot()?;

        // Select the single homogeneous vector table (`nodes_semantic_vec` vs `nodes_vec`) and
        // query vector before entering the read pool (`WP-U1`).
        let (vec_table, query_vector): (&'static str, Vec<f32>) = if let Some(explicit_vec) =
            request.query_embedding.clone()
        {
            let table = if !snapshot.semantic_meta.is_empty() {
                "nodes_semantic_vec"
            } else {
                "nodes_vec"
            };
            (table, explicit_vec)
        } else if !snapshot.semantic_meta.is_empty() {
            if let Some((gate_model, gate_vec)) = self.embedder.embed_query(&request.query) {
                let norm_gate_model = normalize_embedding_model_id(&gate_model);
                if snapshot.active_embedding_space.as_deref() == Some(norm_gate_model.as_str()) {
                    ("nodes_semantic_vec", gate_vec.to_vec())
                } else {
                    ("nodes_vec", hash_embedding_384(&request.query).to_vec())
                }
            } else {
                ("nodes_vec", hash_embedding_384(&request.query).to_vec())
            }
        } else {
            ("nodes_vec", hash_embedding_384(&request.query).to_vec())
        };

        let limit_for_query = limit.max(1);
        let terms_count = terms.len();

        self.read_only(move |conn| {
            let pool = (limit_for_query * 8).max(64);

            let mut bm25_list = Vec::new();
            if let Some(expr) = fts_expression(&terms) {
                let mut stmt = conn.prepare(
                    "SELECT id, bm25(nodes_fts) FROM nodes_fts \
                     WHERE nodes_fts MATCH ?1 ORDER BY bm25(nodes_fts) LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![expr, pool as i64], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
                })?;
                for row in rows {
                    let (id, bm) = row?;
                    if let Some(meta) = snapshot.readable_node_at(&id, as_of) {
                        if allowed_kinds.contains(meta.kind.as_str())
                            && (explicit_trace_gloss || !meta.is_crawler_finding)
                        {
                            bm25_list.push((id, bm25_similarity(bm)));
                        }
                    }
                }
            }

            let raw_knn = vector_candidates_from_table(
                conn,
                vec_table,
                &query_vector,
                (limit_for_query * 8).max(128),
            )?;
            let mut vec_best: BTreeMap<String, f64> = BTreeMap::new();
            for (id, sim) in raw_knn {
                let Some(meta) = snapshot.readable_node_at(&id, as_of) else {
                    continue;
                };
                if !allowed_kinds.contains(meta.kind.as_str())
                    || (!explicit_trace_gloss && meta.is_crawler_finding)
                {
                    continue;
                }
                let entry = vec_best.entry(id).or_insert(0.0);
                *entry = entry.max(sim);
            }
            let vector: Vec<(String, f64)> = vec_best.into_iter().collect();
            let meme = meme_candidates_indexed(conn, &terms, &snapshot, &allowed_kinds, as_of)?;

            let routes = vec![
                RouteList {
                    route: Route::Bm25,
                    candidates: sorted_candidates(bm25_list),
                },
                RouteList {
                    route: Route::Vector,
                    candidates: sorted_candidates(vector),
                },
                RouteList {
                    route: Route::Meme,
                    candidates: sorted_candidates(meme),
                },
            ];
            let options = FuseOptions {
                min_score,
                limit,
                ..FuseOptions::default()
            };
            let fused = fuse(&routes, &options);
            let winner_ids: Vec<String> = fused.items.iter().map(|i| i.id.clone()).collect();
            let hydrated = hydrate_nodes_by_ids(conn, &winner_ids)?;

            let items = fused
                .items
                .into_iter()
                .filter_map(|item| {
                    let node = hydrated.get(&item.id)?.clone();
                    if !allowed_kinds.contains(node.kind.as_str()) {
                        return None;
                    }
                    Some(SearchHit {
                        node,
                        score: item.score,
                        confidence: item.confidence,
                        routes: item
                            .routes
                            .into_iter()
                            .map(
                                |RouteRank {
                                     route,
                                     rank,
                                     similarity,
                                 }| SearchRouteRank {
                                    route: route.as_str().to_owned(),
                                    rank,
                                    similarity,
                                },
                            )
                            .collect(),
                    })
                })
                .collect::<Vec<_>>();

            Ok(SearchFieldResult {
                abstained: items.is_empty(),
                items,
                as_of,
                min_score,
                limit,
                candidate_count: fused.candidate_count,
                terms: terms_count,
            })
        })
    }

    /// Bi-temporal personalized PageRank traversal over `Arc<TopologySnapshot>` with topological lenses.
    pub fn walk_arrows(&self, request: WalkArrowsRequest) -> Result<WalkArrowsResult, StoreError> {
        if request.seed_ids.is_empty() || request.seed_ids.len() > 16 {
            return Err(StoreError::InvalidInput(
                "seed_ids must contain between 1 and 16 ids".into(),
            ));
        }
        let limit = request.limit.unwrap_or(30);
        if !(1..=100).contains(&limit) {
            return Err(StoreError::InvalidInput("limit must be 1..=100".into()));
        }
        let min_score = request.min_score.unwrap_or(0.01);
        if !(min_score.is_finite() && (0.0..=1.0).contains(&min_score)) {
            return Err(StoreError::InvalidInput(
                "min_score must be in [0,1]".into(),
            ));
        }
        let as_of = request.as_of.unwrap_or_else(super::now_ms);
        let lens = request.lens.unwrap_or_default();
        let role_filter: Option<BTreeSet<String>> = request
            .roles
            .as_ref()
            .map(|roles| roles.iter().map(|role| role.as_str().to_owned()).collect());
        let type_filter: Option<BTreeSet<String>> = request
            .types
            .as_ref()
            .map(|types| types.iter().map(|kind| kind.as_str().to_owned()).collect());
        let include_snapshots_and_tools = lens == TopologyLens::Lineage
            || role_filter
                .as_ref()
                .is_some_and(|r| r.contains(ArrowRole::Compilation.as_str()));

        let snapshot = self.topology_snapshot()?;
        let visible_ids = snapshot.readable_id_set(as_of);

        let mut seen = BTreeSet::new();
        let mut seeds = Vec::new();
        let mut seed_set = BTreeSet::new();
        let mut dropped_seeds = 0usize;
        for seed in &request.seed_ids {
            if !seen.insert(seed.clone()) {
                continue;
            }
            if visible_ids.contains(seed) {
                seeds.push(seed.clone());
                seed_set.insert(seed.clone());
            } else {
                dropped_seeds += 1;
            }
        }
        if seeds.is_empty() {
            return Ok(empty_walk(as_of, min_score, dropped_seeds, lens));
        }

        // Filter candidate arrows by temporal validity and lens rules entirely in RAM.
        let time_valid_arrows: Vec<&CompactArrowMeta> = snapshot
            .arrows
            .iter()
            .filter(|a| {
                if a.status == ArrowStatus::Pruned || a.weight <= 0.0 || a.valid_from > as_of {
                    return false;
                }
                if lens == TopologyLens::Lineage {
                    let allowed_lineage = a.role == ArrowRole::Causal
                        || a.role == ArrowRole::Compilation
                        || (a.role == ArrowRole::Associative
                            && a.arrow_type == ArrowType::Supersedes);
                    if !allowed_lineage {
                        return false;
                    }
                    true
                } else {
                    a.valid_until.is_none_or(|u| u > as_of)
                }
            })
            .collect();

        let endpoints: Vec<(String, String, String)> = time_valid_arrows
            .iter()
            .map(|a| (a.id.clone(), a.source_id.clone(), a.target_id.clone()))
            .collect();
        let visible_arrow_ids = visible_arrow_ids_set(&endpoints, &visible_ids);

        let filtered_arrows: Vec<&CompactArrowMeta> = time_valid_arrows
            .into_iter()
            .filter(|arrow| {
                if !visible_arrow_ids.contains(&arrow.id) {
                    return false;
                }
                if super::memome::is_crawler_anchor_type(&arrow.arrow_type) {
                    return false;
                }
                if !include_snapshots_and_tools {
                    for ep in [&arrow.source_id, &arrow.target_id] {
                        if !seed_set.contains(ep) {
                            if let Some(meta) = snapshot.readable_node_at(ep, as_of) {
                                if meta.kind == NodeKind::ToolRun || meta.is_l2_burst {
                                    return false;
                                }
                            }
                        }
                    }
                }
                role_filter
                    .as_ref()
                    .map(|set| set.contains(arrow.role.as_str()))
                    .unwrap_or(true)
                    && type_filter
                        .as_ref()
                        .map(|set| set.contains(arrow.arrow_type.as_str()))
                        .unwrap_or(true)
            })
            .collect();

        // Always compute `#meme` `tagged_with` hub degree for IDF inverse-log damping so generic
        // super-hubs (e.g. `#scar`, `#note`, `#draft`) do not bleed across unrelated domains.
        let mut meme_ghost_totals: BTreeMap<&str, i64> = BTreeMap::new();
        let mut meme_distinct_sources: BTreeMap<&str, usize> = BTreeMap::new();
        let mut incoming_support_targets: BTreeSet<&str> = BTreeSet::new();
        let mut incoming_load_targets: BTreeSet<&str> = BTreeSet::new();
        for a in &filtered_arrows {
            if a.arrow_type == ArrowType::TaggedWith {
                *meme_distinct_sources
                    .entry(a.target_id.as_str())
                    .or_insert(0) += 1;
                if matches!(lens, TopologyLens::Spar | TopologyLens::Crossover) {
                    *meme_ghost_totals.entry(a.target_id.as_str()).or_insert(0) += a.ghost_hits;
                }
            }
            if matches!(lens, TopologyLens::Spar | TopologyLens::Crossover) {
                if a.arrow_type == ArrowType::Supports {
                    incoming_support_targets.insert(a.target_id.as_str());
                }
                if matches!(
                    a.arrow_type,
                    ArrowType::Abstracts | ArrowType::RepliesTo | ArrowType::Synthesizes
                ) {
                    incoming_load_targets.insert(a.target_id.as_str());
                }
            }
        }

        let edges: Vec<SignedPprEdge> = filtered_arrows
            .iter()
            .map(|arrow| {
                let stance = match arrow.arrow_type {
                    ArrowType::Contradicts | ArrowType::Rejects => EdgeStance::Contested,
                    ArrowType::Supersedes => EdgeStance::Supersedes,
                    _ => EdgeStance::Endorsing,
                };
                let mult = match lens {
                    TopologyLens::Default | TopologyLens::Lineage => 1.0,
                    TopologyLens::Spar => match arrow.arrow_type {
                        ArrowType::Contradicts | ArrowType::Rejects => 3.0,
                        ArrowType::Supersedes => 1.5,
                        ArrowType::TaggedWith
                            if arrow.ghost_hits > 0
                                || meme_ghost_totals
                                    .get(arrow.target_id.as_str())
                                    .copied()
                                    .unwrap_or(0)
                                    >= 2 =>
                        {
                            1.85
                        }
                        _ => 1.0,
                    },
                    TopologyLens::Crossover => match arrow.arrow_type {
                        ArrowType::Synthesizes | ArrowType::Aliases | ArrowType::Abstracts => 2.5,
                        ArrowType::MemberOf => 2.25,
                        ArrowType::TaggedWith
                            if meme_distinct_sources
                                .get(arrow.target_id.as_str())
                                .copied()
                                .unwrap_or(0)
                                >= 2 =>
                        {
                            2.0
                        }
                        ArrowType::Contains | ArrowType::RepliesTo => 0.5,
                        _ => 1.0,
                    },
                };
                // IDF hub-degree damping on `#meme` `tagged_with` edges:
                // `weight / (1.0 + ln(degree))` preserves strong conduction through specific
                // topic memes while suppressing cross-domain bleed through high-degree super-hubs.
                let idf_factor = if arrow.arrow_type == ArrowType::TaggedWith {
                    let deg = meme_distinct_sources
                        .get(arrow.target_id.as_str())
                        .copied()
                        .unwrap_or(1)
                        .max(1);
                    1.0 / (1.0 + (deg as f64).ln())
                } else {
                    1.0
                };
                SignedPprEdge {
                    source: arrow.source_id.clone(),
                    target: arrow.target_id.clone(),
                    weight: (arrow.weight * mult * idf_factor).max(1e-6),
                    stance,
                }
            })
            .collect();

        let result = ppr_with_stance(
            &seeds,
            &edges,
            &PprOptions {
                alpha: 0.85,
                tolerance: 1e-10,
                max_iterations: 100,
                min_mass: min_score,
                limit,
            },
        )
        .map_err(|error| StoreError::Internal(error.to_string()))?;

        let adjacency = adjacency_from_compact_arrows(&filtered_arrows);
        let paths = shortest_paths(&seeds, &adjacency);

        let mut winner_node_ids = Vec::with_capacity(result.items.len());
        let mut used_arrow_ids = BTreeSet::new();
        let mut unbacked_claims = Vec::new();
        for entry in &result.items {
            let Some(meta) = snapshot.readable_node_at(&entry.id, as_of) else {
                continue;
            };
            if !include_snapshots_and_tools
                && !seed_set.contains(&entry.id)
                && (meta.kind == NodeKind::ToolRun || meta.is_l2_burst)
            {
                continue;
            }
            if lens == TopologyLens::Spar
                && matches!(meta.kind, NodeKind::Block | NodeKind::TurnUser)
                && incoming_load_targets.contains(entry.id.as_str())
                && !incoming_support_targets.contains(entry.id.as_str())
            {
                unbacked_claims.push(entry.id.clone());
            }
            if let Some((_, arrs)) = paths.get(&entry.id) {
                used_arrow_ids.extend(arrs.iter().cloned());
            }
            winner_node_ids.push(entry.id.clone());
        }

        let used_arrows_for_hydration = used_arrow_ids;
        let result_items = result.items;
        let iterations = result.iterations;
        let delta = result.delta;

        self.read_only(move |conn| {
            let hydrated_nodes = hydrate_nodes_by_ids(conn, &winner_node_ids)?;
            let mut node_items = Vec::with_capacity(hydrated_nodes.len());
            for entry in &result_items {
                let Some(node) = hydrated_nodes.get(&entry.id) else {
                    continue;
                };
                let path = paths
                    .get(&entry.id)
                    .map(|(nodes, arrows)| WalkPath {
                        node_ids: nodes.clone(),
                        arrow_ids: arrows.clone(),
                    })
                    .unwrap_or_else(|| WalkPath {
                        node_ids: vec![entry.id.clone()],
                        arrow_ids: Vec::new(),
                    });
                node_items.push(WalkNode {
                    node: node.clone(),
                    score: entry.score,
                    path,
                    stance: entry.stance.as_str().to_owned(),
                    polarity: entry.polarity,
                });
            }
            let arrows = hydrate_arrows_by_ids(conn, &used_arrows_for_hydration)?;
            let arrow_id_set: BTreeSet<String> = arrows.iter().map(|a| a.id.clone()).collect();
            let witnesses = load_witnesses_indexed(conn, &arrow_id_set)?;
            let mut region_ids: BTreeSet<String> =
                node_items.iter().map(|wn| wn.node.id.clone()).collect();
            region_ids.extend(arrow_id_set.iter().cloned());
            let subconscious_inbox =
                super::memome::surface_region_inbox_in_conn(conn, &region_ids, 8)?;
            Ok(WalkArrowsResult {
                abstained: node_items.is_empty(),
                as_of,
                min_score,
                dropped_seeds,
                nodes: node_items,
                arrows,
                witnesses,
                iterations,
                delta,
                lens: lens.as_str().to_owned(),
                unbacked_claims,
                subconscious_inbox,
            })
        })
    }

    /// Reconstruct one visible node's local directional graph from witnesses and incident arrows.
    pub fn get_node_subgraph(&self, node_id: &str) -> Result<Option<NodeSubgraph>, StoreError> {
        let node_id = node_id.to_owned();
        let snapshot = self.topology_snapshot()?;
        let now = super::now_ms();
        if snapshot.readable_node_at(&node_id, now).is_none() {
            return Ok(None);
        }
        let visible_ids = snapshot.readable_id_set(now);
        let all_node_ids: BTreeSet<String> = snapshot.nodes.iter().map(|n| n.id.clone()).collect();
        let endpoints: Vec<(String, String, String)> = snapshot
            .arrows
            .iter()
            .map(|a| (a.id.clone(), a.source_id.clone(), a.target_id.clone()))
            .collect();
        let visible_arrow_ids = visible_arrow_ids_set(&endpoints, &visible_ids);

        self.read_only(move |conn| {
            let hydrated = hydrate_nodes_by_ids(conn, std::slice::from_ref(&node_id))?;
            let Some(node) = hydrated.get(&node_id).cloned() else {
                return Ok(None);
            };
            let witness_rows = {
                let mut stmt = conn.prepare(
                    "SELECT content_node_id, arrow_id, survived, session_day, created_at \
                     FROM arrow_witnesses WHERE content_node_id = ?1 ORDER BY arrow_id",
                )?;
                let rows = stmt.query_map(params![node_id], |row| {
                    Ok(ArrowWitness {
                        content_node_id: row.get(0)?,
                        arrow_id: row.get(1)?,
                        survived: row.get::<_, i64>(2)? != 0,
                        session_day: row.get(3)?,
                        created_at: row.get(4)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut arrows = BTreeMap::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT id, source_id, target_id, role, type, votes, weight, canon_hits, \
                            ghost_hits, author_pubkey, status, valid_from, valid_until, \
                            meta_json, created_at, author_sig \
                     FROM arrows WHERE source_id = ?1 OR target_id = ?1 \
                     ORDER BY created_at, id",
                )?;
                let rows = stmt.query_map(params![node_id], super::row_to_arrow)?;
                for row in rows {
                    let arrow = row?;
                    arrows.insert(arrow.id.clone(), arrow);
                }
            }
            for witness in &witness_rows {
                if arrows.contains_key(&witness.arrow_id) {
                    continue;
                }
                if let Some(arrow) = super::arrow_in_tx(conn, &witness.arrow_id)? {
                    arrows.insert(arrow.id.clone(), arrow);
                }
            }

            let retained: Vec<Arrow> = arrows
                .into_values()
                .filter(|arrow| {
                    [&arrow.source_id, &arrow.target_id]
                        .into_iter()
                        .filter(|endpoint| *endpoint != &node.id)
                        .all(|endpoint| match all_node_ids.contains(endpoint) {
                            true => visible_ids.contains(endpoint),
                            false => visible_arrow_ids.contains(endpoint),
                        })
                })
                .collect();

            let retained_ids: BTreeSet<String> =
                retained.iter().map(|arrow| arrow.id.clone()).collect();
            let all_witnesses = load_witnesses_indexed(conn, &retained_ids)?;
            let mut witness_by_arrow: BTreeMap<String, Vec<ArrowWitness>> = BTreeMap::new();
            for witness in all_witnesses {
                witness_by_arrow
                    .entry(witness.arrow_id.clone())
                    .or_default()
                    .push(witness);
            }
            let mut session_days: BTreeSet<String> = BTreeSet::new();
            let mut out = Vec::new();
            for arrow in retained {
                let direction = if arrow.source_id == node.id {
                    "out"
                } else if arrow.target_id == node.id {
                    "in"
                } else {
                    "witness"
                };
                let witnesses = witness_by_arrow.remove(&arrow.id).unwrap_or_default();
                session_days.extend(witnesses.iter().map(|w| w.session_day.clone()));
                out.push(SubgraphArrow {
                    arrow,
                    direction: direction.to_owned(),
                    witnesses,
                });
            }
            let mut region_ids: BTreeSet<String> = BTreeSet::new();
            region_ids.insert(node.id.clone());
            region_ids.extend(out.iter().map(|sa| sa.arrow.id.clone()));
            let subconscious_inbox =
                super::memome::surface_region_inbox_in_conn(conn, &region_ids, 8)?;
            Ok(Some(NodeSubgraph {
                node,
                arrows: out,
                session_days: session_days.into_iter().collect(),
                subconscious_inbox,
            }))
        })
    }
}

/// Greatest fixed-point visible Arrow closure over `visible_node_ids`.
pub(crate) fn visible_arrow_ids_set(
    arrows: &[(String, String, String)],
    visible_node_ids: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut candidates: BTreeMap<String, (String, String)> = arrows
        .iter()
        .map(|(id, source, target)| (id.clone(), (source.clone(), target.clone())))
        .collect();
    loop {
        let ids: BTreeSet<String> = candidates.keys().cloned().collect();
        let before = candidates.len();
        candidates.retain(|id, (source, target)| {
            id != source
                && id != target
                && (visible_node_ids.contains(source) || ids.contains(source))
                && (visible_node_ids.contains(target) || ids.contains(target))
        });
        if candidates.len() == before {
            break;
        }
    }
    candidates.into_keys().collect()
}

fn empty_walk(
    as_of: i64,
    min_score: f64,
    dropped_seeds: usize,
    lens: TopologyLens,
) -> WalkArrowsResult {
    WalkArrowsResult {
        nodes: Vec::new(),
        arrows: Vec::new(),
        witnesses: Vec::new(),
        abstained: true,
        as_of,
        min_score,
        dropped_seeds,
        iterations: 0,
        delta: 0.0,
        lens: lens.as_str().to_owned(),
        unbacked_claims: Vec::new(),
        subconscious_inbox: Vec::new(),
    }
}

fn adjacency_from_compact_arrows(
    arrows: &[&CompactArrowMeta],
) -> BTreeMap<String, Vec<(String, String)>> {
    let mut adjacency: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for arrow in arrows {
        adjacency
            .entry(arrow.source_id.clone())
            .or_default()
            .push((arrow.target_id.clone(), arrow.id.clone()));
        adjacency
            .entry(arrow.target_id.clone())
            .or_default()
            .push((arrow.source_id.clone(), arrow.id.clone()));
    }
    for neighbours in adjacency.values_mut() {
        neighbours.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        neighbours.dedup();
    }
    adjacency
}

type PathEntry = (Vec<String>, Vec<String>);

fn shortest_paths(
    seeds: &[String],
    adjacency: &BTreeMap<String, Vec<(String, String)>>,
) -> BTreeMap<String, PathEntry> {
    let mut queue = VecDeque::new();
    let mut paths: BTreeMap<String, PathEntry> = BTreeMap::new();
    for seed in seeds {
        paths
            .entry(seed.clone())
            .or_insert_with(|| (vec![seed.clone()], Vec::new()));
        queue.push_back(seed.clone());
    }
    while let Some(node) = queue.pop_front() {
        let current = paths.get(&node).cloned().unwrap_or_default();
        if let Some(neighbours) = adjacency.get(&node) {
            for (next, arrow_id) in neighbours {
                if paths.contains_key(next) {
                    continue;
                }
                let mut node_ids = current.0.clone();
                node_ids.push(next.clone());
                let mut arrow_ids = current.1.clone();
                arrow_ids.push(arrow_id.clone());
                paths.insert(next.clone(), (node_ids, arrow_ids));
                queue.push_back(next.clone());
            }
        }
    }
    paths
}

fn load_witnesses_indexed(
    conn: &Connection,
    arrow_ids: &BTreeSet<String>,
) -> Result<Vec<ArrowWitness>, StoreError> {
    if arrow_ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = (1..=arrow_ids.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT w.content_node_id, w.arrow_id, w.survived, w.session_day, w.created_at \
         FROM arrow_witnesses w \
         JOIN nodes n ON n.id = w.content_node_id \
         {READABLE_JOIN} \
         WHERE w.arrow_id IN ({placeholders}) \
           AND {READABLE_PREDICATE} \
         ORDER BY w.arrow_id, w.content_node_id"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(arrow_ids.iter()), |row| {
        Ok(ArrowWitness {
            content_node_id: row.get(0)?,
            arrow_id: row.get(1)?,
            survived: row.get::<_, i64>(2)? != 0,
            session_day: row.get(3)?,
            created_at: row.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}
