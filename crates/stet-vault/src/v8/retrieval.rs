//! Field retrieval over the v8/v8.1 graph: three-way RRF entry, homogeneous vector indexing,
//! read-only WAL `ReaderPool` execution, epoch-cached `TopologySnapshot`, stance-aware PPR with
//! topological lenses (`default` | `spar` | `crossover` | `lineage`), and local subgraphs.
//!
//! Read queries execute on `Vault::read_only` (`ReaderPool` on file-backed WAL vaults) with zero
//! writer-queue blocking and zero lazy index writes. Candidate scoring lives in pure `crate::field`.
//! Every read applies the recursive effective visibility gate, the prune admission rule, `as_of`
//! validity, the macro/semantic retrieval floor (`DEFAULT_RETRIEVAL_KINDS`), and the explicit
//! abstention floor.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::field::ppr::{ppr_with_stance_borrowed, EdgeStance, PprOptions, SignedPprEdgeRef};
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
/// `off_the_record`, truthy `shredded`, and human/self-pruned `causal.replies_to` tombstones.
pub(crate) const READABLE_PREDICATE: &str = "\
     ev.effective_visibility <> 'vault_only' \
     AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
     AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
     AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0 \
     AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0 \
     AND NOT EXISTS ( \
       SELECT 1 FROM arrows prune_a \
       WHERE prune_a.source_id = n.id AND prune_a.role = 'causal' \
         AND prune_a.type = 'replies_to' AND prune_a.status = 'pruned' \
         AND (prune_a.author_pubkey = n.author_pubkey \
              OR prune_a.author_pubkey IN (SELECT pubkey FROM actors WHERE author_role = 'human')) \
     )";

/// Scoped SQLite `EXISTS (...)` predicate matching an active (`valid_until IS NULL`) `canon`
/// `preference.prefers` / `preference.rejects` / `associative.stet:refines` arrow targeting node
/// alias `n` that is human-authored OR human-attested (`attest_arrow(Canon)`) and sourced from a
/// currently readable human `TurnUser`.
pub(crate) const ACTIVE_HUMAN_PREFERENCE_TARGET_EXISTS: &str = "\
     EXISTS ( \
       SELECT 1 FROM arrows pa \
       JOIN actors act ON act.pubkey = pa.author_pubkey \
       WHERE pa.target_id = n.id \
         AND ( \
           (pa.role = 'preference' AND pa.type IN ('prefers', 'rejects')) \
           OR (pa.role = 'associative' AND pa.type = 'stet:refines') \
         ) \
         AND pa.status = 'canon' \
         AND pa.valid_until IS NULL \
         AND ( \
           act.author_role = 'human' \
           OR EXISTS ( \
             SELECT 1 FROM attestations att \
             JOIN actors att_act ON att_act.pubkey = att.author_pubkey \
             WHERE att.target_id = pa.id \
               AND att.standing = 'canon' \
               AND att_act.author_role = 'human' \
               AND att.valid_until IS NULL \
           ) \
         ) \
         AND EXISTS ( \
           SELECT 1 FROM nodes src \
           JOIN node_effective_visibility sev ON sev.node_id = src.id \
           WHERE src.id = pa.source_id \
             AND src.kind = 'turn_user' \
             AND src.author_role = 'human' \
             AND sev.effective_visibility <> 'vault_only' \
             AND COALESCE(json_extract(src.meta_json, '$.ui_state'), '') <> 'pruned' \
             AND COALESCE(json_extract(src.local_meta_json, '$.ui_state'), '') <> 'pruned' \
             AND COALESCE(json_extract(src.local_meta_json, '$.off_the_record'), 0) = 0 \
             AND COALESCE(json_extract(src.local_meta_json, '$.shredded'), 0) = 0 \
             AND NOT EXISTS ( \
               SELECT 1 FROM arrows prune_a \
               WHERE prune_a.source_id = src.id \
                 AND prune_a.role = 'causal' \
                 AND prune_a.type = 'replies_to' \
                 AND prune_a.status = 'pruned' \
                 AND ( \
                   prune_a.author_pubkey = src.author_pubkey \
                   OR prune_a.author_pubkey IN ( \
                     SELECT pubkey FROM actors WHERE author_role = 'human' \
                   ) \
                 ) \
             ) \
         ) \
     )";

/// Scoped SQLite predicate excluding quarantined `context_only` `TurnAssistant` nodes (alias `n`)
/// on current-state paths unless targeted by an active human-authored or human-attested `canon`
/// `preference.prefers` / `preference.rejects` / `associative.stet:refines` arrow from a
/// currently readable human `TurnUser`.
pub(crate) const NOT_QUARANTINED_CONTEXT_ASSISTANT_PREDICATE: &str = "\
     NOT ( \
       n.kind = 'turn_assistant' \
       AND COALESCE(json_type(n.local_meta_json, '$.context_only'), '') IN ('true', 'integer') \
       AND COALESCE(json_extract(n.local_meta_json, '$.context_only'), 0) = 1 \
       AND NOT EXISTS ( \
         SELECT 1 FROM arrows pa \
         JOIN actors act ON act.pubkey = pa.author_pubkey \
         WHERE pa.target_id = n.id \
           AND ( \
             (pa.role = 'preference' AND pa.type IN ('prefers', 'rejects')) \
             OR (pa.role = 'associative' AND pa.type = 'stet:refines') \
           ) \
           AND pa.status = 'canon' \
           AND pa.valid_until IS NULL \
           AND ( \
             act.author_role = 'human' \
             OR EXISTS ( \
               SELECT 1 FROM attestations att \
               JOIN actors att_act ON att_act.pubkey = att.author_pubkey \
               WHERE att.target_id = pa.id \
                 AND att.standing = 'canon' \
                 AND att_act.author_role = 'human' \
                 AND att.valid_until IS NULL \
             ) \
           ) \
           AND EXISTS ( \
             SELECT 1 FROM nodes src \
             JOIN node_effective_visibility sev ON sev.node_id = src.id \
             WHERE src.id = pa.source_id \
               AND src.kind = 'turn_user' \
               AND src.author_role = 'human' \
               AND sev.effective_visibility <> 'vault_only' \
               AND COALESCE(json_extract(src.meta_json, '$.ui_state'), '') <> 'pruned' \
               AND COALESCE(json_extract(src.local_meta_json, '$.ui_state'), '') <> 'pruned' \
               AND COALESCE(json_extract(src.local_meta_json, '$.off_the_record'), 0) = 0 \
               AND COALESCE(json_extract(src.local_meta_json, '$.shredded'), 0) = 0 \
               AND NOT EXISTS ( \
                 SELECT 1 FROM arrows prune_a \
                 WHERE prune_a.source_id = src.id \
                   AND prune_a.role = 'causal' \
                   AND prune_a.type = 'replies_to' \
                   AND prune_a.status = 'pruned' \
                   AND ( \
                     prune_a.author_pubkey = src.author_pubkey \
                     OR prune_a.author_pubkey IN ( \
                       SELECT pubkey FROM actors WHERE author_role = 'human' \
                     ) \
                   ) \
               ) \
           ) \
       ) \
     )";

/// Return `true` when `target_id` is currently targeted by an active (`valid_until IS NULL`)
/// human-authored or human-attested `canon` `preference.prefers` / `preference.rejects` /
/// `associative.stet:refines` arrow whose source is a currently readable human `TurnUser`.
pub(crate) fn has_active_human_preference_target_in_conn(
    conn: &Connection,
    target_id: &str,
) -> Result<bool, StoreError> {
    let has_pref: i64 = conn.query_row(
        "SELECT EXISTS ( \
           SELECT 1 FROM arrows pa \
           JOIN actors act ON act.pubkey = pa.author_pubkey \
           WHERE pa.target_id = ?1 \
             AND ( \
               (pa.role = 'preference' AND pa.type IN ('prefers', 'rejects')) \
               OR (pa.role = 'associative' AND pa.type = 'stet:refines') \
             ) \
             AND pa.status = 'canon' \
             AND pa.valid_until IS NULL \
             AND ( \
               act.author_role = 'human' \
               OR EXISTS ( \
                 SELECT 1 FROM attestations att \
                 JOIN actors att_act ON att_act.pubkey = att.author_pubkey \
                 WHERE att.target_id = pa.id \
                   AND att.standing = 'canon' \
                   AND att_act.author_role = 'human' \
                   AND att.valid_until IS NULL \
               ) \
             ) \
             AND EXISTS ( \
               SELECT 1 FROM nodes src \
               JOIN node_effective_visibility sev ON sev.node_id = src.id \
               WHERE src.id = pa.source_id \
                 AND src.kind = 'turn_user' \
                 AND src.author_role = 'human' \
                 AND sev.effective_visibility <> 'vault_only' \
                 AND COALESCE(json_extract(src.meta_json, '$.ui_state'), '') <> 'pruned' \
                 AND COALESCE(json_extract(src.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                 AND COALESCE(json_extract(src.local_meta_json, '$.off_the_record'), 0) = 0 \
                 AND COALESCE(json_extract(src.local_meta_json, '$.shredded'), 0) = 0 \
                 AND NOT EXISTS ( \
                   SELECT 1 FROM arrows prune_a \
                   WHERE prune_a.source_id = src.id \
                     AND prune_a.role = 'causal' \
                     AND prune_a.type = 'replies_to' \
                     AND prune_a.status = 'pruned' \
                     AND ( \
                       prune_a.author_pubkey = src.author_pubkey \
                       OR prune_a.author_pubkey IN ( \
                         SELECT pubkey FROM actors WHERE author_role = 'human' \
                       ) \
                     ) \
                 ) \
             ) \
         )",
        params![target_id],
        |r| r.get(0),
    )?;
    Ok(has_pref != 0)
}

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

/// Allowed `provenance_role` filter values for `search_field` and `query_timeline`.
pub const VALID_PROVENANCE_ROLES: &[&str] = &[
    "human",
    "bot",
    "unverified",
    "human_accepted_ai",
    "external",
    "proxy_sim",
];

/// Maximum character count of `content` in compact search, timeline, and session projections.
pub const COMPACT_CONTENT_MAX_CHARS: usize = 800;

/// Window (ms) around `until`/`now` within which an identical `turn_user` prompt is skipped
/// as a self-echo in `query_timeline`.
const SELF_ECHO_WINDOW_MS: u64 = 15_000;

/// Window (ms) within which identical normalized turns in the same session are treated as
/// hook-vs-backfill duplicates rather than distinct repeated operational prompts (`"go"`, etc.).
pub(crate) const SESSION_TURN_DEDUP_WINDOW_MS: u64 = 120_000;

/// Result ordering mode for extended `search_field` queries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchSort {
    #[default]
    Relevance,
    Chronological,
    Newest,
}

/// Extended input to `search_field` supporting temporal/session/provenance filters,
/// sorting, deduplication, and compact projection without breaking existing
/// [`SearchFieldRequest`] struct literals.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchFieldExtendedRequest {
    /// Full-text query; non-blank, at most 4096 characters.
    pub query: String,
    /// Optional kind filter (defaults to [`DEFAULT_RETRIEVAL_KINDS`] when `None`).
    #[serde(default)]
    pub kinds: Option<Vec<NodeKind>>,
    /// Inclusive lower temporal bound (`created_at >= since`). Must be `<= as_of` if both set.
    #[serde(default)]
    pub since: Option<i64>,
    /// Point-in-time upper bound (`created_at <= as_of`).
    #[serde(default)]
    pub as_of: Option<i64>,
    /// Filter hits whose `meta_json.session_id` or `meta_json.dsh.session_id` equals this value.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Optional session ID to exclude from results.
    #[serde(default)]
    pub exclude_session_id: Option<String>,
    /// Filter hits by resolved provenance role (`human`, `bot`, `unverified`,
    /// `human_accepted_ai`, `external`, `proxy_sim`).
    #[serde(default)]
    pub provenance_role: Option<String>,
    /// Ordering mode (`relevance` default, `chronological`, or `newest`).
    #[serde(default)]
    pub sort: Option<SearchSort>,
    /// Deduplicate identical `(session_id, normalized_content)` hits, keeping highest score.
    #[serde(default)]
    pub dedup: Option<bool>,
    /// Project results into compact items omitting signatures and raw metadata JSON.
    #[serde(default)]
    pub compact: Option<bool>,
    /// Include quarantined `context_only` `TurnAssistant` dialogue replies alongside default kinds
    /// (default `false`; also enabled automatically whenever `kinds` explicitly includes `turn_assistant`).
    #[serde(default)]
    pub include_assistant_context: Option<bool>,
    /// Minimum normalized fused score, inclusive. Default 0.20.
    #[serde(default)]
    pub min_score: Option<f64>,
    /// Maximum returned hits, 1..=100. Default 10.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Precomputed query vector (host-only; never accepted by MCP).
    #[serde(default, skip_serializing)]
    pub query_embedding: Option<Vec<f32>>,
}

/// Compact search result item omitting signatures and raw metadata bloat (`compact: true`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompactSearchHit {
    pub id: String,
    pub kind: NodeKind,
    pub created_at: i64,
    pub date_iso: String,
    pub author_role: AuthorRole,
    pub provenance_role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub score: f64,
    pub confidence: f64,
    pub routes: Vec<SearchRouteRank>,
    pub content_truncated: bool,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_stance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stance_peer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tentative_stance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tentative_stance_peer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tentative_stance_confidence: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tentative_stance_rationale: Option<String>,
}

impl CompactSearchHit {
    pub fn from_hit(hit: SearchHit) -> Self {
        let meta = serde_json::from_str::<Value>(&hit.node.meta_json).ok();
        let local_meta = serde_json::from_str::<Value>(&hit.node.local_meta_json).ok();
        let provenance_role =
            resolve_node_provenance_role(hit.node.author_role, meta.as_ref(), local_meta.as_ref());
        let model = super::posture::extract_node_model(&hit.node);
        let host = extract_node_host(meta.as_ref());
        let session_id = extract_node_session_id(meta.as_ref());
        let turn_index = extract_node_turn_index(meta.as_ref(), local_meta.as_ref());
        let date_iso = super::routing::format_epoch_ms_iso_date(hit.node.created_at);
        let (content, content_truncated) =
            truncate_compact_content(&hit.node.content, COMPACT_CONTENT_MAX_CHARS);
        Self {
            id: hit.node.id,
            kind: hit.node.kind,
            created_at: hit.node.created_at,
            date_iso,
            author_role: hit.node.author_role,
            provenance_role,
            model,
            host,
            session_id,
            turn_index,
            parent_id: hit.node.parent_id,
            score: hit.score,
            confidence: hit.confidence,
            routes: hit.routes,
            content_truncated,
            content,
            human_stance: None,
            stance_peer_id: None,
            tentative_stance: None,
            tentative_stance_peer_id: None,
            tentative_stance_confidence: None,
            tentative_stance_rationale: None,
        }
    }
}

/// Compact projection of [`SearchFieldResult`] returned when `compact: true`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompactSearchFieldResult {
    pub items: Vec<CompactSearchHit>,
    pub abstained: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    pub as_of: i64,
    pub min_score: f64,
    pub limit: usize,
    pub candidate_count: usize,
    pub terms: usize,
    pub compact: bool,
}

impl CompactSearchFieldResult {
    pub fn from_result(result: SearchFieldResult, since: Option<i64>) -> Self {
        Self {
            items: result
                .items
                .into_iter()
                .map(CompactSearchHit::from_hit)
                .collect(),
            abstained: result.abstained,
            since,
            as_of: result.as_of,
            min_score: result.min_score,
            limit: result.limit,
            candidate_count: result.candidate_count,
            terms: result.terms,
            compact: true,
        }
    }
}

/// Input to `query_timeline` (chronological arc retrieval + adjacent session neighbor expansion).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineQueryRequest {
    /// Full-text/semantic query; non-blank, at most 4096 characters.
    pub query: String,
    /// Inclusive lower temporal bound (`created_at >= since`).
    #[serde(default)]
    pub since: Option<i64>,
    /// Inclusive upper temporal bound (`created_at <= until`). Defaults to `now_ms()`.
    #[serde(default)]
    pub until: Option<i64>,
    /// Optional kind filter (defaults to [`DEFAULT_RETRIEVAL_KINDS`] when `None`).
    #[serde(default)]
    pub kinds: Option<Vec<NodeKind>>,
    /// Optional provenance role filter (`human`, `bot`, `unverified`, `human_accepted_ai`,
    /// `external`, `proxy_sim`).
    #[serde(default)]
    pub provenance_role: Option<String>,
    /// Optional session ID to exclude from results (e.g., the active calling session).
    #[serde(default)]
    pub exclude_session_id: Option<String>,
    /// Adjacent readable `TurnUser` neighbors (`±N`) to expand from each matched session (0..=3, default 1).
    #[serde(default)]
    pub expand_session_neighbors: Option<usize>,
    /// Deduplicate identical `(session_id, normalized_content)` entries (default true).
    #[serde(default)]
    pub dedup: Option<bool>,
    /// Minimum normalized fused score, inclusive (default 0.05).
    #[serde(default)]
    pub min_score: Option<f64>,
    /// Maximum primary matched hits before neighbor expansion (1..=50, default 25).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// One compact chronological record in [`TimelineQueryResult`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimelineItem {
    pub id: String,
    pub created_at: i64,
    pub date_iso: String,
    pub kind: NodeKind,
    pub author_role: AuthorRole,
    pub provenance_role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_index: Option<i64>,
    pub score: f64,
    pub is_neighbor: bool,
    pub content_truncated: bool,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_stance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stance_peer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tentative_stance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tentative_stance_peer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tentative_stance_confidence: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tentative_stance_rationale: Option<String>,
}

impl TimelineItem {
    fn from_node(node: Node, score: f64, is_neighbor: bool) -> Self {
        let meta = serde_json::from_str::<Value>(&node.meta_json).ok();
        let local_meta = serde_json::from_str::<Value>(&node.local_meta_json).ok();
        let provenance_role =
            resolve_node_provenance_role(node.author_role, meta.as_ref(), local_meta.as_ref());
        let model = super::posture::extract_node_model(&node);
        let host = extract_node_host(meta.as_ref());
        let session_id = extract_node_session_id(meta.as_ref());
        let turn_index = extract_node_turn_index(meta.as_ref(), local_meta.as_ref());
        let date_iso = super::routing::format_epoch_ms_iso_date(node.created_at);
        let (content, content_truncated) =
            truncate_compact_content(&node.content, COMPACT_CONTENT_MAX_CHARS);
        Self {
            id: node.id,
            created_at: node.created_at,
            date_iso,
            kind: node.kind,
            author_role: node.author_role,
            provenance_role,
            model,
            host,
            session_id,
            turn_index,
            score,
            is_neighbor,
            content_truncated,
            content,
            human_stance: None,
            stance_peer_id: None,
            tentative_stance: None,
            tentative_stance_peer_id: None,
            tentative_stance_confidence: None,
            tentative_stance_rationale: None,
        }
    }
}

/// Result of `query_timeline`, sorted chronologically (`created_at ASC, id ASC`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimelineQueryResult {
    pub query: String,
    pub items: Vec<TimelineItem>,
    pub abstained: bool,
    pub primary_count: usize,
    pub neighbor_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    pub until: i64,
    pub min_score: f64,
    pub limit: usize,
    pub expand_session_neighbors: usize,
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
    pub has_context_only_flag: bool,
    pub project_slug: Option<String>,
    pub is_project_note: bool,
    pub thought_field_visible: bool,
}

impl CompactNodeMeta {
    #[inline]
    pub(crate) fn matches_slice(
        &self,
        scope: &super::project::SliceScope,
        include_human_prompts: bool,
    ) -> bool {
        match scope {
            super::project::SliceScope::Solo => !self.is_project_note || self.thought_field_visible,
            super::project::SliceScope::All => true,
            super::project::SliceScope::Project(slug) => {
                if self.is_project_note
                    || (include_human_prompts
                        && self.kind == NodeKind::TurnUser
                        && self.author_role == AuthorRole::Human)
                {
                    self.project_slug.as_deref() == Some(slug.as_str())
                } else {
                    false
                }
            }
        }
    }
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
    pub has_context_only: bool,
    pub has_hidden_project_nodes: bool,
    pub human_pref_assistant_windows: HashMap<String, Vec<(i64, Option<i64>, String)>>,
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

        let human_pref_assistant_windows: HashMap<String, Vec<(i64, Option<i64>, String)>> = {
            let mut stmt = conn.prepare(
                "SELECT pa.target_id, pa.source_id, pa.valid_from, pa.created_at, pa.valid_until, \
                        NULL AS att_created_at, NULL AS att_valid_until \
                 FROM arrows pa \
                 JOIN actors act ON act.pubkey = pa.author_pubkey \
                 JOIN nodes n ON n.id = pa.target_id \
                 WHERE n.kind = 'turn_assistant' \
                   AND ( \
                     (pa.role = 'preference' AND pa.type IN ('prefers', 'rejects')) \
                     OR (pa.role = 'associative' AND pa.type = 'stet:refines') \
                   ) \
                   AND pa.status = 'canon' \
                   AND act.author_role = 'human' \
                 UNION ALL \
                 SELECT pa.target_id, pa.source_id, pa.valid_from, pa.created_at, pa.valid_until, \
                        att.created_at AS att_created_at, att.valid_until AS att_valid_until \
                 FROM arrows pa \
                 JOIN actors act ON act.pubkey = pa.author_pubkey \
                 JOIN nodes n ON n.id = pa.target_id \
                 JOIN attestations att ON att.target_id = pa.id AND att.standing = 'canon' \
                 JOIN actors att_act ON att_act.pubkey = att.author_pubkey \
                 WHERE n.kind = 'turn_assistant' \
                   AND ( \
                     (pa.role = 'preference' AND pa.type IN ('prefers', 'rejects')) \
                     OR (pa.role = 'associative' AND pa.type = 'stet:refines') \
                   ) \
                   AND pa.status = 'canon' \
                   AND act.author_role <> 'human' \
                   AND att_act.author_role = 'human'",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                ))
            })?;
            let mut windows: HashMap<String, Vec<(i64, Option<i64>, String)>> = HashMap::new();
            for row in rows {
                let (
                    target_id,
                    source_id,
                    valid_from,
                    created_at,
                    valid_until,
                    att_created_at,
                    att_valid_until,
                ) = row?;
                let effective_from = match att_created_at {
                    Some(ac) => valid_from.max(created_at).max(ac),
                    None => valid_from.max(created_at),
                };
                let effective_until = match (valid_until, att_valid_until) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                if effective_until.is_some_and(|u| u <= effective_from) {
                    continue;
                }
                windows.entry(target_id).or_default().push((
                    effective_from,
                    effective_until,
                    source_id,
                ));
            }
            windows
        };

        let project_node_map: HashMap<String, (String, bool)> =
            if super::project::project_tables_exist(conn)? {
                let mut pstmt = conn.prepare(
                    "SELECT node_id, project_slug, thought_field_visible FROM v8_project_nodes",
                )?;
                let prows = pstmt.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)? != 0,
                    ))
                })?;
                let mut map = HashMap::new();
                for row in prows {
                    let (nid, slug, tfv) = row?;
                    map.insert(nid, (slug, tfv));
                }
                map
            } else {
                HashMap::new()
            };

        let mut nodes = Vec::new();
        let mut node_index = BTreeMap::new();
        let mut has_context_only = false;
        let mut has_hidden_project_nodes = false;
        {
            let mut stmt = conn.prepare(
                "SELECT n.id, n.kind, n.author_role, n.parent_id, n.created_at, \
                        ev.effective_visibility, \
                        COALESCE(json_extract(n.meta_json, '$.ui_state'), ''), \
                        COALESCE(json_extract(n.local_meta_json, '$.ui_state'), ''), \
                        COALESCE(json_extract(n.meta_json, '$.snapshot_role'), ''), \
                        (COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) <> 0 \
                         OR COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) <> 0), \
                        (COALESCE(json_extract(n.meta_json, '$.crawler_finding'), 0) <> 0), \
                        CASE WHEN n.kind = 'turn_assistant' THEN n.local_meta_json ELSE '' END, \
                        COALESCE(json_extract(n.local_meta_json, '$.project'), '') \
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
                let asst_local_meta: String = row.get(11)?;
                let local_project_raw: String = row.get(12)?;
                let has_context_only_flag = kind == NodeKind::TurnAssistant
                    && super::credo_prompts::is_context_only_local_meta(&asst_local_meta);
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
                    has_context_only_flag,
                    local_project_raw,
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
                    has_context_only_flag,
                    local_project_raw,
                ) = row?;
                let readable = eff_vis != "vault_only"
                    && meta_ui != "pruned"
                    && local_ui != "pruned"
                    && !is_otr
                    && !pruned_reply_sources.contains(&id);
                let is_l2_burst = kind == NodeKind::Snapshot && snap_role == "l2_burst";
                has_context_only |= kind == NodeKind::TurnAssistant && has_context_only_flag;
                let (project_slug, is_project_note, thought_field_visible) =
                    if let Some((slug, tfv)) = project_node_map.get(&id) {
                        if !*tfv {
                            has_hidden_project_nodes = true;
                        }
                        (Some(slug.clone()), true, *tfv)
                    } else {
                        let tagged = local_project_raw.trim().to_ascii_lowercase();
                        (
                            if tagged.is_empty() {
                                None
                            } else {
                                Some(tagged)
                            },
                            false,
                            true,
                        )
                    };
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
                    has_context_only_flag,
                    project_slug,
                    is_project_note,
                    thought_field_visible,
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
            has_context_only,
            has_hidden_project_nodes,
            human_pref_assistant_windows,
        })
    }

    #[inline]
    pub(crate) fn is_context_only_at(&self, meta: &CompactNodeMeta, as_of: i64) -> bool {
        meta.has_context_only_flag
            && !self
                .human_pref_assistant_windows
                .get(&meta.id)
                .is_some_and(|wins| {
                    wins.iter().any(|(vf, vu, src_id)| {
                        *vf <= as_of
                            && vu.is_none_or(|u| u > as_of)
                            && self.readable_node_at(src_id, as_of).is_some_and(|sm| {
                                sm.kind == NodeKind::TurnUser && sm.author_role == AuthorRole::Human
                            })
                    })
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

/// Standard English stopwords stripped from FTS5 query terms unless every query token is a
/// stopword (in which case raw tokens are preserved so stopword-only queries stay searchable).
const QUERY_STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "been", "being", "by", "can", "could", "did", "do",
    "does", "for", "from", "had", "has", "have", "how", "in", "into", "is", "it", "its", "may",
    "might", "more", "most", "must", "no", "not", "of", "on", "or", "our", "out", "over", "shall",
    "should", "so", "some", "such", "than", "that", "the", "their", "them", "then", "there",
    "these", "they", "this", "those", "through", "to", "too", "under", "up", "very", "was", "we",
    "were", "what", "when", "where", "which", "while", "who", "why", "will", "with", "would",
    "your",
];

fn query_terms(query: &str) -> Vec<String> {
    let mut raw_terms = Vec::new();
    let mut filtered = Vec::new();
    let mut current = String::new();
    let mut push_term = |term: String| -> bool {
        if raw_terms.len() < 32 && !raw_terms.contains(&term) {
            raw_terms.push(term.clone());
        }
        if filtered.len() < 32
            && !QUERY_STOPWORDS.contains(&term.as_str())
            && !filtered.contains(&term)
        {
            filtered.push(term);
        }
        filtered.len() == 32
    };
    for ch in query.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() || ch == '_' {
            current.push(ch);
        } else if !current.is_empty() && push_term(std::mem::take(&mut current)) {
            break;
        }
    }
    if !current.is_empty() {
        let _ = push_term(current);
    }
    if filtered.is_empty() {
        raw_terms
    } else {
        filtered
    }
}

/// Guard for secondary `TurnAssistant` promotion in `query_timeline_in_slice` when primary hits
/// are already present: prevents single-word BM25 OR-fallback matches from a separate sub-query
/// (whose single-route score normalizes high) from outranking human turns or bypassing
/// dialogue-context neighbor expansion.
fn secondary_assistant_hit_clears_specificity(hit: &SearchHit, q_terms: &[String]) -> bool {
    if hit
        .routes
        .iter()
        .any(|r| r.route == "vector" && r.similarity >= 0.45)
    {
        return true;
    }
    if q_terms.len() <= 1 {
        return true;
    }
    let content_lower = hit.node.content.to_lowercase();
    let matched = q_terms
        .iter()
        .filter(|term| {
            let t = term.as_str();
            if content_lower.contains(t) {
                return true;
            }
            let char_len = t.chars().count();
            if char_len >= 5 {
                let trim_n = if t.ends_with("ing") && char_len >= 6 {
                    3
                } else if (t.ends_with("ed") || t.ends_with("es") || t.ends_with("er"))
                    && char_len >= 5
                {
                    2
                } else if t.ends_with('s') || t.ends_with('d') || t.ends_with('e') {
                    1
                } else {
                    0
                };
                if trim_n > 0 {
                    let stem: String = t.chars().take(char_len - trim_n).collect();
                    if stem.chars().count() >= 4 && content_lower.contains(&stem) {
                        return true;
                    }
                }
            }
            false
        })
        .count();
    let required = (q_terms.len().min(6)).div_ceil(2).max(2);
    matched >= required
}

fn fts_safe_term(term: &str) -> String {
    term.chars()
        .filter(|ch| ch.is_alphanumeric() || *ch == '_')
        .collect()
}

fn fts_expression(terms: &[String]) -> Option<String> {
    if terms.is_empty() {
        return None;
    }
    let quoted: Vec<String> = terms
        .iter()
        .map(String::as_str)
        .map(fts_safe_term)
        .filter(|safe| !safe.is_empty())
        .map(|safe| format!("\"{safe}\""))
        .collect();
    if quoted.is_empty() {
        None
    } else {
        Some(quoted.join(" OR "))
    }
}

fn bm25_similarity(bm25: f64) -> f64 {
    if !bm25.is_finite() {
        return 0.0;
    }
    // SQLite FTS5 `bm25()` is smaller (more negative) for stronger hits, but on tiny corpora
    // (`df >= N/2`) Robertson-Sparck Jones IDF can go >= 0. Map `bm25 >= 0` smoothly into
    // `(0, 0.5]` and `bm25 < 0` via a non-saturating hyperbolic curve into `(0.5, 1.0)` so strong
    // multi-term and rare-anchor hits retain genuine dynamic range alongside neural cosine scores.
    if bm25 >= 0.0 {
        (0.5 / (1.0 + bm25 * 0.25)).clamp(1e-9, 1.0)
    } else {
        let mag = -bm25;
        (0.5 + 0.5 * (mag / (mag + 12.0))).clamp(1e-9, 1.0)
    }
}

fn effective_search_kinds_slice(kinds: Option<&[NodeKind]>) -> BTreeSet<String> {
    match kinds {
        Some(values) => values.iter().map(|kind| kind.as_str().to_owned()).collect(),
        None => DEFAULT_RETRIEVAL_KINDS
            .iter()
            .map(|kind| kind.as_str().to_owned())
            .collect(),
    }
}

fn effective_search_kinds(kinds: &Option<Vec<NodeKind>>) -> BTreeSet<String> {
    effective_search_kinds_slice(kinds.as_deref())
}

pub(crate) use super::util::extract_node_session_id;

fn extract_normalized_turn_modality(meta: Option<&Value>) -> String {
    meta.and_then(|v| v.get("modality"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "text".to_owned())
}

pub(crate) fn extract_node_host(meta: Option<&Value>) -> Option<String> {
    let obj = meta?;
    if let Some(host) = obj
        .get("host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(host.to_owned());
    }
    if obj.get("dsh").is_some_and(Value::is_object) {
        return Some("dsh".to_owned());
    }
    None
}

pub(crate) fn extract_node_turn_index(
    meta: Option<&Value>,
    local_meta: Option<&Value>,
) -> Option<i64> {
    let meta_ti = meta.and_then(|obj| {
        obj.get("turn_index")
            .and_then(Value::as_i64)
            .or_else(|| {
                obj.get("dsh")
                    .and_then(|d| d.get("turn"))
                    .and_then(Value::as_i64)
            })
            .or_else(|| obj.get("turn").and_then(Value::as_i64))
    });
    let resolved_ti =
        local_meta.and_then(|obj| obj.get("resolved_turn_index").and_then(Value::as_i64));
    if let Some(v) = meta_ti.filter(|&v| v > 0) {
        Some(v)
    } else if let Some(r) = resolved_ti.filter(|&r| r > 0) {
        Some(r)
    } else {
        meta_ti.or(resolved_ti)
    }
}

/// True when `candidate` carries a resolved positive `turn_index` (`> 0`) while `existing` does
/// not (`None` or `<= 0`), used as a tie-breaker when merging hook-vs-backfill duplicates inside
/// [`SESSION_TURN_DEDUP_WINDOW_MS`].
pub(crate) fn node_has_richer_turn_index(candidate: &Node, existing: &Node) -> bool {
    let turn_index = |n: &Node| -> Option<i64> {
        let meta = serde_json::from_str::<Value>(&n.meta_json).ok();
        let local_meta = serde_json::from_str::<Value>(&n.local_meta_json).ok();
        extract_node_turn_index(meta.as_ref(), local_meta.as_ref())
    };
    turn_index(candidate).is_some_and(|v| v > 0) && turn_index(existing).is_none_or(|v| v <= 0)
}

pub(crate) fn resolve_node_provenance_role(
    author_role: AuthorRole,
    meta: Option<&Value>,
    local_meta: Option<&Value>,
) -> String {
    let extract = |val: Option<&Value>| -> Option<String> {
        val.and_then(|v| v.get("provenance_role"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
    };
    extract(meta)
        .or_else(|| extract(local_meta))
        .unwrap_or_else(|| author_role.as_str().to_owned())
}

pub(crate) fn normalize_dedup_content(content: &str) -> String {
    content
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub(crate) fn truncate_compact_content(content: &str, max_chars: usize) -> (String, bool) {
    if content.chars().count() <= max_chars {
        (content.to_owned(), false)
    } else {
        (content.chars().take(max_chars).collect(), true)
    }
}

fn normalize_provenance_role_filter(raw: Option<&str>) -> Result<Option<String>, StoreError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let clean = raw.trim().to_ascii_lowercase();
    if VALID_PROVENANCE_ROLES.contains(&clean.as_str()) {
        Ok(Some(clean))
    } else {
        Err(StoreError::InvalidInput(format!(
            "unknown provenance_role `{raw}` (expected one of: {})",
            VALID_PROVENANCE_ROLES.join(", ")
        )))
    }
}

fn is_self_echo_parts(
    kind: NodeKind,
    norm_content: &str,
    created_at: i64,
    norm_query: &str,
    reference_ms: i64,
) -> bool {
    kind == NodeKind::TurnUser
        && !norm_query.is_empty()
        && reference_ms.abs_diff(created_at) <= SELF_ECHO_WINDOW_MS
        && norm_content == norm_query
}

fn is_self_echo(node: &Node, normalized_query_lower: &str, reference_ms: i64) -> bool {
    let norm_query = normalize_dedup_content(normalized_query_lower);
    let norm_content = normalize_dedup_content(&node.content);
    is_self_echo_parts(
        node.kind,
        &norm_content,
        node.created_at,
        &norm_query,
        reference_ms,
    )
}

/// Lightweight deduplication metadata for one candidate node.
#[derive(Clone, Debug)]
pub(crate) struct DedupNodeInfo {
    pub id: String,
    pub kind: NodeKind,
    pub author_pubkey: String,
    pub session_id: String,
    pub created_at: i64,
    pub turn_index: Option<i64>,
    pub norm_content: String,
}

impl DedupNodeInfo {
    pub(crate) fn from_node(node: &Node) -> Self {
        let meta = serde_json::from_str::<Value>(&node.meta_json).ok();
        let local_meta = serde_json::from_str::<Value>(&node.local_meta_json).ok();
        Self {
            id: node.id.clone(),
            kind: node.kind,
            author_pubkey: node.author_pubkey.clone(),
            session_id: extract_node_session_id(meta.as_ref()).unwrap_or_default(),
            created_at: node.created_at,
            turn_index: extract_node_turn_index(meta.as_ref(), local_meta.as_ref()),
            norm_content: normalize_dedup_content(&node.content),
        }
    }

    pub(crate) fn has_positive_turn_index(&self) -> bool {
        self.turn_index.is_some_and(|v| v > 0)
    }
}

type TurnAnchorEntry = (String, i64);

/// Cross-session simultaneous-broadcast (`±120s`) and same-session / verbatim-block deduplicator.
///
/// - For `TurnUser` / `TurnAssistant`: collapses identical `(kind, session_id, normalized_content)`
///   within [`SESSION_TURN_DEDUP_WINDOW_MS`] (120s), preserving repeated operational turns
///   (`"go"`, `"continue"`) uttered `> 120s` apart.
/// - For `TurnUser`: ALSO collapses simultaneous cross-session broadcasts with identical
///   `(author_pubkey, normalized_content)` within [`SESSION_TURN_DEDUP_WINDOW_MS`] (120s), while
///   preserving identical prompts uttered `> 120s` apart across different sessions.
/// - For non-turn nodes (`Block`, `Span`, `TraceGloss`, `Meme`, `Motif`, etc.): collapses
///   identical `(kind, session_id, normalized_content)` across all timestamps (including empty
///   `session_id` for verbatim duplicate Markdown blocks).
type AsstTsEntry = (String, Option<i64>, String);

#[derive(Clone, Debug, Default)]
pub(crate) struct BroadcastDedupTracker {
    turn_by_session: BTreeMap<(&'static str, String, String), Vec<TurnAnchorEntry>>,
    turn_asst_by_ts: BTreeMap<(String, i64), Vec<AsstTsEntry>>,
    turn_user_by_author: BTreeMap<(String, String), Vec<TurnAnchorEntry>>,
    non_turn_by_scope: BTreeMap<(&'static str, String, String), String>,
}

fn assistant_prefixes_overlap(a: &str, b: &str) -> bool {
    let pa = a.trim_end_matches('…').trim_end();
    let pb = b.trim_end_matches('…').trim_end();
    if pa.is_empty() || pb.is_empty() {
        return false;
    }
    if pa == pb {
        return true;
    }
    if pa.starts_with(pb) || pb.starts_with(pa) {
        return pa.chars().count().min(pb.chars().count()) >= 32;
    }
    let mut ca = pa.chars();
    let mut cb = pb.chars();
    let mut common = 0usize;
    while let (Some(x), Some(y)) = (ca.next(), cb.next()) {
        if x != y {
            break;
        }
        common += 1;
        if common >= 64 {
            return true;
        }
    }
    false
}

impl BroadcastDedupTracker {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Return the canonical winner `node_id` if `info` duplicates an already-accepted entry.
    pub(crate) fn find_duplicate(&self, info: &DedupNodeInfo) -> Option<&str> {
        if info.norm_content.is_empty() {
            return None;
        }
        if matches!(info.kind, NodeKind::TurnUser | NodeKind::TurnAssistant) {
            let sess_key = (
                info.kind.as_str(),
                info.session_id.clone(),
                info.norm_content.clone(),
            );
            if let Some(entries) = self.turn_by_session.get(&sess_key) {
                if let Some((winner_id, _)) = entries
                    .iter()
                    .find(|(_, ts)| info.created_at.abs_diff(*ts) <= SESSION_TURN_DEDUP_WINDOW_MS)
                {
                    return Some(winner_id.as_str());
                }
            }
            if info.kind == NodeKind::TurnAssistant
                && !info.session_id.is_empty()
                && info.created_at > 0
            {
                if let Some(entries) = self
                    .turn_asst_by_ts
                    .get(&(info.session_id.clone(), info.created_at))
                {
                    if let Some((winner_id, _, _)) = entries.iter().find(|(_, ti, norm)| {
                        (info.turn_index.is_some() && *ti == info.turn_index)
                            || assistant_prefixes_overlap(norm, &info.norm_content)
                    }) {
                        return Some(winner_id.as_str());
                    }
                }
            }
            if info.kind == NodeKind::TurnUser {
                let author_key = (info.author_pubkey.clone(), info.norm_content.clone());
                if let Some(entries) = self.turn_user_by_author.get(&author_key) {
                    if let Some((winner_id, _)) = entries.iter().find(|(_, ts)| {
                        info.created_at.abs_diff(*ts) <= SESSION_TURN_DEDUP_WINDOW_MS
                    }) {
                        return Some(winner_id.as_str());
                    }
                }
            }
            None
        } else {
            let scope_key = (
                info.kind.as_str(),
                info.session_id.clone(),
                info.norm_content.clone(),
            );
            self.non_turn_by_scope.get(&scope_key).map(String::as_str)
        }
    }

    /// Check whether `info` duplicates a prior accepted entry; if not, record `info` as canonical
    /// winner and return `None`. If it is a duplicate, return `Some(winner_id)`.
    pub(crate) fn check_or_insert(&mut self, info: &DedupNodeInfo) -> Option<String> {
        if info.norm_content.is_empty() {
            return None;
        }
        if let Some(winner_id) = self.find_duplicate(info) {
            return Some(winner_id.to_owned());
        }
        if matches!(info.kind, NodeKind::TurnUser | NodeKind::TurnAssistant) {
            self.turn_by_session
                .entry((
                    info.kind.as_str(),
                    info.session_id.clone(),
                    info.norm_content.clone(),
                ))
                .or_default()
                .push((info.id.clone(), info.created_at));
            if info.kind == NodeKind::TurnAssistant
                && !info.session_id.is_empty()
                && info.created_at > 0
            {
                self.turn_asst_by_ts
                    .entry((info.session_id.clone(), info.created_at))
                    .or_default()
                    .push((info.id.clone(), info.turn_index, info.norm_content.clone()));
            }
            if info.kind == NodeKind::TurnUser {
                self.turn_user_by_author
                    .entry((info.author_pubkey.clone(), info.norm_content.clone()))
                    .or_default()
                    .push((info.id.clone(), info.created_at));
            }
        } else {
            self.non_turn_by_scope.insert(
                (
                    info.kind.as_str(),
                    info.session_id.clone(),
                    info.norm_content.clone(),
                ),
                info.id.clone(),
            );
        }
        None
    }

    /// Convenience wrapper over [`Self::check_or_insert`] for a hydrated [`Node`].
    pub(crate) fn check_or_insert_node(&mut self, node: &Node) -> Option<String> {
        let info = DedupNodeInfo::from_node(node);
        self.check_or_insert(&info)
    }

    /// Record `node` if unique and return `true`, or return `false` if it duplicates an earlier
    /// accepted entry.
    pub(crate) fn accept_node(&mut self, node: &Node) -> bool {
        self.check_or_insert_node(node).is_none()
    }
}

/// Maximum `NodeKind::Block` entries retained from any single root document in `query_timeline`
/// when `dedup == true`.
const TIMELINE_MAX_BLOCKS_PER_DOC: usize = 2;

fn timeline_block_doc_key(node: &Node) -> String {
    let meta = serde_json::from_str::<Value>(&node.meta_json).ok();
    if let Some(source_ref) = meta
        .as_ref()
        .and_then(|v| v.get("source_ref"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return source_ref.to_lowercase();
    }
    if let Some(pid) = node
        .parent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return pid.to_owned();
    }
    node.id.clone()
}

fn timeline_node_scope(node: &Node) -> String {
    let meta = serde_json::from_str::<Value>(&node.meta_json).ok();
    if let Some(sid) = extract_node_session_id(meta.as_ref()) {
        return format!("s:{}", sid.to_lowercase());
    }
    format!("d:{}", timeline_block_doc_key(node))
}

fn cap_timeline_blocks_per_doc(hits: Vec<SearchHit>, max_per_doc: usize) -> Vec<SearchHit> {
    let mut block_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut out = Vec::with_capacity(hits.len());
    for hit in hits {
        if hit.node.kind == NodeKind::Block {
            let doc_key = timeline_block_doc_key(&hit.node);
            let count = block_counts.entry(doc_key).or_insert(0);
            if *count >= max_per_doc {
                continue;
            }
            *count += 1;
        }
        out.push(hit);
    }
    out
}

fn accept_timeline_hit_if_allowed(
    node: &Node,
    dedup: bool,
    dedup_tracker: &mut BroadcastDedupTracker,
    block_doc_counts: &mut BTreeMap<String, usize>,
) -> bool {
    if !dedup {
        return true;
    }
    if node.kind == NodeKind::Block {
        let doc_key = timeline_block_doc_key(node);
        if block_doc_counts.get(&doc_key).copied().unwrap_or(0) >= TIMELINE_MAX_BLOCKS_PER_DOC {
            return false;
        }
        if !dedup_tracker.accept_node(node) {
            return false;
        }
        *block_doc_counts.entry(doc_key).or_insert(0) += 1;
        true
    } else {
        dedup_tracker.accept_node(node)
    }
}

/// Deduplicate scored node-bearing items using [`BroadcastDedupTracker`], retaining the higher
/// scored entry (or richer positive `turn_index` on score ties within `1e-9`).
pub(crate) fn dedup_node_candidates<T>(
    items: Vec<T>,
    mut node_of: impl FnMut(&T) -> &Node,
    mut score_of: impl FnMut(&T) -> f64,
) -> Vec<T> {
    let mut tracker = BroadcastDedupTracker::new();
    let mut out: Vec<T> = Vec::with_capacity(items.len());
    let mut slot_by_winner: BTreeMap<String, usize> = BTreeMap::new();
    for item in items {
        let winner = tracker.check_or_insert_node(node_of(&item));
        match winner {
            None => {
                let id = node_of(&item).id.clone();
                let idx = out.len();
                slot_by_winner.insert(id, idx);
                out.push(item);
            }
            Some(winner_id) => {
                if let Some(&idx) = slot_by_winner.get(&winner_id) {
                    let cand_score = score_of(&item);
                    let exist_score = score_of(&out[idx]);
                    let strictly_higher_score = cand_score > exist_score + 1e-9;
                    let tied_and_richer = (cand_score - exist_score).abs() <= 1e-9
                        && node_has_richer_turn_index(node_of(&item), node_of(&out[idx]));
                    if strictly_higher_score || tied_and_richer {
                        out[idx] = item;
                    }
                }
            }
        }
    }
    out
}

fn load_dedup_info_by_ids(
    conn: &Connection,
    ids: &[String],
) -> Result<BTreeMap<String, DedupNodeInfo>, StoreError> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut out = BTreeMap::new();
    for chunk in ids.chunks(500) {
        let placeholders = (1..=chunk.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT id, kind, author_pubkey, created_at, content, meta_json, local_meta_json \
             FROM nodes WHERE id IN ({placeholders})"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter()), |row| {
            let id: String = row.get(0)?;
            let kind =
                NodeKind::from_stored(&row.get::<_, String>(1)?).map_err(super::stored_err)?;
            let author_pubkey: String = row.get(2)?;
            let created_at: i64 = row.get(3)?;
            let content: String = row.get(4)?;
            let meta_json: String = row.get(5)?;
            let local_meta_json: String = row.get(6)?;
            Ok((
                id,
                kind,
                author_pubkey,
                created_at,
                content,
                meta_json,
                local_meta_json,
            ))
        })?;
        for row in rows {
            let (id, kind, author_pubkey, created_at, content, meta_json, local_meta_json) = row?;
            let meta = serde_json::from_str::<Value>(&meta_json).ok();
            let local_meta = serde_json::from_str::<Value>(&local_meta_json).ok();
            out.insert(
                id.clone(),
                DedupNodeInfo {
                    id,
                    kind,
                    author_pubkey,
                    session_id: extract_node_session_id(meta.as_ref()).unwrap_or_default(),
                    created_at,
                    turn_index: extract_node_turn_index(meta.as_ref(), local_meta.as_ref()),
                    norm_content: normalize_dedup_content(&content),
                },
            );
        }
    }
    Ok(out)
}

fn collapse_route_list(
    list: Vec<(String, f64)>,
    canonical_by_id: &BTreeMap<String, String>,
) -> Vec<(String, f64)> {
    let mut best: BTreeMap<String, f64> = BTreeMap::new();
    for (id, sim) in list {
        let cid = canonical_by_id.get(&id).cloned().unwrap_or(id);
        let entry = best.entry(cid).or_insert(0.0);
        *entry = entry.max(sim);
    }
    best.into_iter().collect()
}

struct Bm25SqlFilters<'a> {
    as_of_explicit: Option<i64>,
    since: Option<i64>,
    session_id: Option<&'a str>,
    exclude_session_id: Option<&'a str>,
    explicit_kinds: Option<&'a [&'static str]>,
    provenance_role: Option<&'a str>,
    exclude_context_only: bool,
    exclude_hidden_projects: bool,
    project_slug: Option<&'a str>,
    include_human_prompts: bool,
}

impl Bm25SqlFilters<'_> {
    fn any_active(&self) -> bool {
        self.as_of_explicit.is_some()
            || self.since.is_some()
            || self.session_id.is_some()
            || self.exclude_session_id.is_some()
            || self.explicit_kinds.is_some()
            || self.provenance_role.is_some()
            || self.exclude_context_only
            || self.exclude_hidden_projects
            || self.project_slug.is_some()
    }
}

fn run_bm25_query_in_conn(
    conn: &Connection,
    expr: &str,
    filters: &Bm25SqlFilters<'_>,
    tier_limit: usize,
    snapshot: &TopologySnapshot,
    as_of: i64,
    passes_meta: &impl Fn(&CompactNodeMeta) -> bool,
) -> Result<Vec<(String, f64)>, StoreError> {
    let mut out = Vec::new();
    if filters.any_active() {
        let mut sql = String::from(
            "SELECT nodes_fts.id, bm25(nodes_fts) \
             FROM nodes_fts \
             CROSS JOIN nodes n ON n.id = nodes_fts.id \
             WHERE nodes_fts MATCH ?1",
        );
        let mut sql_params: Vec<rusqlite::types::Value> =
            vec![rusqlite::types::Value::Text(expr.to_owned())];
        if let Some(upper) = filters.as_of_explicit {
            sql_params.push(rusqlite::types::Value::Integer(upper));
            let idx = sql_params.len();
            sql.push_str(&format!(" AND n.created_at <= ?{idx}"));
        }
        if let Some(lower) = filters.since {
            sql_params.push(rusqlite::types::Value::Integer(lower));
            let idx = sql_params.len();
            sql.push_str(&format!(" AND n.created_at >= ?{idx}"));
        }
        if let Some(sid) = filters.session_id {
            sql_params.push(rusqlite::types::Value::Text(sid.to_owned()));
            let idx = sql_params.len();
            sql.push_str(&format!(
                " AND (json_extract(n.meta_json, '$.session_id') = ?{idx} \
                       OR json_extract(n.meta_json, '$.dsh.session_id') = ?{idx})"
            ));
        }
        if let Some(ex_sid) = filters.exclude_session_id {
            sql_params.push(rusqlite::types::Value::Text(ex_sid.to_owned()));
            let idx = sql_params.len();
            sql.push_str(&format!(
                " AND COALESCE(json_extract(n.meta_json, '$.session_id'), '') <> ?{idx} \
                  AND COALESCE(json_extract(n.meta_json, '$.dsh.session_id'), '') <> ?{idx}"
            ));
        }
        if let Some(kinds) = filters.explicit_kinds {
            if kinds.is_empty() {
                sql.push_str(" AND 0 = 1");
            } else {
                let mut placeholders = Vec::with_capacity(kinds.len());
                for &k in kinds {
                    sql_params.push(rusqlite::types::Value::Text(k.to_owned()));
                    placeholders.push(format!("?{}", sql_params.len()));
                }
                sql.push_str(&format!(" AND n.kind IN ({})", placeholders.join(", ")));
            }
        }
        if let Some(want_role) = filters.provenance_role {
            sql_params.push(rusqlite::types::Value::Text(want_role.to_owned()));
            let idx = sql_params.len();
            sql.push_str(&format!(
                " AND LOWER(COALESCE(\
                    CASE WHEN json_type(n.meta_json, '$.provenance_role') = 'text' \
                         THEN NULLIF(TRIM(json_extract(n.meta_json, '$.provenance_role'), char(9, 10, 13, 32)), '') END, \
                    CASE WHEN json_type(n.local_meta_json, '$.provenance_role') = 'text' \
                         THEN NULLIF(TRIM(json_extract(n.local_meta_json, '$.provenance_role'), char(9, 10, 13, 32)), '') END, \
                    n.author_role\
                )) = ?{idx}"
            ));
        }
        if filters.exclude_context_only {
            sql_params.push(rusqlite::types::Value::Integer(as_of));
            let as_of_idx = sql_params.len();
            sql.push_str(&format!(
                " AND NOT ( \
                    n.kind = 'turn_assistant' \
                    AND COALESCE(json_type(n.local_meta_json, '$.context_only'), '') IN ('true', 'integer') \
                    AND COALESCE(json_extract(n.local_meta_json, '$.context_only'), 0) = 1 \
                    AND NOT EXISTS ( \
                      SELECT 1 FROM arrows pa \
                      JOIN actors act ON act.pubkey = pa.author_pubkey \
                      WHERE pa.target_id = n.id \
                        AND ( \
                          (pa.role = 'preference' AND pa.type IN ('prefers', 'rejects')) \
                          OR (pa.role = 'associative' AND pa.type = 'stet:refines') \
                        ) \
                        AND pa.status = 'canon' \
                        AND pa.valid_from <= ?{as_of_idx} \
                        AND pa.created_at <= ?{as_of_idx} \
                        AND (pa.valid_until IS NULL OR pa.valid_until > ?{as_of_idx}) \
                        AND ( \
                          act.author_role = 'human' \
                          OR EXISTS ( \
                            SELECT 1 FROM attestations att \
                            JOIN actors att_act ON att_act.pubkey = att.author_pubkey \
                            WHERE att.target_id = pa.id \
                              AND att.standing = 'canon' \
                              AND att_act.author_role = 'human' \
                              AND att.created_at <= ?{as_of_idx} \
                              AND (att.valid_until IS NULL OR att.valid_until > ?{as_of_idx}) \
                          ) \
                        ) \
                        AND EXISTS ( \
                          SELECT 1 FROM nodes src \
                          JOIN node_effective_visibility sev ON sev.node_id = src.id \
                          WHERE src.id = pa.source_id \
                            AND src.kind = 'turn_user' \
                            AND src.author_role = 'human' \
                            AND src.created_at <= ?{as_of_idx} \
                            AND sev.effective_visibility <> 'vault_only' \
                            AND COALESCE(json_extract(src.meta_json, '$.ui_state'), '') <> 'pruned' \
                            AND COALESCE(json_extract(src.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                            AND COALESCE(json_extract(src.local_meta_json, '$.off_the_record'), 0) = 0 \
                            AND COALESCE(json_extract(src.local_meta_json, '$.shredded'), 0) = 0 \
                            AND NOT EXISTS ( \
                              SELECT 1 FROM arrows prune_a \
                              WHERE prune_a.source_id = src.id \
                                AND prune_a.role = 'causal' \
                                AND prune_a.type = 'replies_to' \
                                AND prune_a.status = 'pruned' \
                                AND ( \
                                  prune_a.author_pubkey = src.author_pubkey \
                                  OR prune_a.author_pubkey IN ( \
                                    SELECT pubkey FROM actors WHERE author_role = 'human' \
                                  ) \
                                ) \
                            ) \
                        ) \
                    ) \
                  )"
            ));
        }
        if filters.exclude_hidden_projects {
            sql.push_str(
                " AND NOT EXISTS ( \
                    SELECT 1 FROM v8_project_nodes pn \
                    WHERE pn.node_id = n.id AND pn.thought_field_visible = 0 \
                  )",
            );
        }
        if let Some(slug) = filters.project_slug {
            sql_params.push(rusqlite::types::Value::Text(slug.to_owned()));
            let slug_idx = sql_params.len();
            if filters.include_human_prompts {
                sql.push_str(&format!(
                    " AND ( \
                        EXISTS ( \
                          SELECT 1 FROM v8_project_nodes pn \
                          WHERE pn.node_id = n.id AND pn.project_slug = ?{slug_idx} \
                        ) \
                        OR ( \
                          n.kind = 'turn_user' AND n.author_role = 'human' \
                          AND LOWER(COALESCE(json_extract(n.local_meta_json, '$.project'), '')) = ?{slug_idx} \
                        ) \
                      )"
                ));
            } else {
                sql.push_str(&format!(
                    " AND EXISTS ( \
                        SELECT 1 FROM v8_project_nodes pn \
                        WHERE pn.node_id = n.id AND pn.project_slug = ?{slug_idx} \
                      )"
                ));
            }
        }
        sql_params.push(rusqlite::types::Value::Integer(tier_limit as i64));
        let limit_idx = sql_params.len();
        sql.push_str(&format!(" ORDER BY bm25(nodes_fts) LIMIT ?{limit_idx}"));

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(sql_params.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
        })?;
        for row in rows {
            let (id, bm) = row?;
            if let Some(meta) = snapshot.readable_node_at(&id, as_of) {
                if passes_meta(meta) {
                    out.push((id, bm));
                }
            }
        }
    } else {
        let mut stmt = conn.prepare(
            "SELECT id, bm25(nodes_fts) FROM nodes_fts \
             WHERE nodes_fts MATCH ?1 ORDER BY bm25(nodes_fts) LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![expr, tier_limit as i64], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
        })?;
        for row in rows {
            let (id, bm) = row?;
            if let Some(meta) = snapshot.readable_node_at(&id, as_of) {
                if passes_meta(meta) {
                    out.push((id, bm));
                }
            }
        }
    }
    Ok(out)
}

fn normalize_vec_384(raw: &[f64; EMBEDDING_DIM]) -> Option<[f32; EMBEDDING_DIM]> {
    let mut sum_sq = 0.0_f64;
    for &v in raw {
        if !v.is_finite() {
            return None;
        }
        sum_sq += v * v;
    }
    if sum_sq <= 1e-18 {
        return None;
    }
    let norm = sum_sq.sqrt();
    let mut out = [0.0_f32; EMBEDDING_DIM];
    for (dst, &src) in out.iter_mut().zip(raw.iter()) {
        *dst = (src / norm) as f32;
    }
    Some(out)
}

/// Compute `v_rocchio = normalize(0.5 * normalize(v_query) + 0.5 * normalize(mean(seed_vecs)))`.
pub(crate) fn compute_rocchio_vector(
    query_vec: &[f32; EMBEDDING_DIM],
    seed_vecs: &[[f32; EMBEDDING_DIM]],
) -> Option<[f32; EMBEDDING_DIM]> {
    if seed_vecs.is_empty() || is_zero_vector(query_vec) {
        return None;
    }
    let mut mean_acc = [0.0_f64; EMBEDDING_DIM];
    let mut valid_seeds = 0usize;
    for sv in seed_vecs {
        if is_zero_vector(sv) || sv.iter().any(|v| !v.is_finite()) {
            continue;
        }
        let mut s_norm_sq = 0.0_f64;
        for &v in sv {
            let f = f64::from(v);
            s_norm_sq += f * f;
        }
        if s_norm_sq <= 1e-18 {
            continue;
        }
        let inv = 1.0 / s_norm_sq.sqrt();
        for (acc, &v) in mean_acc.iter_mut().zip(sv.iter()) {
            *acc += f64::from(v) * inv;
        }
        valid_seeds += 1;
    }
    if valid_seeds == 0 {
        return None;
    }
    let inv_k = 1.0 / (valid_seeds as f64);
    for acc in &mut mean_acc {
        *acc *= inv_k;
    }
    let centroid = normalize_vec_384(&mean_acc)?;

    let mut q_f64 = [0.0_f64; EMBEDDING_DIM];
    for (dst, &src) in q_f64.iter_mut().zip(query_vec.iter()) {
        *dst = f64::from(src);
    }
    let q_unit = normalize_vec_384(&q_f64)?;

    let mut blended = [0.0_f64; EMBEDDING_DIM];
    for ((dst, &qv), &cv) in blended.iter_mut().zip(q_unit.iter()).zip(centroid.iter()) {
        *dst = 0.5 * f64::from(qv) + 0.5 * f64::from(cv);
    }
    normalize_vec_384(&blended)
}

fn load_semantic_vector_by_id(
    stmt: &mut rusqlite::Statement<'_>,
    node_id: &str,
) -> Result<Option<[f32; EMBEDDING_DIM]>, StoreError> {
    let stored: Option<Vec<u8>> = stmt
        .query_row(params![node_id], |row| row.get(0))
        .optional()?;
    match stored {
        None => Ok(None),
        Some(blob) => match vector_from_blob(&blob) {
            Some(v) => Ok(Some(v)),
            None => Err(StoreError::Internal(format!(
                "nodes_semantic_vec row {node_id} is not a {EMBEDDING_DIM}-f32 blob"
            ))),
        },
    }
}

fn seed_root_doc_id(snapshot: &TopologySnapshot, start_id: &str, as_of: i64) -> String {
    let mut cur = start_id;
    let mut visited = BTreeSet::new();
    visited.insert(cur);
    for _ in 0..8 {
        let Some(meta) = snapshot.readable_node_at(cur, as_of) else {
            break;
        };
        let Some(ref pid) = meta.parent_id else {
            break;
        };
        if !visited.insert(pid.as_str()) || snapshot.readable_node_at(pid, as_of).is_none() {
            break;
        }
        cur = pid.as_str();
    }
    cur.to_owned()
}

/// Build the Rocchio query-plus-seed-centroid vector (`0.5 * v_query + 0.5 * centroid`) from up to
/// `max_seeds` readable `seed_ids` with stored vectors in `nodes_semantic_vec`, preferring
/// distinct sessions / root documents so one dense thread does not dominate the centroid.
pub(crate) fn compute_rocchio_vector_in_conn(
    conn: &Connection,
    snapshot: &TopologySnapshot,
    query_vec: &[f32; EMBEDDING_DIM],
    seed_ids: &[String],
    as_of: i64,
    max_seeds: usize,
) -> Result<Option<[f32; EMBEDDING_DIM]>, StoreError> {
    if seed_ids.is_empty() || max_seeds == 0 || is_zero_vector(query_vec) {
        return Ok(None);
    }
    let mut unique_readable: Vec<String> = Vec::new();
    let mut seen_ids: BTreeSet<&str> = BTreeSet::new();
    for id in seed_ids {
        if !seen_ids.insert(id.as_str()) {
            continue;
        }
        let Some(meta) = snapshot.readable_node_at(id, as_of) else {
            continue;
        };
        if meta.is_crawler_finding {
            continue;
        }
        unique_readable.push(id.clone());
    }
    if unique_readable.is_empty() {
        return Ok(None);
    }

    let mut session_by_id: BTreeMap<String, String> = BTreeMap::new();
    for chunk in unique_readable.chunks(500) {
        let placeholders = (1..=chunk.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("SELECT id, meta_json FROM nodes WHERE id IN ({placeholders})");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (id, meta_json) = row?;
            let meta = serde_json::from_str::<Value>(&meta_json).ok();
            if let Some(sid) = extract_node_session_id(meta.as_ref()) {
                session_by_id.insert(id, sid);
            }
        }
    }

    let mut vec_stmt =
        conn.prepare("SELECT embedding FROM nodes_semantic_vec WHERE node_id = ?1")?;
    let mut diverse_vecs: Vec<[f32; EMBEDDING_DIM]> = Vec::with_capacity(max_seeds);
    let mut fallback_vecs: Vec<[f32; EMBEDDING_DIM]> = Vec::new();
    let mut seen_scopes: BTreeSet<String> = BTreeSet::new();

    for id in &unique_readable {
        let Some(sv) = load_semantic_vector_by_id(&mut vec_stmt, id)? else {
            continue;
        };
        let scope = if let Some(sid) = session_by_id.get(id) {
            format!("s:{sid}")
        } else {
            format!("d:{}", seed_root_doc_id(snapshot, id, as_of))
        };
        if seen_scopes.insert(scope) {
            diverse_vecs.push(sv);
            if diverse_vecs.len() >= max_seeds {
                break;
            }
        } else if diverse_vecs.len() + fallback_vecs.len() < max_seeds {
            fallback_vecs.push(sv);
        }
    }
    for sv in fallback_vecs {
        if diverse_vecs.len() >= max_seeds {
            break;
        }
        diverse_vecs.push(sv);
    }

    Ok(compute_rocchio_vector(query_vec, &diverse_vecs))
}

/// Run one fail-closed KNN pass over `nodes_semantic_vec` using a precomputed Rocchio vector
/// `rocchio_vec`, enforcing `snapshot.readable_node_at`, `!is_crawler_finding`, `kinds`, `since`,
/// `exclude_session_id`, optional `provenance_role` (pushed down before truncation so minority
/// roles are never starved), and the anti-drift dual cosine gate
/// (`rocchio_cos >= min_rocchio_cos && query_cos >= min_query_cos`).
///
/// Returns `(node_id, rocchio_cos, query_cos)` sorted by `rocchio_cos DESC, query_cos DESC, id ASC`,
/// excluding `seed_ids` so all returned slots are genuinely new semantic expansions.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rocchio_expand_semantic_candidates_in_conn(
    conn: &Connection,
    snapshot: &TopologySnapshot,
    query_vec: &[f32; EMBEDDING_DIM],
    rocchio_vec: &[f32; EMBEDDING_DIM],
    seed_ids: &[String],
    kinds: Option<&[NodeKind]>,
    since: Option<i64>,
    as_of: i64,
    exclude_session_id: Option<&str>,
    provenance_role: Option<&str>,
    min_rocchio_cos: f64,
    min_query_cos: f64,
    limit: usize,
) -> Result<Vec<(String, f64, f64)>, StoreError> {
    if limit == 0
        || !min_rocchio_cos.is_finite()
        || !min_query_cos.is_finite()
        || is_zero_vector(query_vec)
        || is_zero_vector(rocchio_vec)
    {
        return Ok(Vec::new());
    }
    if kinds.is_some_and(<[NodeKind]>::is_empty) {
        return Ok(Vec::new());
    }
    let allowed_kinds = effective_search_kinds_slice(kinds);
    let explicit_trace_gloss = kinds.is_some_and(|ks| ks.contains(&NodeKind::TraceGloss));
    let explicit_turn_assistant = kinds.is_some_and(|ks| ks.contains(&NodeKind::TurnAssistant));
    let seed_set: BTreeSet<&str> = seed_ids.iter().map(String::as_str).collect();
    let clean_exclude = exclude_session_id.map(str::trim).filter(|s| !s.is_empty());
    let clean_prov_role = provenance_role
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let excluded_session_ids: BTreeSet<String> = match clean_exclude {
        Some(ex_sid) => {
            let mut stmt = conn.prepare(
                "SELECT id FROM nodes \
                 WHERE json_extract(meta_json, '$.session_id') = ?1 \
                    OR json_extract(meta_json, '$.dsh.session_id') = ?1",
            )?;
            let rows = stmt.query_map(params![ex_sid], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
        }
        None => BTreeSet::new(),
    };

    let knn_pool = if clean_prov_role.is_some() {
        (limit.saturating_mul(32)).clamp(512, 2048)
    } else {
        (limit.saturating_mul(16)).clamp(256, 1024)
    };
    let knn_rows = knn_rows_from_table(conn, "nodes_semantic_vec", rocchio_vec, knn_pool)?;
    let mut best_by_id: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    for (id, doc_vec) in knn_rows {
        if seed_set.contains(id.as_str()) {
            continue;
        }
        let Some(meta) = snapshot.readable_node_at(&id, as_of) else {
            continue;
        };
        if !allowed_kinds.contains(meta.kind.as_str())
            || (!explicit_trace_gloss && meta.is_crawler_finding)
            || (!explicit_turn_assistant && snapshot.is_context_only_at(meta, as_of))
            || since.is_some_and(|s| meta.created_at < s)
            || excluded_session_ids.contains(&id)
        {
            continue;
        }
        let rocchio_cos = cosine_similarity(rocchio_vec, &doc_vec);
        if rocchio_cos < min_rocchio_cos {
            continue;
        }
        let query_cos = cosine_similarity(query_vec, &doc_vec);
        if query_cos < min_query_cos {
            continue;
        }
        best_by_id
            .entry(id)
            .and_modify(|(prev_r, prev_q)| {
                if rocchio_cos > *prev_r {
                    *prev_r = rocchio_cos;
                    *prev_q = query_cos;
                }
            })
            .or_insert((rocchio_cos, query_cos));
    }

    if let Some(ref want_role) = clean_prov_role {
        let cand_set: BTreeSet<String> = best_by_id.keys().cloned().collect();
        let prov_allowed = filter_ids_by_provenance_role(conn, &cand_set, want_role)?;
        best_by_id.retain(|id, _| prov_allowed.contains(id));
    }

    let mut ranked: Vec<(String, f64, f64)> = best_by_id
        .into_iter()
        .map(|(id, (r_cos, q_cos))| (id, r_cos, q_cos))
        .collect();
    ranked.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| b.2.total_cmp(&a.2))
            .then_with(|| a.0.cmp(&b.0))
    });
    ranked.truncate(limit);
    Ok(ranked)
}

fn filter_ids_by_provenance_role(
    conn: &Connection,
    candidate_ids: &BTreeSet<String>,
    want_role: &str,
) -> Result<BTreeSet<String>, StoreError> {
    if candidate_ids.is_empty() {
        return Ok(BTreeSet::new());
    }
    let all_ids: Vec<&String> = candidate_ids.iter().collect();
    let mut matched = BTreeSet::new();
    for chunk in all_ids.chunks(500) {
        let placeholders = (1..=chunk.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT id, author_role, meta_json, local_meta_json FROM nodes WHERE id IN ({placeholders})"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter().copied()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                AuthorRole::from_stored(&row.get::<_, String>(1)?).map_err(super::stored_err)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (id, author_role, meta_json, local_meta_json) = row?;
            let meta = serde_json::from_str::<Value>(&meta_json).ok();
            let local_meta = serde_json::from_str::<Value>(&local_meta_json).ok();
            if resolve_node_provenance_role(author_role, meta.as_ref(), local_meta.as_ref())
                == want_role
            {
                matched.insert(id);
            }
        }
    }
    Ok(matched)
}

fn hydrate_nodes_by_ids(
    conn: &Connection,
    ids: &[String],
) -> Result<BTreeMap<String, Node>, StoreError> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut out = BTreeMap::new();
    for chunk in ids.chunks(500) {
        let placeholders = (1..=chunk.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("SELECT {NODE_READ_COLUMNS} FROM nodes n WHERE n.id IN ({placeholders})");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter()), row_to_node)?;
        for row in rows {
            let node = row?;
            out.insert(node.id.clone(), node);
        }
    }
    Ok(out)
}

/// Fail-closed node hydration enforcing [`READABLE_PREDICATE`] (excludes `vault_only`,
/// `off_the_record`, `shredded`, and pruned nodes).
pub(crate) fn hydrate_readable_nodes_by_ids_in_conn(
    conn: &Connection,
    ids: &[String],
) -> Result<BTreeMap<String, Node>, StoreError> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut out = BTreeMap::new();
    for chunk in ids.chunks(500) {
        let placeholders = (1..=chunk.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT {NODE_READ_COLUMNS} FROM nodes n {READABLE_JOIN} \
             WHERE n.id IN ({placeholders}) AND {READABLE_PREDICATE}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter()), row_to_node)?;
        for row in rows {
            let node = row?;
            out.insert(node.id.clone(), node);
        }
    }
    Ok(out)
}

/// One active human-signed `canon` `preference.prefers` / `preference.rejects` arrow touching a
/// candidate node set.
#[derive(Clone, Debug)]
pub(crate) struct ActivePreferenceEdge {
    pub arrow_id: String,
    pub user_node_id: String,
    pub assistant_node_id: String,
    /// `"endorsed"` (`preference.prefers`) or `"rejected"` (`preference.rejects`).
    pub stance: &'static str,
    pub valid_from: i64,
    pub created_at: i64,
}

/// Query active human-signed or human-attested `canon` conversational stance arrows
/// (`preference.prefers`, `preference.rejects`, or `associative.stet:refines`;
/// `valid_from <= as_of`, `created_at <= as_of`, `valid_until IS NULL OR valid_until > as_of`)
/// touching any ID in `candidate_ids`, ordered deterministically newest-first.
pub(crate) fn query_active_human_preference_edges_in_conn(
    conn: &Connection,
    candidate_ids: &[String],
    as_of: i64,
) -> Result<Vec<ActivePreferenceEdge>, StoreError> {
    if candidate_ids.is_empty() {
        return Ok(Vec::new());
    }
    let pred_refines = super::stances::PRED_REFINES;
    let mut seen_arrows: BTreeSet<String> = BTreeSet::new();
    let mut edges: Vec<ActivePreferenceEdge> = Vec::new();
    for chunk in candidate_ids.chunks(450) {
        let placeholders = (0..chunk.len())
            .map(|i| format!("?{}", i + 3))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT a.id, a.source_id, a.target_id, a.role, a.type, a.valid_from, a.created_at \
             FROM arrows a \
             JOIN actors act ON act.pubkey = a.author_pubkey \
             WHERE ( \
                 (a.role = 'preference' AND a.type IN ('prefers', 'rejects')) \
                 OR (a.role = 'associative' AND a.type = ?2) \
               ) \
               AND a.status = 'canon' \
               AND ( \
                 act.author_role = 'human' \
                 OR EXISTS ( \
                   SELECT 1 FROM attestations att \
                   JOIN actors att_act ON att_act.pubkey = att.author_pubkey \
                   WHERE att.target_id = a.id \
                     AND att.standing = 'canon' \
                     AND att_act.author_role = 'human' \
                     AND att.created_at <= ?1 \
                     AND (att.valid_until IS NULL OR att.valid_until > ?1) \
                 ) \
               ) \
               AND a.valid_from <= ?1 \
               AND a.created_at <= ?1 \
               AND (a.valid_until IS NULL OR a.valid_until > ?1) \
               AND (a.source_id IN ({placeholders}) OR a.target_id IN ({placeholders}))"
        );
        let mut bound: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 2);
        bound.push(rusqlite::types::Value::Integer(as_of));
        bound.push(rusqlite::types::Value::Text(pred_refines.to_owned()));
        for id in chunk {
            bound.push(rusqlite::types::Value::Text(id.clone()));
        }
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(bound.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?;
        for row in rows {
            let (arrow_id, source_id, target_id, role_raw, arrow_type_raw, valid_from, created_at) =
                row?;
            if !seen_arrows.insert(arrow_id.clone()) {
                continue;
            }
            let stance = match (role_raw.as_str(), ArrowType::from_stored(&arrow_type_raw)) {
                ("preference", Ok(ArrowType::Prefers)) => "endorsed",
                ("preference", Ok(ArrowType::Rejects)) => "rejected",
                ("associative", Ok(ArrowType::Namespaced(ref name))) if name == pred_refines => {
                    "refined"
                }
                _ => continue,
            };
            edges.push(ActivePreferenceEdge {
                arrow_id,
                user_node_id: source_id,
                assistant_node_id: target_id,
                stance,
                valid_from,
                created_at,
            });
        }
    }
    edges.sort_by(|a, b| {
        b.valid_from
            .cmp(&a.valid_from)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.arrow_id.cmp(&b.arrow_id))
    });
    Ok(edges)
}

#[derive(Clone, Debug)]
pub(crate) struct ActiveProposedStanceEdge {
    pub arrow_id: String,
    pub user_node_id: String,
    pub assistant_node_id: String,
    pub stance: &'static str,
    pub confidence: f64,
    pub rationale: Option<String>,
    pub classifier_model: Option<String>,
    pub valid_from: i64,
    pub created_at: i64,
}

/// Query active high-confidence (`>= min_confidence`, `stance_classifier == "llm"`) bot-`proposed`
/// conversational stances (`preference.prefers` when `include_endorsements == true`, plus
/// `preference.rejects` and `associative.stet:refines`) touching any ID in `candidate_ids` as of
/// `as_of`, excluding pairs that already have an active human-canon stance.
/// Never mutates arrow status — surfaced strictly in tentative stance fields.
pub(crate) fn query_active_proposed_stance_edges_in_conn(
    conn: &Connection,
    candidate_ids: &[String],
    as_of: i64,
    min_confidence: f64,
    include_endorsements: bool,
) -> Result<Vec<ActiveProposedStanceEdge>, StoreError> {
    if candidate_ids.is_empty() {
        return Ok(Vec::new());
    }
    let pred_refines = super::stances::PRED_REFINES;
    let pref_types_sql = if include_endorsements {
        "a.type IN ('prefers', 'rejects')"
    } else {
        "a.type = 'rejects'"
    };
    let mut seen_arrows: BTreeSet<String> = BTreeSet::new();
    let mut edges: Vec<ActiveProposedStanceEdge> = Vec::new();
    for chunk in candidate_ids.chunks(450) {
        let placeholders = (0..chunk.len())
            .map(|i| format!("?{}", i + 3))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT a.id, a.source_id, a.target_id, a.role, a.type, a.meta_json, \
                    a.valid_from, a.created_at \
             FROM arrows a \
             JOIN actors act ON act.pubkey = a.author_pubkey \
             WHERE ( \
                 (a.role = 'preference' AND {pref_types_sql}) \
                 OR (a.role = 'associative' AND a.type = ?2) \
               ) \
               AND a.status = 'proposed' \
               AND act.author_role = 'bot' \
               AND a.valid_from <= ?1 \
               AND a.created_at <= ?1 \
               AND (a.valid_until IS NULL OR a.valid_until > ?1) \
               AND (a.source_id IN ({placeholders}) OR a.target_id IN ({placeholders})) \
               AND NOT EXISTS ( \
                 SELECT 1 FROM arrows hc \
                 JOIN actors hc_act ON hc_act.pubkey = hc.author_pubkey \
                 WHERE hc.source_id = a.source_id \
                   AND hc.target_id = a.target_id \
                   AND ( \
                     (hc.role = 'preference' AND hc.type IN ('prefers', 'rejects')) \
                     OR (hc.role = 'associative' AND hc.type = ?2) \
                   ) \
                   AND hc.status = 'canon' \
                   AND hc.valid_from <= ?1 \
                   AND hc.created_at <= ?1 \
                   AND (hc.valid_until IS NULL OR hc.valid_until > ?1) \
                   AND ( \
                     hc_act.author_role = 'human' \
                     OR EXISTS ( \
                       SELECT 1 FROM attestations att \
                       JOIN actors att_act ON att_act.pubkey = att.author_pubkey \
                       WHERE att.target_id = hc.id \
                         AND att.standing = 'canon' \
                         AND att_act.author_role = 'human' \
                         AND att.created_at <= ?1 \
                         AND (att.valid_until IS NULL OR att.valid_until > ?1) \
                     ) \
                   ) \
               )"
        );
        let mut bound: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 2);
        bound.push(rusqlite::types::Value::Integer(as_of));
        bound.push(rusqlite::types::Value::Text(pred_refines.to_owned()));
        for id in chunk {
            bound.push(rusqlite::types::Value::Text(id.clone()));
        }
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(bound.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })?;
        for row in rows {
            let (
                arrow_id,
                source_id,
                target_id,
                role_raw,
                arrow_type_raw,
                meta_json,
                valid_from,
                created_at,
            ) = row?;
            if !seen_arrows.insert(arrow_id.clone()) {
                continue;
            }
            let stance = match (role_raw.as_str(), ArrowType::from_stored(&arrow_type_raw)) {
                ("preference", Ok(ArrowType::Prefers)) if include_endorsements => "endorsed",
                ("preference", Ok(ArrowType::Rejects)) => "rejected",
                ("associative", Ok(ArrowType::Namespaced(ref name))) if name == pred_refines => {
                    "refined"
                }
                _ => continue,
            };
            let Some(confidence) = super::posture::extract_llm_stance_confidence(&meta_json) else {
                continue;
            };
            if confidence < min_confidence {
                continue;
            }
            let parsed_meta = serde_json::from_str::<Value>(&meta_json).ok();
            let rationale = parsed_meta
                .as_ref()
                .and_then(|v| v.get("rationale").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let classifier_model = parsed_meta
                .as_ref()
                .and_then(|v| v.get("model").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            edges.push(ActiveProposedStanceEdge {
                arrow_id,
                user_node_id: source_id,
                assistant_node_id: target_id,
                stance,
                confidence: super::util::round4(confidence),
                rationale,
                classifier_model,
                valid_from,
                created_at,
            });
        }
    }
    edges.sort_by(|a, b| {
        b.confidence
            .total_cmp(&a.confidence)
            .then_with(|| b.valid_from.cmp(&a.valid_from))
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.arrow_id.cmp(&b.arrow_id))
    });
    Ok(edges)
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

/// Exact vector-route candidates over a bounded set of `node_ids` from `table_name`, applying
/// [`VECTOR_MIN_SIMILARITY`]. Uses single-key `WHERE node_id = ?1` lookups so `sqlite-vec`
/// executes `VEC0_QUERY_PLAN_POINT` instead of falling back to `VEC0_QUERY_PLAN_FULLSCAN` on
/// non-KNN `IN (...)` predicates.
fn vector_candidates_for_ids(
    conn: &Connection,
    table_name: &'static str,
    query_vector: &[f32],
    node_ids: &[&str],
) -> Result<Vec<(String, f64)>, StoreError> {
    if is_zero_vector(query_vector) || node_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!("SELECT embedding FROM {table_name} WHERE node_id = ?1");
    let mut stmt = conn.prepare(&sql)?;
    let mut out = Vec::new();
    for &id in node_ids {
        let Some(stored) = stmt
            .query_row(params![id], |row| row.get::<_, Vec<u8>>(0))
            .optional()?
        else {
            continue;
        };
        let Some(vector) = vector_from_blob(&stored) else {
            return Err(StoreError::Internal(format!(
                "{table_name} row {id} is not a {EMBEDDING_DIM}-f32 blob"
            )));
        };
        let cosine = cosine_similarity(query_vector, &vector);
        if cosine >= VECTOR_MIN_SIMILARITY {
            out.push((id.to_owned(), cosine.max(0.0)));
        }
    }
    Ok(out)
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
        let pending = self.list_unembedded_nodes_with_context(
            ListUnembeddedNodesRequest { model, limit },
            true,
        )?;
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
        self.list_unembedded_nodes_with_context(request, false)
    }

    /// Return up to `limit` readable (strictly non-`vault_only`) unembedded nodes, optionally
    /// including lower-priority `context_only` `TurnAssistant` dialogue replies (used by
    /// `backfill_semantic_embeddings` so explicit assistant search and `TopicBrief` / `query_timeline`
    /// can retrieve LLM turns semantically without polluting ontology/taste/default human search).
    pub fn list_unembedded_nodes_with_context(
        &self,
        request: ListUnembeddedNodesRequest,
        include_context_only: bool,
    ) -> Result<ListUnembeddedNodesOutcome, StoreError> {
        let model = normalize_embedding_model_id(&request.model);
        if model.is_empty() {
            return Err(StoreError::InvalidInput("model must not be empty".into()));
        }
        let limit = request.limit.unwrap_or(16).clamp(1, 128);
        self.read_only(move |conn| {
            let high_conf_llm_stance_exists = format!(
                "(n.kind = 'turn_assistant' AND EXISTS ( \
                   SELECT 1 FROM arrows pa \
                   JOIN actors act ON act.pubkey = pa.author_pubkey \
                   WHERE pa.target_id = n.id \
                     AND ( \
                       (pa.role = 'preference' AND pa.type IN ('prefers', 'rejects')) \
                       OR (pa.role = 'associative' AND pa.type = 'stet:refines') \
                     ) \
                     AND pa.status = 'proposed' \
                     AND pa.valid_until IS NULL \
                     AND act.author_role = 'bot' \
                     AND json_extract(pa.meta_json, '$.stance_classifier') = 'llm' \
                     AND CAST(COALESCE(json_extract(pa.meta_json, '$.confidence'), 0.0) AS REAL) >= {} \
                     AND EXISTS ( \
                       SELECT 1 FROM nodes src \
                       JOIN node_effective_visibility sev ON sev.node_id = src.id \
                       WHERE src.id = pa.source_id \
                         AND src.kind = 'turn_user' \
                         AND src.author_role = 'human' \
                         AND sev.effective_visibility <> 'vault_only' \
                         AND COALESCE(json_extract(src.meta_json, '$.ui_state'), '') <> 'pruned' \
                         AND COALESCE(json_extract(src.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                         AND COALESCE(json_extract(src.local_meta_json, '$.off_the_record'), 0) = 0 \
                         AND COALESCE(json_extract(src.local_meta_json, '$.shredded'), 0) = 0 \
                         AND NOT EXISTS ( \
                           SELECT 1 FROM arrows prune_a \
                           WHERE prune_a.source_id = src.id \
                             AND prune_a.role = 'causal' \
                             AND prune_a.type = 'replies_to' \
                             AND prune_a.status = 'pruned' \
                             AND ( \
                               prune_a.author_pubkey = src.author_pubkey \
                               OR prune_a.author_pubkey IN ( \
                                 SELECT pubkey FROM actors WHERE author_role = 'human' \
                               ) \
                             ) \
                         ) \
                     ) \
                 ))",
                super::posture::HIGH_CONF_STANCE_THRESHOLD
            );
            let context_gate = if include_context_only {
                String::new()
            } else {
                format!(
                    " AND ({NOT_QUARANTINED_CONTEXT_ASSISTANT_PREDICATE} OR {high_conf_llm_stance_exists})"
                )
            };
            let priority_order = if include_context_only {
                format!(
                    "CASE \
                       WHEN n.kind = 'meme' THEN 0 \
                       WHEN n.kind = 'motif' THEN 1 \
                       WHEN NOT ({NOT_QUARANTINED_CONTEXT_ASSISTANT_PREDICATE}) \
                            AND NOT ({high_conf_llm_stance_exists}) THEN 3 \
                       ELSE 2 \
                     END"
                )
            } else {
                "CASE WHEN n.kind = 'meme' THEN 0 WHEN n.kind = 'motif' THEN 1 ELSE 2 END"
                    .to_owned()
            };
            let mut stmt = conn.prepare(&format!(
                "SELECT n.id, n.kind, n.content, n.meta_json, n.local_meta_json, em.model, em.content_hash \
                 FROM nodes n {READABLE_JOIN} \
                 LEFT JOIN v8_embedding_meta em ON em.node_id = n.id \
                 WHERE {READABLE_PREDICATE} \
                   AND length(trim(n.content)) > 0 \
                   AND n.kind <> 'tool_run' \
                   AND COALESCE(json_extract(n.meta_json, '$.snapshot_role'), '') <> 'l2_burst' \
                   {context_gate} \
                 ORDER BY {priority_order}, n.created_at DESC, n.id ASC"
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
        self.search_field_with_options(SearchFieldExtendedRequest {
            query: request.query,
            kinds: request.kinds,
            since: None,
            as_of: request.as_of,
            session_id: None,
            exclude_session_id: None,
            provenance_role: None,
            sort: None,
            dedup: None,
            compact: None,
            include_assistant_context: None,
            min_score: request.min_score,
            limit: request.limit,
            query_embedding: request.query_embedding,
        })
    }

    /// Annotate a compact search result with active readable conversational stances (`human_stance`
    /// for canon human arrows, `tentative_stance` for high-confidence >= 0.80 LLM-classified
    /// proposed arrows), strictly fail-closed on `vault_only`, privacy, pruning, and `as_of`.
    pub fn annotate_compact_search_result(
        &self,
        mut compact: CompactSearchFieldResult,
    ) -> Result<CompactSearchFieldResult, StoreError> {
        let turn_ids: Vec<String> = compact
            .items
            .iter()
            .filter(|it| matches!(it.kind, NodeKind::TurnUser | NodeKind::TurnAssistant))
            .map(|it| it.id.clone())
            .collect();
        if turn_ids.is_empty() {
            return Ok(compact);
        }
        let as_of = compact.as_of;
        let snapshot = self.topology_snapshot()?;
        type StanceMaps = (
            BTreeMap<String, (&'static str, String)>,
            BTreeMap<String, (&'static str, String, f64, Option<String>)>,
        );
        let (canon_map, tentative_map): StanceMaps = self.read_only(move |conn| {
            let mut canon_out: BTreeMap<String, (&'static str, String)> = BTreeMap::new();
            let mut tent_out: BTreeMap<String, (&'static str, String, f64, Option<String>)> =
                BTreeMap::new();
            let raw_canon = query_active_human_preference_edges_in_conn(conn, &turn_ids, as_of)?;
            for edge in raw_canon {
                let Some(um) = snapshot.readable_node_at(&edge.user_node_id, as_of) else {
                    continue;
                };
                let Some(am) = snapshot.readable_node_at(&edge.assistant_node_id, as_of) else {
                    continue;
                };
                if um.kind != NodeKind::TurnUser
                    || um.author_role != AuthorRole::Human
                    || am.kind != NodeKind::TurnAssistant
                {
                    continue;
                }
                canon_out
                    .entry(edge.user_node_id.clone())
                    .or_insert_with(|| (edge.stance, edge.assistant_node_id.clone()));
                canon_out
                    .entry(edge.assistant_node_id.clone())
                    .or_insert_with(|| (edge.stance, edge.user_node_id.clone()));
            }
            let raw_prop = query_active_proposed_stance_edges_in_conn(
                conn,
                &turn_ids,
                as_of,
                super::posture::HIGH_CONF_STANCE_THRESHOLD,
                true,
            )?;
            for edge in raw_prop {
                let Some(um) = snapshot.readable_node_at(&edge.user_node_id, as_of) else {
                    continue;
                };
                let Some(am) = snapshot.readable_node_at(&edge.assistant_node_id, as_of) else {
                    continue;
                };
                if um.kind != NodeKind::TurnUser
                    || um.author_role != AuthorRole::Human
                    || am.kind != NodeKind::TurnAssistant
                {
                    continue;
                }
                if !canon_out.contains_key(&edge.user_node_id) {
                    tent_out
                        .entry(edge.user_node_id.clone())
                        .or_insert_with(|| {
                            (
                                edge.stance,
                                edge.assistant_node_id.clone(),
                                edge.confidence,
                                edge.rationale.clone(),
                            )
                        });
                }
                if !canon_out.contains_key(&edge.assistant_node_id) {
                    tent_out
                        .entry(edge.assistant_node_id.clone())
                        .or_insert_with(|| {
                            (
                                edge.stance,
                                edge.user_node_id.clone(),
                                edge.confidence,
                                edge.rationale.clone(),
                            )
                        });
                }
            }
            Ok((canon_out, tent_out))
        })?;
        for item in &mut compact.items {
            if let Some((stance, peer_id)) = canon_map.get(&item.id) {
                item.human_stance = Some((*stance).to_owned());
                item.stance_peer_id = Some(peer_id.clone());
            } else if let Some((stance, peer_id, conf, rat)) = tentative_map.get(&item.id) {
                item.tentative_stance = Some((*stance).to_owned());
                item.tentative_stance_peer_id = Some(peer_id.clone());
                item.tentative_stance_confidence = Some(*conf);
                item.tentative_stance_rationale = rat.clone();
            }
        }
        Ok(compact)
    }

    /// Resolve the query's semantic vector ONLY when `nodes_semantic_vec` is populated and the
    /// daemon-owned embedder returns a non-zero vector matching `active_embedding_space`.
    pub(crate) fn resolve_active_semantic_query_vec(
        &self,
        snapshot: &TopologySnapshot,
        query_text: &str,
    ) -> Option<[f32; EMBEDDING_DIM]> {
        if query_text.trim().is_empty() || snapshot.semantic_meta.is_empty() {
            return None;
        }
        let active_space = snapshot.active_embedding_space.as_deref()?;
        let (gate_model, gate_vec) = self.embedder.embed_query(query_text)?;
        let norm_gate_model = normalize_embedding_model_id(&gate_model);
        if norm_gate_model == active_space && !is_zero_vector(&gate_vec) {
            Some(gate_vec)
        } else {
            None
        }
    }

    /// Zero-extra-HTTP-call Rocchio seed-centroid semantic expansion over `nodes_semantic_vec`.
    ///
    /// Strictly active ONLY when `nodes_semantic_vec` is populated and `self.embedder.embed_query`
    /// returns a vector matching `active_embedding_space` (otherwise returns an empty `Vec` so
    /// offline hash-vector vaults never drift). Enforces fail-closed `readable_node_at`,
    /// `!is_crawler_finding`, `kinds`, `since`, `exclude_session_id`, and the anti-drift dual gate
    /// `rocchio_cos >= min_rocchio_cos && query_cos >= min_query_cos`.
    #[allow(clippy::too_many_arguments, dead_code)]
    pub(crate) fn rocchio_expand_semantic_candidates(
        &self,
        query_text: &str,
        seed_ids: &[String],
        kinds: Option<&[NodeKind]>,
        since: Option<i64>,
        as_of: i64,
        exclude_session_id: Option<&str>,
        provenance_role: Option<&str>,
        min_rocchio_cos: f64,
        min_query_cos: f64,
        limit: usize,
    ) -> Result<Vec<(String, f64, f64)>, StoreError> {
        if query_text.trim().is_empty() || seed_ids.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let snapshot = self.topology_snapshot()?;
        let Some(query_vec) = self.resolve_active_semantic_query_vec(&snapshot, query_text) else {
            return Ok(Vec::new());
        };
        let seed_ids_owned: Vec<String> = seed_ids.to_vec();
        let kinds_owned: Option<Vec<NodeKind>> = kinds.map(<[NodeKind]>::to_vec);
        let exclude_owned: Option<String> = exclude_session_id.map(ToOwned::to_owned);
        let prov_owned: Option<String> = provenance_role.map(ToOwned::to_owned);
        self.read_only(move |conn| {
            let Some(rocchio_vec) = compute_rocchio_vector_in_conn(
                conn,
                &snapshot,
                &query_vec,
                &seed_ids_owned,
                as_of,
                5,
            )?
            else {
                return Ok(Vec::new());
            };
            rocchio_expand_semantic_candidates_in_conn(
                conn,
                &snapshot,
                &query_vec,
                &rocchio_vec,
                &seed_ids_owned,
                kinds_owned.as_deref(),
                since,
                as_of,
                exclude_owned.as_deref(),
                prov_owned.as_deref(),
                min_rocchio_cos,
                min_query_cos,
                limit,
            )
        })
    }

    /// Extended three-way entry recall with optional temporal (`since`/`as_of`), `session_id`,
    /// `exclude_session_id`, `provenance_role`, `sort`, and `dedup` filters (default `"solo"` slice).
    pub fn search_field_with_options(
        &self,
        request: SearchFieldExtendedRequest,
    ) -> Result<SearchFieldResult, StoreError> {
        self.search_field_inner(request, false, None, false)
    }

    /// Extended three-way entry recall scoped to `"solo"`, `"project:<slug>"`, or `"all"`.
    pub fn search_field_in_slice(
        &self,
        request: SearchFieldExtendedRequest,
        slice_id: Option<&str>,
        include_human_prompts: bool,
    ) -> Result<SearchFieldResult, StoreError> {
        self.search_field_inner(request, false, slice_id, include_human_prompts)
    }

    fn search_field_inner(
        &self,
        request: SearchFieldExtendedRequest,
        skip_self_echo: bool,
        slice_id: Option<&str>,
        include_human_prompts: bool,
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
        if let Some(since) = request.since {
            if since < 0 {
                return Err(StoreError::InvalidInput("since must be >= 0".into()));
            }
        }
        if let Some(as_of_explicit) = request.as_of {
            if as_of_explicit < 0 {
                return Err(StoreError::InvalidInput("as_of must be >= 0".into()));
            }
            if let Some(since) = request.since {
                if since > as_of_explicit {
                    return Err(StoreError::InvalidInput("since must be <= as_of".into()));
                }
            }
        }
        let session_id = match request.session_id {
            Some(raw) => {
                let clean = raw.trim().to_owned();
                if clean.is_empty() {
                    return Err(StoreError::InvalidInput(
                        "session_id must not be empty".into(),
                    ));
                }
                Some(clean)
            }
            None => None,
        };
        let exclude_session_id = match request.exclude_session_id {
            Some(raw) => {
                let clean = raw.trim().to_owned();
                if clean.is_empty() {
                    return Err(StoreError::InvalidInput(
                        "exclude_session_id must not be empty".into(),
                    ));
                }
                Some(clean)
            }
            None => None,
        };
        let provenance_role = normalize_provenance_role_filter(request.provenance_role.as_deref())?;
        if let Some(explicit) = &request.query_embedding {
            if explicit.len() != EMBEDDING_DIM {
                return Err(StoreError::InvalidInput(format!(
                    "query_embedding must contain {EMBEDDING_DIM} dimensions"
                )));
            }
        }

        let slice_scope = super::project::SliceScope::parse(slice_id)?;
        let since = request.since;
        let as_of = request.as_of.unwrap_or_else(super::now_ms);
        let sort = request.sort.unwrap_or_default();
        let dedup = request.dedup.unwrap_or(false);
        let norm_query_for_echo = if skip_self_echo {
            normalize_dedup_content(&request.query)
        } else {
            String::new()
        };
        let terms = query_terms(&request.query);
        let explicit_trace_gloss = request
            .kinds
            .as_ref()
            .is_some_and(|ks| ks.contains(&NodeKind::TraceGloss));
        let explicit_turn_assistant = request
            .kinds
            .as_ref()
            .is_some_and(|ks| ks.contains(&NodeKind::TurnAssistant))
            || request.include_assistant_context.unwrap_or(false);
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
        let as_of_explicit = request.as_of;
        let explicit_kinds: Option<Vec<&'static str>> = request.kinds.as_ref().map(|ks| {
            ks.iter()
                .map(|k| k.as_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        });
        let has_slice_filter = matches!(slice_scope, super::project::SliceScope::Project(_))
            || (slice_scope == super::project::SliceScope::Solo
                && snapshot.has_hidden_project_nodes);
        let has_sql_filters = since.is_some()
            || as_of_explicit.is_some()
            || session_id.is_some()
            || exclude_session_id.is_some()
            || explicit_kinds.is_some()
            || provenance_role.is_some()
            || has_slice_filter;
        let has_filters = has_sql_filters || dedup;

        let slice_allowed: Option<BTreeSet<String>> = match &slice_scope {
            super::project::SliceScope::Project(_) => Some(
                snapshot
                    .nodes
                    .iter()
                    .filter(|m| {
                        m.readable
                            && m.created_at <= as_of
                            && m.matches_slice(&slice_scope, include_human_prompts)
                    })
                    .map(|m| m.id.clone())
                    .collect(),
            ),
            super::project::SliceScope::Solo | super::project::SliceScope::All => None,
        };
        if slice_allowed.as_ref().is_some_and(BTreeSet::is_empty) {
            return Ok(SearchFieldResult {
                abstained: true,
                items: Vec::new(),
                as_of,
                min_score,
                limit,
                candidate_count: 0,
                terms: terms_count,
            });
        }

        self.read_only(move |conn| {
            let session_allowed: Option<BTreeSet<String>> = match session_id.as_deref() {
                Some(sid) => {
                    let sql = format!(
                        "SELECT n.id FROM nodes n {READABLE_JOIN} \
                         WHERE (json_extract(n.meta_json, '$.session_id') = ?1 \
                                OR json_extract(n.meta_json, '$.dsh.session_id') = ?1) \
                           AND {READABLE_PREDICATE}"
                    );
                    let mut stmt = conn.prepare(&sql)?;
                    let rows = stmt.query_map(params![sid], |r| r.get::<_, String>(0))?;
                    Some(rows.collect::<rusqlite::Result<BTreeSet<_>>>()?)
                }
                None => None,
            };
            if session_allowed.as_ref().is_some_and(BTreeSet::is_empty) {
                return Ok(SearchFieldResult {
                    abstained: true,
                    items: Vec::new(),
                    as_of,
                    min_score,
                    limit,
                    candidate_count: 0,
                    terms: terms_count,
                });
            }
            let excluded_session_ids: BTreeSet<String> = match exclude_session_id.as_deref() {
                Some(ex_sid) => {
                    let mut stmt = conn.prepare(
                        "SELECT id FROM nodes \
                         WHERE json_extract(meta_json, '$.session_id') = ?1 \
                            OR json_extract(meta_json, '$.dsh.session_id') = ?1",
                    )?;
                    let rows = stmt.query_map(params![ex_sid], |r| r.get::<_, String>(0))?;
                    rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
                }
                None => BTreeSet::new(),
            };

            let passes_meta = |meta: &CompactNodeMeta| -> bool {
                meta.matches_slice(&slice_scope, include_human_prompts)
                    && allowed_kinds.contains(meta.kind.as_str())
                    && (explicit_trace_gloss || !meta.is_crawler_finding)
                    && (explicit_turn_assistant || !snapshot.is_context_only_at(meta, as_of))
                    && since.is_none_or(|s| meta.created_at >= s)
                    && session_allowed
                        .as_ref()
                        .is_none_or(|set| set.contains(&meta.id))
                    && !excluded_session_ids.contains(&meta.id)
            };

            let exclude_context_only_sql = !explicit_turn_assistant && snapshot.has_context_only;
            let exclude_hidden_projects_sql = snapshot.has_hidden_project_nodes
                && slice_scope == super::project::SliceScope::Solo;
            let project_slug_sql = slice_scope.project_slug();
            let pool = if has_filters {
                (limit_for_query * 16).max(256)
            } else {
                (limit_for_query * 8).max(64)
            };
            let vec_pool = if has_filters {
                (limit_for_query * 32).clamp(1024, 4096)
            } else if exclude_context_only_sql {
                (limit_for_query * 16).clamp(256, 4096)
            } else {
                (limit_for_query * 8).max(128)
            };

            let sql_filters = Bm25SqlFilters {
                as_of_explicit,
                since,
                session_id: session_id.as_deref(),
                exclude_session_id: exclude_session_id.as_deref(),
                explicit_kinds: explicit_kinds.as_deref(),
                provenance_role: provenance_role.as_deref(),
                exclude_context_only: exclude_context_only_sql,
                exclude_hidden_projects: exclude_hidden_projects_sql,
                project_slug: project_slug_sql,
                include_human_prompts,
            };

            let mut bm25_raw: BTreeMap<String, f64> = BTreeMap::new();
            if let Some(expr) = fts_expression(&terms) {
                for (id, bm) in run_bm25_query_in_conn(
                    conn,
                    &expr,
                    &sql_filters,
                    pool,
                    &snapshot,
                    as_of,
                    &passes_meta,
                )? {
                    bm25_raw
                        .entry(id)
                        .and_modify(|prev| *prev = prev.min(bm))
                        .or_insert(bm);
                }

                // 2-tier IDF-aware BM25 for multi-term queries on real vaults (`N >= 64`):
                // protects long domain-anchor documents and rare-term sessions from eviction by
                // short generic prompts matching high-frequency query terms.
                // Both `n_docs` and per-term `df` are computed strictly over readable nodes at
                // `as_of` so `vault_only`, `off_the_record`, `shredded`, pruned, and future nodes
                // can never act as an existence oracle or influence Tier-2 boost decisions.
                let n_docs = snapshot
                    .nodes
                    .iter()
                    .filter(|n| {
                        n.readable
                            && n.created_at <= as_of
                            && (explicit_turn_assistant || !snapshot.is_context_only_at(n, as_of))
                    })
                    .count();
                if terms.len() >= 2 && n_docs >= 64 {
                    let mut df_stmt =
                        conn.prepare("SELECT id FROM nodes_fts WHERE nodes_fts MATCH ?1")?;
                    let mut present: Vec<(&str, usize, f64)> = Vec::with_capacity(terms.len());
                    for t in &terms {
                        let safe = fts_safe_term(t);
                        if safe.is_empty() {
                            continue;
                        }
                        let single_expr = format!("\"{safe}\"");
                        let rows =
                            df_stmt.query_map(params![single_expr], |r| r.get::<_, String>(0))?;
                        let mut df = 0usize;
                        for row in rows {
                            let id = row?;
                            if snapshot.readable_node_at(&id, as_of).is_some_and(|meta| {
                                explicit_turn_assistant || !snapshot.is_context_only_at(meta, as_of)
                            }) {
                                df += 1;
                            }
                        }
                        if df > 0 {
                            let idf = ((n_docs as f64 + 1.0) / (df as f64 + 1.0)).ln();
                            present.push((t.as_str(), df, idf));
                        }
                    }
                    drop(df_stmt);

                    present.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(b.0)));
                    if present.len() >= 2 {
                        let (t1, df1, idf1) = present[0];
                        let (t2, df2, idf2) = present[1];
                        let (_, df_max, idf_min) = present[present.len() - 1];
                        let run_and_tier = (terms.len() >= 3
                            && (idf2 > idf_min + 0.5 || df2.saturating_mul(3) < df_max))
                            || (present.len() == 2
                                && (idf1 > idf_min + 0.5 || df1.saturating_mul(3) < df_max));
                        let mut and_boosted_ids: BTreeSet<String> = BTreeSet::new();
                        let mut and_hit_count = 0usize;
                        if run_and_tier {
                            let and_expr =
                                format!("\"{}\" AND \"{}\"", fts_safe_term(t1), fts_safe_term(t2));
                            let and_rows = run_bm25_query_in_conn(
                                conn,
                                &and_expr,
                                &sql_filters,
                                pool,
                                &snapshot,
                                as_of,
                                &passes_meta,
                            )?;
                            and_hit_count = and_rows.len();
                            for (id, bm) in and_rows {
                                if !and_boosted_ids.insert(id.clone()) {
                                    continue;
                                }
                                bm25_raw
                                    .entry(id)
                                    .and_modify(|prev| *prev = prev.min(bm).min(0.0) - 18.0)
                                    .or_insert_with(|| bm.min(0.0) - 18.0);
                            }
                        }
                        if and_hit_count < pool / 4
                            && df1 < (n_docs / 20).max(1)
                            && df1.saturating_mul(4) < df_max
                        {
                            let single_expr = format!("\"{}\"", fts_safe_term(t1));
                            let single_rows = run_bm25_query_in_conn(
                                conn,
                                &single_expr,
                                &sql_filters,
                                pool,
                                &snapshot,
                                as_of,
                                &passes_meta,
                            )?;
                            let mut single_boosted_ids: BTreeSet<String> = BTreeSet::new();
                            for (id, bm) in single_rows {
                                if and_boosted_ids.contains(&id)
                                    || !single_boosted_ids.insert(id.clone())
                                {
                                    continue;
                                }
                                bm25_raw
                                    .entry(id)
                                    .and_modify(|prev| *prev = prev.min(bm).min(0.0) - 4.0)
                                    .or_insert_with(|| bm.min(0.0) - 4.0);
                            }
                        }
                    }
                }
            }
            let mut bm25_list: Vec<(String, f64)> = bm25_raw
                .into_iter()
                .map(|(id, bm)| (id, bm25_similarity(bm)))
                .collect();

            let scoped_allowed: Option<BTreeSet<String>> = match (&session_allowed, &slice_allowed)
            {
                (Some(s), Some(p)) => Some(s.intersection(p).cloned().collect()),
                (Some(s), None) => Some(s.clone()),
                (None, Some(p)) => Some(p.clone()),
                (None, None) => None,
            };
            let raw_knn = if let Some(ref allowed) = scoped_allowed {
                let eligible_ids: Vec<&str> = allowed
                    .iter()
                    .filter(|id| {
                        snapshot
                            .readable_node_at(id, as_of)
                            .is_some_and(passes_meta)
                    })
                    .map(String::as_str)
                    .collect();
                vector_candidates_for_ids(conn, vec_table, &query_vector, &eligible_ids)?
            } else {
                vector_candidates_from_table(conn, vec_table, &query_vector, vec_pool)?
            };
            let mut vec_best: BTreeMap<String, f64> = BTreeMap::new();
            for (id, sim) in raw_knn {
                let Some(meta) = snapshot.readable_node_at(&id, as_of) else {
                    continue;
                };
                if !passes_meta(meta) {
                    continue;
                }
                let entry = vec_best.entry(id).or_insert(0.0);
                *entry = entry.max(sim);
            }
            let mut vector: Vec<(String, f64)> = vec_best.into_iter().collect();

            let mut meme: Vec<(String, f64)> =
                meme_candidates_indexed(conn, &terms, &snapshot, &allowed_kinds, as_of)?
                    .into_iter()
                    .filter(|(id, _)| {
                        snapshot
                            .readable_node_at(id, as_of)
                            .is_some_and(passes_meta)
                    })
                    .collect();

            if let Some(ref want_role) = provenance_role {
                let mut all_ids = BTreeSet::new();
                for (id, _) in bm25_list.iter().chain(vector.iter()).chain(meme.iter()) {
                    all_ids.insert(id.clone());
                }
                let prov_allowed = filter_ids_by_provenance_role(conn, &all_ids, want_role)?;
                bm25_list.retain(|(id, _)| prov_allowed.contains(id));
                vector.retain(|(id, _)| prov_allowed.contains(id));
                meme.retain(|(id, _)| prov_allowed.contains(id));
            }

            if dedup {
                // Bound pre-fusion vector hydration cleanly while retaining generous headroom.
                let pre_dedup_vec_cap = (pool * 2).max(1024);
                if vector.len() > pre_dedup_vec_cap {
                    vector.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                    vector.truncate(pre_dedup_vec_cap);
                }
                let union_ids: Vec<String> = {
                    let mut set = BTreeSet::new();
                    for (id, _) in bm25_list.iter().chain(vector.iter()).chain(meme.iter()) {
                        set.insert(id.clone());
                    }
                    set.into_iter().collect()
                };
                let dedup_infos = load_dedup_info_by_ids(conn, &union_ids)?;

                if skip_self_echo && !norm_query_for_echo.is_empty() {
                    let echo_ids: BTreeSet<String> = dedup_infos
                        .values()
                        .filter(|info| {
                            is_self_echo_parts(
                                info.kind,
                                &info.norm_content,
                                info.created_at,
                                &norm_query_for_echo,
                                as_of,
                            )
                        })
                        .map(|info| info.id.clone())
                        .collect();
                    if !echo_ids.is_empty() {
                        bm25_list.retain(|(id, _)| !echo_ids.contains(id));
                        vector.retain(|(id, _)| !echo_ids.contains(id));
                        meme.retain(|(id, _)| !echo_ids.contains(id));
                    }
                }

                // Assign one canonical winner ID per duplicate group across ALL three routes before
                // RRF so verbatim Markdown copies and ±120s simultaneous broadcast turns collapse to
                // the same winner in every route and never starve distinct results behind them.
                let canonical_by_id: BTreeMap<String, String> = {
                    let mut route_stats: BTreeMap<&str, (usize, f64)> = BTreeMap::new();
                    for list in [&bm25_list, &vector, &meme] {
                        for (id, sim) in list {
                            let entry = route_stats.entry(id.as_str()).or_insert((0, 0.0));
                            entry.0 += 1;
                            entry.1 = entry.1.max(*sim);
                        }
                    }
                    let mut ordered: Vec<&DedupNodeInfo> = dedup_infos
                        .values()
                        .filter(|info| route_stats.contains_key(info.id.as_str()))
                        .collect();
                    ordered.sort_by(|a, b| {
                        let (a_routes, a_sim) =
                            route_stats.get(a.id.as_str()).copied().unwrap_or((0, 0.0));
                        let (b_routes, b_sim) =
                            route_stats.get(b.id.as_str()).copied().unwrap_or((0, 0.0));
                        let a_bucket = (a_sim * 1000.0).round() as i64;
                        let b_bucket = (b_sim * 1000.0).round() as i64;
                        b_routes
                            .cmp(&a_routes)
                            .then_with(|| b_bucket.cmp(&a_bucket))
                            .then_with(|| {
                                b.has_positive_turn_index()
                                    .cmp(&a.has_positive_turn_index())
                            })
                            .then_with(|| a.created_at.cmp(&b.created_at))
                            .then_with(|| a.id.cmp(&b.id))
                    });
                    let mut tracker = BroadcastDedupTracker::new();
                    let mut map = BTreeMap::new();
                    for info in ordered {
                        let winner = tracker
                            .check_or_insert(info)
                            .unwrap_or_else(|| info.id.clone());
                        map.insert(info.id.clone(), winner);
                    }
                    map
                };
                bm25_list = collapse_route_list(bm25_list, &canonical_by_id);
                vector = collapse_route_list(vector, &canonical_by_id);
                meme = collapse_route_list(meme, &canonical_by_id);
            } else if skip_self_echo && !norm_query_for_echo.is_empty() {
                let candidate_echo_ids: Vec<String> = {
                    let mut set = BTreeSet::new();
                    for (id, _) in bm25_list.iter().chain(vector.iter()).chain(meme.iter()) {
                        if let Some(meta) = snapshot.readable_node_at(id, as_of) {
                            if meta.kind == NodeKind::TurnUser
                                && as_of.abs_diff(meta.created_at) <= SELF_ECHO_WINDOW_MS
                            {
                                set.insert(id.clone());
                            }
                        }
                    }
                    set.into_iter().collect()
                };
                if !candidate_echo_ids.is_empty() {
                    let infos = load_dedup_info_by_ids(conn, &candidate_echo_ids)?;
                    let echo_ids: BTreeSet<String> = infos
                        .values()
                        .filter(|info| {
                            is_self_echo_parts(
                                info.kind,
                                &info.norm_content,
                                info.created_at,
                                &norm_query_for_echo,
                                as_of,
                            )
                        })
                        .map(|info| info.id.clone())
                        .collect();
                    if !echo_ids.is_empty() {
                        bm25_list.retain(|(id, _)| !echo_ids.contains(id));
                        vector.retain(|(id, _)| !echo_ids.contains(id));
                        meme.retain(|(id, _)| !echo_ids.contains(id));
                    }
                }
            }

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
            let fuse_limit = if dedup {
                (limit * 8).clamp(limit, 512)
            } else {
                limit
            };
            let options = FuseOptions {
                min_score,
                limit: fuse_limit,
                ..FuseOptions::default()
            };
            let fused = fuse(&routes, &options);
            let winner_ids: Vec<String> = fused.items.iter().map(|i| i.id.clone()).collect();
            let hydrated = hydrate_nodes_by_ids(conn, &winner_ids)?;

            let mut items = fused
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

            if dedup {
                items = dedup_node_candidates(items, |hit| &hit.node, |hit| hit.score);
                items.truncate(limit);
            }

            match sort {
                SearchSort::Relevance => {}
                SearchSort::Chronological => {
                    items.sort_by(|a, b| {
                        a.node
                            .created_at
                            .cmp(&b.node.created_at)
                            .then_with(|| a.node.id.cmp(&b.node.id))
                    });
                }
                SearchSort::Newest => {
                    items.sort_by(|a, b| {
                        b.node
                            .created_at
                            .cmp(&a.node.created_at)
                            .then_with(|| a.node.id.cmp(&b.node.id))
                    });
                }
            }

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

    /// Chronological arc and position-shift query: runs hybrid search over a generous candidate
    /// pool with self-echo filtering, cross-session broadcast deduplication, optional Rocchio
    /// seed-centroid semantic expansion, and optional `±N` adjacent + intra-session semantic
    /// `TurnUser` neighbors from matched sessions, returning compact records ordered
    /// chronologically (`created_at ASC, id ASC`). Strictly fail-closed against `vault_only`,
    /// `off_the_record`, `shredded`, and pruned nodes.
    pub fn query_timeline(
        &self,
        request: TimelineQueryRequest,
    ) -> Result<TimelineQueryResult, StoreError> {
        self.query_timeline_in_slice(request, None, false)
    }

    /// Chronological arc and position-shift query scoped to `"solo"`, `"project:<slug>"`, or `"all"`.
    pub fn query_timeline_in_slice(
        &self,
        request: TimelineQueryRequest,
        slice_id: Option<&str>,
        include_human_prompts: bool,
    ) -> Result<TimelineQueryResult, StoreError> {
        if request.query.trim().is_empty() {
            return Err(StoreError::InvalidInput("query must not be blank".into()));
        }
        if request.query.chars().count() > 4096 {
            return Err(StoreError::InvalidInput(
                "query must be at most 4096 characters".into(),
            ));
        }
        let limit = request.limit.unwrap_or(25);
        if !(1..=50).contains(&limit) {
            return Err(StoreError::InvalidInput("limit must be in 1..=50".into()));
        }
        let expand_n = request.expand_session_neighbors.unwrap_or(1);
        if expand_n > 3 {
            return Err(StoreError::InvalidInput(
                "expand_session_neighbors must be in 0..=3".into(),
            ));
        }
        let min_score = request.min_score.unwrap_or(0.05);
        if !(min_score.is_finite() && (0.0..=1.0).contains(&min_score)) {
            return Err(StoreError::InvalidInput(
                "min_score must be in [0,1]".into(),
            ));
        }
        if let Some(since) = request.since {
            if since < 0 {
                return Err(StoreError::InvalidInput("since must be >= 0".into()));
            }
        }
        if let Some(until_explicit) = request.until {
            if until_explicit < 0 {
                return Err(StoreError::InvalidInput("until must be >= 0".into()));
            }
            if let Some(since) = request.since {
                if since > until_explicit {
                    return Err(StoreError::InvalidInput("since must be <= until".into()));
                }
            }
        }
        let provenance_role = normalize_provenance_role_filter(request.provenance_role.as_deref())?;
        let exclude_session_id = match request.exclude_session_id {
            Some(raw) => {
                let clean = raw.trim().to_owned();
                if clean.is_empty() {
                    return Err(StoreError::InvalidInput(
                        "exclude_session_id must not be empty".into(),
                    ));
                }
                Some(clean)
            }
            None => None,
        };

        let dedup = request.dedup.unwrap_or(true);
        let effective_until = request.until.unwrap_or_else(super::now_ms);
        if request.until.is_none() && request.since.is_some_and(|s| s > effective_until) {
            return Ok(TimelineQueryResult {
                query: request.query,
                items: Vec::new(),
                abstained: true,
                primary_count: 0,
                neighbor_count: 0,
                since: request.since,
                until: effective_until,
                min_score,
                limit,
                expand_session_neighbors: expand_n,
            });
        }

        let candidate_limit = (limit * 2).min(100);
        let query_text = request.query.clone();
        let query_lower = request.query.trim().to_lowercase();
        let req_kinds = request.kinds.clone();

        let _ = super::project::SliceScope::parse(slice_id)?;
        let search_res = self.search_field_inner(
            SearchFieldExtendedRequest {
                query: request.query,
                kinds: request.kinds,
                since: request.since,
                as_of: Some(effective_until),
                session_id: None,
                exclude_session_id: exclude_session_id.clone(),
                provenance_role: provenance_role.clone(),
                sort: Some(SearchSort::Relevance),
                dedup: Some(dedup),
                compact: Some(false),
                include_assistant_context: None,
                min_score: Some(min_score),
                limit: Some(candidate_limit),
                query_embedding: None,
            },
            true,
            slice_id,
            include_human_prompts,
        )?;

        let mut primary_hits: Vec<SearchHit> = search_res
            .items
            .into_iter()
            .filter(|hit| !is_self_echo(&hit.node, &query_lower, effective_until))
            .collect();

        // Also surface strong matching `TurnAssistant` replies (including `context_only` dialogue
        // turns) when `kinds` was omitted and `provenance_role` permits bot turns, so queries
        // mentioning phrasing that only appeared in an LLM reply still retrieve the exchange and
        // its paired user agreement/disagreement.
        if req_kinds.is_none() && provenance_role.as_deref().is_none_or(|r| r == "bot") {
            let primary_was_empty = primary_hits.is_empty();
            let asst_min_score = if primary_was_empty {
                min_score
            } else {
                min_score.max(0.25)
            };
            let asst_cap = (limit / 3).clamp(2, 6);
            let q_terms = query_terms(&query_text);
            if let Ok(asst_res) = self.search_field_inner(
                SearchFieldExtendedRequest {
                    query: query_text.clone(),
                    kinds: Some(vec![NodeKind::TurnAssistant]),
                    since: request.since,
                    as_of: Some(effective_until),
                    session_id: None,
                    exclude_session_id: exclude_session_id.clone(),
                    provenance_role: provenance_role.clone(),
                    sort: Some(SearchSort::Relevance),
                    dedup: Some(dedup),
                    compact: Some(false),
                    include_assistant_context: Some(true),
                    min_score: Some(asst_min_score),
                    limit: Some((asst_cap * 3).min(24)),
                    query_embedding: None,
                },
                true,
                slice_id,
                include_human_prompts,
            ) {
                let mut existing_ids: BTreeSet<String> =
                    primary_hits.iter().map(|h| h.node.id.clone()).collect();
                let mut added_asst = 0usize;
                for hit in asst_res.items {
                    if added_asst >= asst_cap {
                        break;
                    }
                    if !primary_was_empty
                        && !secondary_assistant_hit_clears_specificity(&hit, &q_terms)
                    {
                        continue;
                    }
                    if existing_ids.insert(hit.node.id.clone()) {
                        primary_hits.push(hit);
                        added_asst += 1;
                    }
                }
            }
        }

        if dedup {
            primary_hits = dedup_node_candidates(primary_hits, |hit| &hit.node, |hit| hit.score);
            primary_hits = cap_timeline_blocks_per_doc(primary_hits, TIMELINE_MAX_BLOCKS_PER_DOC);
        }
        primary_hits.truncate(limit);

        // Zero-extra-HTTP-call Rocchio seed-centroid semantic expansion (strictly active ONLY when
        // `nodes_semantic_vec` is populated and `embedder` returns a vector in the active space).
        let mut rocchio_pair: Option<([f32; EMBEDDING_DIM], [f32; EMBEDDING_DIM])> = None;
        if !primary_hits.is_empty() {
            let snapshot = self.topology_snapshot()?;
            if let Some(query_vec) = self.resolve_active_semantic_query_vec(&snapshot, &query_text)
            {
                let seed_ids: Vec<String> = primary_hits
                    .iter()
                    .take(16)
                    .map(|hit| hit.node.id.clone())
                    .collect();
                let all_primary_ids: Vec<String> =
                    primary_hits.iter().map(|hit| hit.node.id.clone()).collect();
                let rocchio_slots = if limit >= 4 {
                    (limit / 4).clamp(2, 6).min(limit.saturating_sub(1))
                } else {
                    0
                };
                let rocchio_budget = rocchio_slots.max((limit / 2).clamp(4, 12));
                let fetch_limit = (rocchio_budget * 3).clamp(16, 48);
                let since_copy = request.since;
                let kinds_for_rocchio = req_kinds.clone();
                let exclude_for_rocchio = exclude_session_id.clone();
                let prov_for_rocchio = provenance_role.clone();
                let (maybe_r_vec, expanded_nodes): (
                    Option<[f32; EMBEDDING_DIM]>,
                    Vec<(Node, f64)>,
                ) = self.read_only(move |conn| {
                    let Some(r_vec) = compute_rocchio_vector_in_conn(
                        conn,
                        &snapshot,
                        &query_vec,
                        &seed_ids,
                        effective_until,
                        5,
                    )?
                    else {
                        return Ok((None, Vec::new()));
                    };
                    let candidates = rocchio_expand_semantic_candidates_in_conn(
                        conn,
                        &snapshot,
                        &query_vec,
                        &r_vec,
                        &all_primary_ids,
                        kinds_for_rocchio.as_deref(),
                        since_copy,
                        effective_until,
                        exclude_for_rocchio.as_deref(),
                        prov_for_rocchio.as_deref(),
                        0.55,
                        0.35,
                        fetch_limit,
                    )?;
                    if candidates.is_empty() {
                        return Ok((Some(r_vec), Vec::new()));
                    }
                    let cand_ids: Vec<String> =
                        candidates.iter().map(|(id, _, _)| id.clone()).collect();
                    let hydrated = hydrate_nodes_by_ids(conn, &cand_ids)?;
                    let mut hydrated_list = Vec::with_capacity(candidates.len());
                    for (id, r_cos, _) in candidates {
                        if let Some(node) = hydrated.get(&id).cloned() {
                            hydrated_list.push((node, r_cos));
                        }
                    }
                    Ok((Some(r_vec), hydrated_list))
                })?;

                if let Some(r_vec) = maybe_r_vec {
                    rocchio_pair = Some((query_vec, r_vec));
                }

                if !expanded_nodes.is_empty() {
                    let existing_primary_ids: BTreeSet<String> =
                        primary_hits.iter().map(|h| h.node.id.clone()).collect();
                    let eligible_rocchio: Vec<SearchHit> = expanded_nodes
                        .into_iter()
                        .filter_map(|(node, r_cos)| {
                            if existing_primary_ids.contains(&node.id)
                                || is_self_echo(&node, &query_lower, effective_until)
                            {
                                return None;
                            }
                            if let Some(ref want_role) = provenance_role {
                                let meta = serde_json::from_str::<Value>(&node.meta_json).ok();
                                let local_meta =
                                    serde_json::from_str::<Value>(&node.local_meta_json).ok();
                                if resolve_node_provenance_role(
                                    node.author_role,
                                    meta.as_ref(),
                                    local_meta.as_ref(),
                                ) != *want_role
                                {
                                    return None;
                                }
                            }
                            let discounted = (r_cos * 0.55).min(0.45);
                            if discounted < min_score {
                                return None;
                            }
                            Some(SearchHit {
                                node,
                                score: discounted,
                                confidence: r_cos,
                                routes: Vec::new(),
                            })
                        })
                        .collect();

                    if !eligible_rocchio.is_empty() {
                        if rocchio_slots > 0 {
                            let guaranteed_direct_len =
                                limit.saturating_sub(rocchio_slots).min(primary_hits.len());
                            let tail_direct = primary_hits.split_off(guaranteed_direct_len);

                            let mut merge_dedup = BroadcastDedupTracker::new();
                            let mut block_doc_counts: BTreeMap<String, usize> = BTreeMap::new();
                            let mut represented_scopes: BTreeSet<String> = BTreeSet::new();
                            for hit in &primary_hits {
                                if dedup {
                                    merge_dedup.accept_node(&hit.node);
                                    if hit.node.kind == NodeKind::Block {
                                        *block_doc_counts
                                            .entry(timeline_block_doc_key(&hit.node))
                                            .or_insert(0) += 1;
                                    }
                                }
                                represented_scopes.insert(timeline_node_scope(&hit.node));
                            }

                            let mut novel_candidates: Vec<(String, SearchHit)> = Vec::new();
                            let mut existing_scope_candidates: Vec<SearchHit> = Vec::new();
                            for hit in eligible_rocchio {
                                let scope = timeline_node_scope(&hit.node);
                                if !represented_scopes.contains(&scope) {
                                    novel_candidates.push((scope, hit));
                                } else {
                                    existing_scope_candidates.push(hit);
                                }
                            }

                            // Dedicated Rocchio slot selection: prefer distinct novel sessions/docs
                            // not already represented in `direct_keep`, then additional novel hits,
                            // then backfill remaining reserved slots from already-represented scopes.
                            let mut selected_rocchio: Vec<SearchHit> =
                                Vec::with_capacity(rocchio_slots);
                            let mut seen_novel_scopes: BTreeSet<String> = BTreeSet::new();
                            let mut deferred_novel: Vec<SearchHit> = Vec::new();
                            for (scope, hit) in novel_candidates {
                                if selected_rocchio.len() >= rocchio_slots {
                                    break;
                                }
                                if !seen_novel_scopes.contains(&scope) {
                                    if accept_timeline_hit_if_allowed(
                                        &hit.node,
                                        dedup,
                                        &mut merge_dedup,
                                        &mut block_doc_counts,
                                    ) {
                                        seen_novel_scopes.insert(scope);
                                        selected_rocchio.push(hit);
                                    }
                                } else {
                                    deferred_novel.push(hit);
                                }
                            }
                            for hit in deferred_novel {
                                if selected_rocchio.len() >= rocchio_slots {
                                    break;
                                }
                                if accept_timeline_hit_if_allowed(
                                    &hit.node,
                                    dedup,
                                    &mut merge_dedup,
                                    &mut block_doc_counts,
                                ) {
                                    selected_rocchio.push(hit);
                                }
                            }
                            for hit in existing_scope_candidates {
                                if selected_rocchio.len() >= rocchio_slots {
                                    break;
                                }
                                if accept_timeline_hit_if_allowed(
                                    &hit.node,
                                    dedup,
                                    &mut merge_dedup,
                                    &mut block_doc_counts,
                                ) {
                                    selected_rocchio.push(hit);
                                }
                            }

                            let direct_keep_target = limit.saturating_sub(selected_rocchio.len());
                            for hit in tail_direct {
                                if primary_hits.len() >= direct_keep_target {
                                    break;
                                }
                                if accept_timeline_hit_if_allowed(
                                    &hit.node,
                                    dedup,
                                    &mut merge_dedup,
                                    &mut block_doc_counts,
                                ) {
                                    primary_hits.push(hit);
                                }
                            }
                            primary_hits.extend(selected_rocchio);
                        } else {
                            let mut merge_dedup = BroadcastDedupTracker::new();
                            let mut block_doc_counts: BTreeMap<String, usize> = BTreeMap::new();
                            let direct_keep = 1usize.min(primary_hits.len());
                            let tail_direct = primary_hits.split_off(direct_keep);
                            for hit in &primary_hits {
                                if dedup {
                                    merge_dedup.accept_node(&hit.node);
                                    if hit.node.kind == NodeKind::Block {
                                        *block_doc_counts
                                            .entry(timeline_block_doc_key(&hit.node))
                                            .or_insert(0) += 1;
                                    }
                                }
                            }
                            let remaining_slots = limit.saturating_sub(primary_hits.len());
                            if remaining_slots > 0 {
                                let mut competing: Vec<(SearchHit, bool)> =
                                    Vec::with_capacity(tail_direct.len() + eligible_rocchio.len());
                                competing.extend(tail_direct.into_iter().map(|h| (h, false)));
                                competing.extend(eligible_rocchio.into_iter().map(|h| (h, true)));
                                competing.sort_by(|a, b| {
                                    b.0.score
                                        .total_cmp(&a.0.score)
                                        .then_with(|| a.1.cmp(&b.1))
                                        .then_with(|| a.0.node.id.cmp(&b.0.node.id))
                                });
                                let mut added = 0usize;
                                for (hit, _) in competing {
                                    if added >= remaining_slots {
                                        break;
                                    }
                                    if accept_timeline_hit_if_allowed(
                                        &hit.node,
                                        dedup,
                                        &mut merge_dedup,
                                        &mut block_doc_counts,
                                    ) {
                                        primary_hits.push(hit);
                                        added += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let primary_count = primary_hits.len();
        let mut included_ids: BTreeSet<String> = BTreeSet::new();
        let mut matched_turns_by_session: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut primary_turn_users: Vec<Node> = Vec::new();
        let mut primary_turn_assistants: Vec<Node> = Vec::new();
        let mut dedup_tracker = BroadcastDedupTracker::new();
        let mut items: Vec<TimelineItem> = Vec::with_capacity(primary_hits.len());

        for hit in primary_hits {
            included_ids.insert(hit.node.id.clone());
            if dedup {
                dedup_tracker.accept_node(&hit.node);
            }
            if expand_n > 0 && hit.node.kind == NodeKind::TurnUser {
                let meta = serde_json::from_str::<Value>(&hit.node.meta_json).ok();
                if let Some(sid) = extract_node_session_id(meta.as_ref()) {
                    matched_turns_by_session
                        .entry(sid)
                        .or_default()
                        .insert(hit.node.id.clone());
                }
                primary_turn_users.push(hit.node.clone());
            } else if expand_n > 0 && hit.node.kind == NodeKind::TurnAssistant {
                primary_turn_assistants.push(hit.node.clone());
            }
            items.push(TimelineItem::from_node(hit.node, hit.score, false));
        }

        let mut neighbor_count = 0usize;
        if expand_n > 0 && !matched_turns_by_session.is_empty() {
            let since = request.since;
            let prov_filter = provenance_role.clone();
            let query_lower_for_neighbors = query_lower.clone();
            let included_ids_snapshot = included_ids.clone();
            let mut sem_dedup_tracker = dedup_tracker.clone();
            let neighbor_nodes: Vec<(Node, f64)> = self.read_only(move |conn| {
                let sql = format!(
                    "SELECT {NODE_READ_COLUMNS} FROM nodes n {READABLE_JOIN} \
                     WHERE n.kind = 'turn_user' \
                       AND (json_extract(n.meta_json, '$.session_id') = ?1 \
                            OR json_extract(n.meta_json, '$.dsh.session_id') = ?1) \
                       AND n.created_at <= ?2 \
                       AND (?3 IS NULL OR n.created_at >= ?3) \
                       AND {READABLE_PREDICATE} \
                     ORDER BY n.created_at ASC, n.id ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let mut sem_stmt =
                    if rocchio_pair.is_some() {
                        Some(conn.prepare(
                            "SELECT embedding FROM nodes_semantic_vec WHERE node_id = ?1",
                        )?)
                    } else {
                        None
                    };
                let mut out: Vec<(Node, f64)> = Vec::new();
                for (sid, matched_ids) in &matched_turns_by_session {
                    let rows = stmt.query_map(params![sid, effective_until, since], row_to_node)?;
                    let mut session_turns: Vec<Node> = Vec::new();
                    for row in rows {
                        let node = row?;
                        if let Some(ref want_role) = prov_filter {
                            let meta = serde_json::from_str::<Value>(&node.meta_json).ok();
                            let local_meta =
                                serde_json::from_str::<Value>(&node.local_meta_json).ok();
                            if resolve_node_provenance_role(
                                node.author_role,
                                meta.as_ref(),
                                local_meta.as_ref(),
                            ) != *want_role
                            {
                                continue;
                            }
                        }
                        session_turns.push(node);
                    }
                    if dedup && session_turns.len() > 1 {
                        // Collapse hook-vs-backfill duplicates only within the 120s window so
                        // repeated operational prompts ("go", "continue", "run tests") at
                        // distinct turns remain distinct in chronological order and never distort
                        // ±N neighbor slicing.
                        let mut deduped: Vec<Node> = Vec::with_capacity(session_turns.len());
                        let mut pos_by_norm: BTreeMap<String, usize> = BTreeMap::new();
                        for node in session_turns {
                            let norm = normalize_dedup_content(&node.content);
                            if let Some(&existing_idx) = pos_by_norm.get(&norm) {
                                if node.created_at.abs_diff(deduped[existing_idx].created_at)
                                    <= SESSION_TURN_DEDUP_WINDOW_MS
                                {
                                    let cand_matched = matched_ids.contains(&node.id);
                                    let exist_matched =
                                        matched_ids.contains(&deduped[existing_idx].id);
                                    if (cand_matched && !exist_matched)
                                        || (cand_matched == exist_matched
                                            && node_has_richer_turn_index(
                                                &node,
                                                &deduped[existing_idx],
                                            ))
                                    {
                                        deduped[existing_idx] = node;
                                    }
                                    continue;
                                }
                            }
                            pos_by_norm.insert(norm, deduped.len());
                            deduped.push(node);
                        }
                        session_turns = deduped;
                    }
                    let mut neighbor_indices = BTreeSet::new();
                    for (idx, turn) in session_turns.iter().enumerate() {
                        if matched_ids.contains(&turn.id) {
                            let start = idx.saturating_sub(expand_n);
                            let end = (idx + expand_n).min(session_turns.len().saturating_sub(1));
                            for j in start..=end {
                                if j != idx {
                                    neighbor_indices.insert(j);
                                }
                            }
                        }
                    }
                    let mut seen_session_norm: BTreeSet<String> = BTreeSet::new();
                    if dedup {
                        for turn in &session_turns {
                            if matched_ids.contains(&turn.id)
                                || included_ids_snapshot.contains(&turn.id)
                            {
                                let norm = normalize_dedup_content(&turn.content);
                                if !norm.is_empty() {
                                    seen_session_norm.insert(norm);
                                }
                            }
                        }
                    }
                    for &j in &neighbor_indices {
                        let candidate = &session_turns[j];
                        if is_self_echo(candidate, &query_lower_for_neighbors, effective_until) {
                            continue;
                        }
                        if dedup {
                            let _ = sem_dedup_tracker.accept_node(candidate);
                            let norm = normalize_dedup_content(&candidate.content);
                            if !norm.is_empty() {
                                seen_session_norm.insert(norm);
                            }
                        }
                        out.push((candidate.clone(), 0.0));
                    }

                    if let (Some((q_vec, r_vec)), Some(v_stmt)) =
                        (rocchio_pair.as_ref(), sem_stmt.as_mut())
                    {
                        let max_sem_neighbors = expand_n.min(2);
                        let mut sem_scored: Vec<(usize, f64)> = Vec::new();
                        for (j, candidate) in session_turns.iter().enumerate() {
                            if matched_ids.contains(&candidate.id)
                                || included_ids_snapshot.contains(&candidate.id)
                                || neighbor_indices.contains(&j)
                            {
                                continue;
                            }
                            if candidate.content.trim().chars().count() < 25 {
                                continue;
                            }
                            if is_self_echo(candidate, &query_lower_for_neighbors, effective_until)
                            {
                                continue;
                            }
                            let Some(doc_vec) = load_semantic_vector_by_id(v_stmt, &candidate.id)?
                            else {
                                continue;
                            };
                            let r_cos = cosine_similarity(r_vec, &doc_vec);
                            if r_cos < 0.50 {
                                continue;
                            }
                            let q_cos = cosine_similarity(q_vec, &doc_vec);
                            if q_cos < 0.35 {
                                continue;
                            }
                            sem_scored.push((j, r_cos));
                        }
                        sem_scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                        let mut sem_added = 0usize;
                        for (j, r_cos) in sem_scored {
                            if sem_added >= max_sem_neighbors {
                                break;
                            }
                            let candidate = &session_turns[j];
                            if dedup {
                                let norm = normalize_dedup_content(&candidate.content);
                                if !norm.is_empty() && seen_session_norm.contains(&norm) {
                                    continue;
                                }
                                if !sem_dedup_tracker.accept_node(candidate) {
                                    continue;
                                }
                                if !norm.is_empty() {
                                    seen_session_norm.insert(norm);
                                }
                            }
                            out.push((candidate.clone(), r_cos));
                            sem_added += 1;
                        }
                    }
                }
                Ok(out)
            })?;

            for (node, score) in neighbor_nodes {
                if !included_ids.insert(node.id.clone()) {
                    continue;
                }
                if dedup && !dedup_tracker.accept_node(&node) {
                    continue;
                }
                items.push(TimelineItem::from_node(node, score, true));
                neighbor_count += 1;
            }
        }

        // Bidirectional fail-closed stance pairing: annotate and pair timeline items touched by
        // (a) active human-signed/attested `canon` `prefers`/`rejects`/`stet:refines` arrows
        //     (`human_stance`, `stance_peer_id`) and
        // (b) active high-confidence (`>= 0.80`) LLM-classified `proposed` `prefers`/`rejects`/
        //     `stet:refines` arrows (`tentative_stance`, `tentative_stance_peer_id`,
        //     `tentative_stance_confidence`, `tentative_stance_rationale`), kept strictly separate
        //     from human `canon`.
        let allowed_kinds = effective_search_kinds(&req_kinds);
        let allow_turn_user = allowed_kinds.contains(NodeKind::TurnUser.as_str());
        let allow_turn_assistant = allowed_kinds.contains(NodeKind::TurnAssistant.as_str());
        let mut cached_snapshot: Option<Arc<TopologySnapshot>> = None;
        if !items.is_empty() && allow_turn_user && allow_turn_assistant {
            let snapshot = self.topology_snapshot()?;
            cached_snapshot = Some(Arc::clone(&snapshot));
            let candidate_ids: Vec<String> = included_ids.iter().cloned().collect();
            let since = request.since;
            let exclude_for_pref = exclude_session_id.clone();
            let prov_for_pref = provenance_role.clone();
            let query_lower_for_pref = query_lower.clone();
            let included_ids_for_pref = included_ids.clone();

            type TimelineStanceBundle = (
                Vec<Node>,
                BTreeMap<String, (&'static str, String)>,
                BTreeMap<String, (&'static str, String, f64, Option<String>)>,
            );

            let (paired_neighbors, stance_annotations, tentative_annotations): TimelineStanceBundle =
                self.read_only(move |conn| {
                    let raw_edges = query_active_human_preference_edges_in_conn(
                        conn,
                        &candidate_ids,
                        effective_until,
                    )?;
                    let raw_proposed_edges = query_active_proposed_stance_edges_in_conn(
                        conn,
                        &candidate_ids,
                        effective_until,
                        super::posture::HIGH_CONF_STANCE_THRESHOLD,
                        true,
                    )?;
                    let mut eligible_edges: Vec<ActivePreferenceEdge> = Vec::new();
                    let mut eligible_proposed: Vec<ActiveProposedStanceEdge> = Vec::new();
                    let mut endpoint_ids: BTreeSet<String> = BTreeSet::new();
                    for edge in raw_edges {
                        let Some(user_meta) =
                            snapshot.readable_node_at(&edge.user_node_id, effective_until)
                        else {
                            continue;
                        };
                        let Some(asst_meta) =
                            snapshot.readable_node_at(&edge.assistant_node_id, effective_until)
                        else {
                            continue;
                        };
                        if user_meta.kind != NodeKind::TurnUser
                            || user_meta.author_role != AuthorRole::Human
                            || asst_meta.kind != NodeKind::TurnAssistant
                        {
                            continue;
                        }
                        if since
                            .is_some_and(|s| user_meta.created_at < s || asst_meta.created_at < s)
                        {
                            continue;
                        }
                        if !included_ids_for_pref.contains(&edge.user_node_id)
                            && !included_ids_for_pref.contains(&edge.assistant_node_id)
                        {
                            continue;
                        }
                        endpoint_ids.insert(edge.user_node_id.clone());
                        endpoint_ids.insert(edge.assistant_node_id.clone());
                        eligible_edges.push(edge);
                    }
                    for edge in raw_proposed_edges {
                        let Some(user_meta) =
                            snapshot.readable_node_at(&edge.user_node_id, effective_until)
                        else {
                            continue;
                        };
                        let Some(asst_meta) =
                            snapshot.readable_node_at(&edge.assistant_node_id, effective_until)
                        else {
                            continue;
                        };
                        if user_meta.kind != NodeKind::TurnUser
                            || user_meta.author_role != AuthorRole::Human
                            || asst_meta.kind != NodeKind::TurnAssistant
                        {
                            continue;
                        }
                        if since
                            .is_some_and(|s| user_meta.created_at < s || asst_meta.created_at < s)
                        {
                            continue;
                        }
                        if !included_ids_for_pref.contains(&edge.user_node_id)
                            && !included_ids_for_pref.contains(&edge.assistant_node_id)
                        {
                            continue;
                        }
                        endpoint_ids.insert(edge.user_node_id.clone());
                        endpoint_ids.insert(edge.assistant_node_id.clone());
                        eligible_proposed.push(edge);
                    }
                    if eligible_edges.is_empty() && eligible_proposed.is_empty() {
                        return Ok((Vec::new(), BTreeMap::new(), BTreeMap::new()));
                    }
                    let id_vec: Vec<String> = endpoint_ids.into_iter().collect();
                    let hydrated = hydrate_readable_nodes_by_ids_in_conn(conn, &id_vec)?;
                    let mut neighbors: Vec<Node> = Vec::new();
                    let mut added_neighbor_ids: BTreeSet<String> = BTreeSet::new();
                    let mut annotations: BTreeMap<String, (&'static str, String)> = BTreeMap::new();
                    let mut tent_annotations: BTreeMap<
                        String,
                        (&'static str, String, f64, Option<String>),
                    > = BTreeMap::new();

                    let passes_pair_guards = |user_node: &Node, asst_node: &Node| -> bool {
                        let user_meta_val = serde_json::from_str::<Value>(&user_node.meta_json).ok();
                        let asst_meta_val = serde_json::from_str::<Value>(&asst_node.meta_json).ok();
                        if let Some(ref ex_sid) = exclude_for_pref {
                            if extract_node_session_id(user_meta_val.as_ref()).as_deref()
                                == Some(ex_sid.as_str())
                                || extract_node_session_id(asst_meta_val.as_ref()).as_deref()
                                    == Some(ex_sid.as_str())
                            {
                                return false;
                            }
                        }
                        if let Some(ref want_role) = prov_for_pref {
                            let user_local =
                                serde_json::from_str::<Value>(&user_node.local_meta_json).ok();
                            let asst_local =
                                serde_json::from_str::<Value>(&asst_node.local_meta_json).ok();
                            if resolve_node_provenance_role(
                                user_node.author_role,
                                user_meta_val.as_ref(),
                                user_local.as_ref(),
                            ) != *want_role
                                || resolve_node_provenance_role(
                                    asst_node.author_role,
                                    asst_meta_val.as_ref(),
                                    asst_local.as_ref(),
                                ) != *want_role
                            {
                                return false;
                            }
                        }
                        true
                    };

                    for edge in eligible_edges {
                        let Some(user_node) = hydrated.get(&edge.user_node_id) else {
                            continue;
                        };
                        let Some(asst_node) = hydrated.get(&edge.assistant_node_id) else {
                            continue;
                        };
                        if !passes_pair_guards(user_node, asst_node) {
                            continue;
                        }
                        let user_in = included_ids_for_pref.contains(&edge.user_node_id);
                        let asst_in = included_ids_for_pref.contains(&edge.assistant_node_id);
                        if !user_in
                            && is_self_echo(user_node, &query_lower_for_pref, effective_until)
                        {
                            continue;
                        }
                        if !user_in && added_neighbor_ids.insert(user_node.id.clone()) {
                            neighbors.push(user_node.clone());
                        }
                        if !asst_in && added_neighbor_ids.insert(asst_node.id.clone()) {
                            neighbors.push(asst_node.clone());
                        }
                        annotations
                            .entry(user_node.id.clone())
                            .or_insert_with(|| (edge.stance, asst_node.id.clone()));
                        annotations
                            .entry(asst_node.id.clone())
                            .or_insert_with(|| (edge.stance, user_node.id.clone()));
                    }

                    let mut seen_tent_users: BTreeSet<String> = BTreeSet::new();
                    for edge in eligible_proposed {
                        if annotations.contains_key(&edge.user_node_id)
                            || !seen_tent_users.insert(edge.user_node_id.clone())
                        {
                            continue;
                        }
                        let Some(user_node) = hydrated.get(&edge.user_node_id) else {
                            continue;
                        };
                        let Some(asst_node) = hydrated.get(&edge.assistant_node_id) else {
                            continue;
                        };
                        if !passes_pair_guards(user_node, asst_node) {
                            continue;
                        }
                        let user_in = included_ids_for_pref.contains(&edge.user_node_id);
                        let asst_in = included_ids_for_pref.contains(&edge.assistant_node_id);
                        if !user_in
                            && is_self_echo(user_node, &query_lower_for_pref, effective_until)
                        {
                            continue;
                        }
                        if !user_in && added_neighbor_ids.insert(user_node.id.clone()) {
                            neighbors.push(user_node.clone());
                        }
                        if !asst_in && added_neighbor_ids.insert(asst_node.id.clone()) {
                            neighbors.push(asst_node.clone());
                        }
                        tent_annotations
                            .entry(user_node.id.clone())
                            .or_insert_with(|| {
                                (
                                    edge.stance,
                                    asst_node.id.clone(),
                                    edge.confidence,
                                    edge.rationale.clone(),
                                )
                            });
                        if !annotations.contains_key(&asst_node.id) {
                            tent_annotations
                                .entry(asst_node.id.clone())
                                .or_insert_with(|| {
                                    (
                                        edge.stance,
                                        user_node.id.clone(),
                                        edge.confidence,
                                        edge.rationale.clone(),
                                    )
                                });
                        }
                    }

                    Ok((neighbors, annotations, tent_annotations))
                })?;

            for node in paired_neighbors {
                if !included_ids.insert(node.id.clone()) {
                    continue;
                }
                if dedup && !dedup_tracker.accept_node(&node) {
                    continue;
                }
                items.push(TimelineItem::from_node(node, 0.0, true));
                neighbor_count += 1;
            }
            for item in &mut items {
                if let Some((stance, peer_id)) = stance_annotations.get(&item.id) {
                    item.human_stance = Some((*stance).to_owned());
                    item.stance_peer_id = Some(peer_id.clone());
                } else if let Some((stance, peer_id, conf, rat)) =
                    tentative_annotations.get(&item.id)
                {
                    item.tentative_stance = Some((*stance).to_owned());
                    item.tentative_stance_peer_id = Some(peer_id.clone());
                    item.tentative_stance_confidence = Some(*conf);
                    item.tentative_stance_rationale = rat.clone();
                }
            }
        }

        // Automatic bidirectional dialogue context expansion:
        // 1. For each primary matched `TurnUser`, attach up to 1 immediately preceding readable
        //    `TurnAssistant` (if not already paired by a canon/tentative stance) AND up to 1
        //    immediately following readable `TurnAssistant` (the LLM's reply to that user turn).
        // 2. For each primary matched `TurnAssistant` not already paired by a stance arrow, attach
        //    up to 1 immediately following reacting `TurnUser` via explicit `causal.replies_to`.
        // Strictly fail-closed on visibility, privacy, pruning, session exclusions, and bounds.
        let mut added_context_nodes = false;
        if expand_n >= 1
            && allow_turn_assistant
            && provenance_role.as_deref().is_none_or(|r| r == "bot")
            && !primary_turn_users.is_empty()
        {
            let paired_user_ids: BTreeSet<&str> = items
                .iter()
                .filter(|item| {
                    item.kind == NodeKind::TurnUser
                        && (item.human_stance.is_some() || item.tentative_stance.is_some())
                })
                .map(|item| item.id.as_str())
                .collect();
            let primary_users_for_ctx: Vec<(Node, bool)> = primary_turn_users
                .into_iter()
                .map(|u| {
                    let need_prev = !paired_user_ids.contains(u.id.as_str());
                    (u, need_prev)
                })
                .collect();
            if !primary_users_for_ctx.is_empty() {
                let snapshot = match cached_snapshot.as_ref() {
                    Some(snap) => Arc::clone(snap),
                    None => {
                        let s = self.topology_snapshot()?;
                        cached_snapshot = Some(Arc::clone(&s));
                        s
                    }
                };
                let since = request.since;
                let exclude_for_ctx = exclude_session_id.clone();
                let prov_for_ctx = provenance_role.clone();
                let context_neighbors: Vec<Node> = self.read_only(move |conn| {
                    const CONTEXT_ASSISTANT_FALLBACK_WINDOW_MS: i64 = 30 * 60 * 1_000;
                    let mut reply_stmt = conn.prepare(
                        "SELECT a.target_id \
                         FROM arrows a \
                         JOIN nodes n ON n.id = a.target_id \
                         WHERE a.source_id = ?1 \
                           AND a.role = 'causal' \
                           AND a.type = 'replies_to' \
                           AND a.status <> 'pruned' \
                           AND a.valid_from <= ?2 \
                           AND a.created_at <= ?2 \
                           AND (a.valid_until IS NULL OR a.valid_until > ?2) \
                           AND n.kind = 'turn_assistant' \
                         ORDER BY a.valid_from DESC, a.created_at DESC, a.id ASC \
                         LIMIT 1",
                    )?;
                    let mut next_reply_stmt = conn.prepare(
                        "SELECT a.source_id \
                         FROM arrows a \
                         JOIN nodes n ON n.id = a.source_id \
                         WHERE a.target_id = ?1 \
                           AND a.role = 'causal' \
                           AND a.type = 'replies_to' \
                           AND a.status <> 'pruned' \
                           AND a.valid_from <= ?2 \
                           AND a.created_at <= ?2 \
                           AND (a.valid_until IS NULL OR a.valid_until > ?2) \
                           AND n.kind = 'turn_assistant' \
                         ORDER BY a.valid_from ASC, a.created_at ASC, a.id ASC \
                         LIMIT 1",
                    )?;
                    let mut rowid_stmt = conn.prepare("SELECT rowid FROM nodes WHERE id = ?1")?;
                    let mut prev_stmt = conn.prepare(
                        "SELECT n.id, n.kind, n.created_at, n.content, \
                                COALESCE(json_extract(n.meta_json, '$.ui_state'), ''), \
                                COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') \
                         FROM nodes n \
                         WHERE n.kind IN ('turn_user', 'turn_assistant') \
                           AND n.id <> ?1 \
                           AND COALESCE( \
                                 NULLIF(TRIM(json_extract(n.meta_json, '$.session_id')), ''), \
                                 NULLIF(TRIM(json_extract(n.meta_json, '$.dsh.session_id')), '') \
                               ) = ?2 \
                           AND lower(COALESCE(NULLIF(TRIM(json_extract(n.meta_json, '$.modality')), ''), 'text')) = ?3 \
                           AND n.created_at <= ?4 \
                           AND (n.created_at < ?5 OR (n.created_at = ?5 AND n.rowid < ?6)) \
                         ORDER BY n.created_at DESC, n.rowid DESC",
                    )?;
                    let mut next_stmt = conn.prepare(
                        "SELECT n.id, n.kind, n.created_at, n.content, \
                                COALESCE(json_extract(n.meta_json, '$.ui_state'), ''), \
                                COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') \
                         FROM nodes n \
                         WHERE n.kind IN ('turn_user', 'turn_assistant') \
                           AND n.id <> ?1 \
                           AND COALESCE( \
                                 NULLIF(TRIM(json_extract(n.meta_json, '$.session_id')), ''), \
                                 NULLIF(TRIM(json_extract(n.meta_json, '$.dsh.session_id')), '') \
                               ) = ?2 \
                           AND lower(COALESCE(NULLIF(TRIM(json_extract(n.meta_json, '$.modality')), ''), 'text')) = ?3 \
                           AND n.created_at <= ?4 \
                           AND (n.created_at > ?5 OR (n.created_at = ?5 AND n.rowid > ?6)) \
                         ORDER BY n.created_at ASC, n.rowid ASC",
                    )?;

                    let mut candidate_asst_ids: Vec<String> = Vec::new();
                    let mut seen_candidate_ids: BTreeSet<String> = BTreeSet::new();

                    for (u, need_prev) in &primary_users_for_ctx {
                        let u_meta = serde_json::from_str::<Value>(&u.meta_json).ok();
                        let u_session = extract_node_session_id(u_meta.as_ref());
                        let u_modality = extract_normalized_turn_modality(u_meta.as_ref());
                        let u_rowid: Option<i64> = rowid_stmt
                            .query_row(params![u.id], |r| r.get(0))
                            .optional()?;
                        let u_norm = normalize_dedup_content(&u.content);

                        if *need_prev {
                            let reply_target: Option<String> = reply_stmt
                                .query_row(params![u.id, effective_until], |r| r.get(0))
                                .optional()?;
                            let chosen_prev = if let Some(target_id) = reply_target {
                                snapshot
                                    .readable_node_at(&target_id, effective_until)
                                    .filter(|meta| {
                                        meta.kind == NodeKind::TurnAssistant
                                            && since.is_none_or(|s| meta.created_at >= s)
                                    })
                                    .map(|_| target_id)
                            } else if let (Some(ref sid), Some(u_rowid)) = (&u_session, u_rowid) {
                                if exclude_for_ctx.as_deref() == Some(sid.as_str()) {
                                    None
                                } else {
                                    let mut found = None;
                                    let mut rows = prev_stmt.query(params![
                                        u.id,
                                        sid,
                                        u_modality,
                                        effective_until,
                                        u.created_at,
                                        u_rowid,
                                    ])?;
                                    while let Some(row) = rows.next()? {
                                        let cand_id: String = row.get(0)?;
                                        let cand_kind: String = row.get(1)?;
                                        let cand_created_at: i64 = row.get(2)?;
                                        let cand_content: String = row.get(3)?;
                                        let meta_ui: String = row.get(4)?;
                                        let local_ui: String = row.get(5)?;
                                        let delta_ms =
                                            u.created_at.saturating_sub(cand_created_at);
                                        if !(0..=CONTEXT_ASSISTANT_FALLBACK_WINDOW_MS)
                                            .contains(&delta_ms)
                                        {
                                            break;
                                        }
                                        if meta_ui == "pruned" || local_ui == "pruned" {
                                            continue;
                                        }
                                        if cand_kind == NodeKind::TurnUser.as_str() {
                                            if snapshot
                                                .readable_node_at(&cand_id, effective_until)
                                                .is_some()
                                                && u.created_at.abs_diff(cand_created_at)
                                                    <= SESSION_TURN_DEDUP_WINDOW_MS
                                                && !u_norm.is_empty()
                                                && normalize_dedup_content(&cand_content) == u_norm
                                            {
                                                continue;
                                            }
                                            break;
                                        }
                                        if cand_kind == NodeKind::TurnAssistant.as_str() {
                                            if let Some(meta) = snapshot
                                                .readable_node_at(&cand_id, effective_until)
                                            {
                                                if meta.kind == NodeKind::TurnAssistant
                                                    && since.is_none_or(|s| meta.created_at >= s)
                                                {
                                                    found = Some(cand_id);
                                                }
                                            }
                                            break;
                                        }
                                    }
                                    found
                                }
                            } else {
                                None
                            };
                            if let Some(asst_id) = chosen_prev {
                                if seen_candidate_ids.insert(asst_id.clone()) {
                                    candidate_asst_ids.push(asst_id);
                                }
                            }
                        }

                        // Immediately following LLM reply answering `u`:
                        let next_reply_src: Option<String> = next_reply_stmt
                            .query_row(params![u.id, effective_until], |r| r.get(0))
                            .optional()?;
                        let chosen_next = if let Some(src_id) = next_reply_src {
                            snapshot
                                .readable_node_at(&src_id, effective_until)
                                .filter(|meta| {
                                    meta.kind == NodeKind::TurnAssistant
                                        && since.is_none_or(|s| meta.created_at >= s)
                                })
                                .map(|_| src_id)
                        } else if let (Some(ref sid), Some(u_rowid)) = (&u_session, u_rowid) {
                            if exclude_for_ctx.as_deref() == Some(sid.as_str()) {
                                None
                            } else {
                                let mut found = None;
                                let mut rows = next_stmt.query(params![
                                    u.id,
                                    sid,
                                    u_modality,
                                    effective_until,
                                    u.created_at,
                                    u_rowid,
                                ])?;
                                while let Some(row) = rows.next()? {
                                    let cand_id: String = row.get(0)?;
                                    let cand_kind: String = row.get(1)?;
                                    let cand_created_at: i64 = row.get(2)?;
                                    let cand_content: String = row.get(3)?;
                                    let meta_ui: String = row.get(4)?;
                                    let local_ui: String = row.get(5)?;
                                    let delta_ms = cand_created_at.saturating_sub(u.created_at);
                                    if !(0..=CONTEXT_ASSISTANT_FALLBACK_WINDOW_MS)
                                        .contains(&delta_ms)
                                    {
                                        break;
                                    }
                                    if meta_ui == "pruned" || local_ui == "pruned" {
                                        continue;
                                    }
                                    if cand_kind == NodeKind::TurnUser.as_str() {
                                        if snapshot
                                            .readable_node_at(&cand_id, effective_until)
                                            .is_some()
                                            && cand_created_at.abs_diff(u.created_at)
                                                <= SESSION_TURN_DEDUP_WINDOW_MS
                                            && !u_norm.is_empty()
                                            && normalize_dedup_content(&cand_content) == u_norm
                                        {
                                            continue;
                                        }
                                        break;
                                    }
                                    if cand_kind == NodeKind::TurnAssistant.as_str() {
                                        if let Some(meta) =
                                            snapshot.readable_node_at(&cand_id, effective_until)
                                        {
                                            if meta.kind == NodeKind::TurnAssistant
                                                && since.is_none_or(|s| meta.created_at >= s)
                                            {
                                                found = Some(cand_id);
                                            }
                                        }
                                        break;
                                    }
                                }
                                found
                            }
                        } else {
                            None
                        };
                        if let Some(asst_id) = chosen_next {
                            if seen_candidate_ids.insert(asst_id.clone()) {
                                candidate_asst_ids.push(asst_id);
                            }
                        }
                    }

                    if candidate_asst_ids.is_empty() {
                        return Ok(Vec::new());
                    }
                    let hydrated =
                        hydrate_readable_nodes_by_ids_in_conn(conn, &candidate_asst_ids)?;
                    let mut out = Vec::with_capacity(candidate_asst_ids.len());
                    for asst_id in candidate_asst_ids {
                        let Some(asst_node) = hydrated.get(&asst_id) else {
                            continue;
                        };
                        if asst_node.kind != NodeKind::TurnAssistant
                            || asst_node.created_at > effective_until
                            || since.is_some_and(|s| asst_node.created_at < s)
                        {
                            continue;
                        }
                        let asst_meta = serde_json::from_str::<Value>(&asst_node.meta_json).ok();
                        if let Some(ref ex_sid) = exclude_for_ctx {
                            if extract_node_session_id(asst_meta.as_ref()).as_deref()
                                == Some(ex_sid.as_str())
                            {
                                continue;
                            }
                        }
                        if let Some(ref want_role) = prov_for_ctx {
                            let asst_local =
                                serde_json::from_str::<Value>(&asst_node.local_meta_json).ok();
                            if resolve_node_provenance_role(
                                asst_node.author_role,
                                asst_meta.as_ref(),
                                asst_local.as_ref(),
                            ) != *want_role
                            {
                                continue;
                            }
                        }
                        out.push(asst_node.clone());
                    }
                    Ok(out)
                })?;

                for node in context_neighbors {
                    if !included_ids.insert(node.id.clone()) {
                        continue;
                    }
                    if dedup && !dedup_tracker.accept_node(&node) {
                        continue;
                    }
                    items.push(TimelineItem::from_node(node, 0.0, true));
                    neighbor_count += 1;
                    added_context_nodes = true;
                }
            }
        }

        // For primary matched `TurnAssistant` turns not already paired by a stance arrow, attach
        // up to 1 immediately following reacting `TurnUser` connected via explicit `causal.replies_to`.
        if expand_n >= 1
            && allow_turn_user
            && provenance_role.as_deref().is_none_or(|r| r == "human")
            && !primary_turn_assistants.is_empty()
        {
            let paired_asst_ids: BTreeSet<&str> = items
                .iter()
                .filter(|item| {
                    item.kind == NodeKind::TurnAssistant
                        && (item.human_stance.is_some() || item.tentative_stance.is_some())
                })
                .map(|item| item.id.as_str())
                .collect();
            let unpaired_assts: Vec<String> = primary_turn_assistants
                .into_iter()
                .filter(|a| !paired_asst_ids.contains(a.id.as_str()))
                .map(|a| a.id)
                .collect();
            if !unpaired_assts.is_empty() {
                let snapshot = match cached_snapshot.as_ref() {
                    Some(snap) => Arc::clone(snap),
                    None => {
                        let s = self.topology_snapshot()?;
                        cached_snapshot = Some(Arc::clone(&s));
                        s
                    }
                };
                let since = request.since;
                let exclude_for_ctx = exclude_session_id.clone();
                let query_lower_for_ctx = query_lower.clone();
                let reacting_users: Vec<Node> = self.read_only(move |conn| {
                    let mut stmt = conn.prepare(
                        "SELECT a.source_id \
                         FROM arrows a \
                         JOIN nodes n ON n.id = a.source_id \
                         WHERE a.target_id = ?1 \
                           AND a.role = 'causal' \
                           AND a.type = 'replies_to' \
                           AND a.status <> 'pruned' \
                           AND a.valid_from <= ?2 \
                           AND a.created_at <= ?2 \
                           AND (a.valid_until IS NULL OR a.valid_until > ?2) \
                           AND n.kind = 'turn_user' \
                           AND n.author_role = 'human' \
                         ORDER BY a.valid_from ASC, a.created_at ASC, a.id ASC \
                         LIMIT 1",
                    )?;
                    let mut cand_ids: Vec<String> = Vec::new();
                    let mut seen: BTreeSet<String> = BTreeSet::new();
                    for aid in &unpaired_assts {
                        if let Some(uid) = stmt
                            .query_row(params![aid, effective_until], |r| r.get::<_, String>(0))
                            .optional()?
                        {
                            if snapshot
                                .readable_node_at(&uid, effective_until)
                                .is_some_and(|meta| {
                                    meta.kind == NodeKind::TurnUser
                                        && meta.author_role == AuthorRole::Human
                                        && since.is_none_or(|s| meta.created_at >= s)
                                })
                                && seen.insert(uid.clone())
                            {
                                cand_ids.push(uid);
                            }
                        }
                    }
                    if cand_ids.is_empty() {
                        return Ok(Vec::new());
                    }
                    let hydrated = hydrate_readable_nodes_by_ids_in_conn(conn, &cand_ids)?;
                    let mut out = Vec::new();
                    for uid in cand_ids {
                        let Some(unode) = hydrated.get(&uid) else {
                            continue;
                        };
                        if is_self_echo(unode, &query_lower_for_ctx, effective_until) {
                            continue;
                        }
                        if let Some(ref ex_sid) = exclude_for_ctx {
                            let u_meta = serde_json::from_str::<Value>(&unode.meta_json).ok();
                            if extract_node_session_id(u_meta.as_ref()).as_deref()
                                == Some(ex_sid.as_str())
                            {
                                continue;
                            }
                        }
                        out.push(unode.clone());
                    }
                    Ok(out)
                })?;
                for node in reacting_users {
                    if !included_ids.insert(node.id.clone()) {
                        continue;
                    }
                    if dedup && !dedup_tracker.accept_node(&node) {
                        continue;
                    }
                    items.push(TimelineItem::from_node(node, 0.0, true));
                    neighbor_count += 1;
                    added_context_nodes = true;
                }
            }
        }

        // Annotate any newly expanded dialogue-context pairs that share an active canon or
        // high-confidence proposed stance arrow (without adding extra nodes).
        if added_context_nodes && allow_turn_user && allow_turn_assistant {
            let snapshot = match cached_snapshot {
                Some(snap) => snap,
                None => self.topology_snapshot()?,
            };
            let all_turn_ids: Vec<String> = items
                .iter()
                .filter(|it| matches!(it.kind, NodeKind::TurnUser | NodeKind::TurnAssistant))
                .map(|it| it.id.clone())
                .collect();
            let all_set: BTreeSet<String> = all_turn_ids.iter().cloned().collect();
            type FinalStanceMaps = (
                BTreeMap<String, (&'static str, String)>,
                BTreeMap<String, (&'static str, String, f64, Option<String>)>,
            );
            let (final_canon, final_tent): FinalStanceMaps = self.read_only(move |conn| {
                let mut c_map: BTreeMap<String, (&'static str, String)> = BTreeMap::new();
                let mut t_map: BTreeMap<String, (&'static str, String, f64, Option<String>)> =
                    BTreeMap::new();
                for edge in query_active_human_preference_edges_in_conn(
                    conn,
                    &all_turn_ids,
                    effective_until,
                )? {
                    if all_set.contains(&edge.user_node_id)
                        && all_set.contains(&edge.assistant_node_id)
                        && snapshot
                            .readable_node_at(&edge.user_node_id, effective_until)
                            .is_some()
                        && snapshot
                            .readable_node_at(&edge.assistant_node_id, effective_until)
                            .is_some()
                    {
                        c_map
                            .entry(edge.user_node_id.clone())
                            .or_insert_with(|| (edge.stance, edge.assistant_node_id.clone()));
                        c_map
                            .entry(edge.assistant_node_id.clone())
                            .or_insert_with(|| (edge.stance, edge.user_node_id.clone()));
                    }
                }
                for edge in query_active_proposed_stance_edges_in_conn(
                    conn,
                    &all_turn_ids,
                    effective_until,
                    super::posture::HIGH_CONF_STANCE_THRESHOLD,
                    true,
                )? {
                    if all_set.contains(&edge.user_node_id)
                        && all_set.contains(&edge.assistant_node_id)
                        && snapshot
                            .readable_node_at(&edge.user_node_id, effective_until)
                            .is_some()
                        && snapshot
                            .readable_node_at(&edge.assistant_node_id, effective_until)
                            .is_some()
                    {
                        if !c_map.contains_key(&edge.user_node_id) {
                            t_map.entry(edge.user_node_id.clone()).or_insert_with(|| {
                                (
                                    edge.stance,
                                    edge.assistant_node_id.clone(),
                                    edge.confidence,
                                    edge.rationale.clone(),
                                )
                            });
                        }
                        if !c_map.contains_key(&edge.assistant_node_id) {
                            t_map
                                .entry(edge.assistant_node_id.clone())
                                .or_insert_with(|| {
                                    (
                                        edge.stance,
                                        edge.user_node_id.clone(),
                                        edge.confidence,
                                        edge.rationale.clone(),
                                    )
                                });
                        }
                    }
                }
                Ok((c_map, t_map))
            })?;
            for item in &mut items {
                if item.human_stance.is_none() {
                    if let Some((stance, peer_id)) = final_canon.get(&item.id) {
                        item.human_stance = Some((*stance).to_owned());
                        item.stance_peer_id = Some(peer_id.clone());
                        item.tentative_stance = None;
                        item.tentative_stance_peer_id = None;
                        item.tentative_stance_confidence = None;
                        item.tentative_stance_rationale = None;
                    } else if item.tentative_stance.is_none() {
                        if let Some((stance, peer_id, conf, rat)) = final_tent.get(&item.id) {
                            item.tentative_stance = Some((*stance).to_owned());
                            item.tentative_stance_peer_id = Some(peer_id.clone());
                            item.tentative_stance_confidence = Some(*conf);
                            item.tentative_stance_rationale = rat.clone();
                        }
                    }
                }
            }
        }

        items.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });

        Ok(TimelineQueryResult {
            query: query_text,
            abstained: items.is_empty(),
            items,
            primary_count,
            neighbor_count,
            since: request.since,
            until: effective_until,
            min_score,
            limit,
            expand_session_neighbors: expand_n,
        })
    }

    /// Bi-temporal personalized PageRank traversal over `Arc<TopologySnapshot>` with topological lenses.
    pub fn walk_arrows(&self, request: WalkArrowsRequest) -> Result<WalkArrowsResult, StoreError> {
        self.walk_arrows_in_slice(request, None, false)
    }

    /// Bi-temporal personalized PageRank traversal scoped to `"solo"`, `"project:<slug>"`, or `"all"`.
    pub fn walk_arrows_in_slice(
        &self,
        request: WalkArrowsRequest,
        slice_id: Option<&str>,
        include_human_prompts: bool,
    ) -> Result<WalkArrowsResult, StoreError> {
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

        let slice_scope = super::project::SliceScope::parse(slice_id)?;
        let snapshot = self.topology_snapshot()?;
        let visible_ids: HashSet<&str> = snapshot
            .nodes
            .iter()
            .filter(|n| {
                n.readable
                    && n.created_at <= as_of
                    && n.matches_slice(&slice_scope, include_human_prompts)
            })
            .map(|n| n.id.as_str())
            .collect();

        let mut seen: HashSet<&str> = HashSet::new();
        let mut seeds = Vec::new();
        let mut seed_set: HashSet<&str> = HashSet::new();
        let mut dropped_seeds = 0usize;
        for seed in &request.seed_ids {
            if !seen.insert(seed.as_str()) {
                continue;
            }
            if visible_ids.contains(seed.as_str()) {
                seeds.push(seed.clone());
                seed_set.insert(seed.as_str());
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

        let visible_arrow_ids = visible_arrow_ids_borrowed(&time_valid_arrows, &visible_ids);

        let filtered_arrows: Vec<&CompactArrowMeta> = time_valid_arrows
            .into_iter()
            .filter(|arrow| {
                if !visible_arrow_ids.contains(arrow.id.as_str()) {
                    return false;
                }
                if super::memome::is_crawler_anchor_type(&arrow.arrow_type) {
                    return false;
                }
                if !include_snapshots_and_tools {
                    for ep in [arrow.source_id.as_str(), arrow.target_id.as_str()] {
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
        let mut meme_ghost_totals: HashMap<&str, i64> = HashMap::new();
        let mut meme_distinct_sources: HashMap<&str, usize> = HashMap::new();
        let mut incoming_support_targets: HashSet<&str> = HashSet::new();
        let mut incoming_load_targets: HashSet<&str> = HashSet::new();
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

        let edges: Vec<SignedPprEdgeRef<'_>> = filtered_arrows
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
                SignedPprEdgeRef {
                    source: arrow.source_id.as_str(),
                    target: arrow.target_id.as_str(),
                    weight: (arrow.weight * mult * idf_factor).max(1e-6),
                    stance,
                }
            })
            .collect();

        let result = ppr_with_stance_borrowed(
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

        let target_ids: HashSet<&str> = result.items.iter().map(|e| e.id.as_str()).collect();
        let paths = shortest_paths_for_targets(&seeds, &filtered_arrows, &target_ids);

        let mut winner_node_ids = Vec::with_capacity(result.items.len());
        let mut used_arrow_ids = BTreeSet::new();
        let mut unbacked_claims = Vec::new();
        for entry in &result.items {
            let Some(meta) = snapshot.readable_node_at(&entry.id, as_of) else {
                continue;
            };
            if !include_snapshots_and_tools
                && !seed_set.contains(entry.id.as_str())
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
/// Transitive arrow-visibility fixed-point over borrowed `&str` slices (zero String clones).
fn visible_arrow_ids_borrowed<'a>(
    arrows: &[&'a CompactArrowMeta],
    visible_node_ids: &HashSet<&str>,
) -> HashSet<&'a str> {
    let mut alive: HashSet<&'a str> = HashSet::with_capacity(arrows.len());
    let mut active: Vec<(&'a str, &'a str, &'a str)> = Vec::with_capacity(arrows.len());
    for a in arrows {
        let id = a.id.as_str();
        let src = a.source_id.as_str();
        let dst = a.target_id.as_str();
        if id != src && id != dst && alive.insert(id) {
            active.push((id, src, dst));
        }
    }
    loop {
        let before = active.len();
        active.retain(|&(id, src, dst)| {
            let keep = (visible_node_ids.contains(src) || alive.contains(src))
                && (visible_node_ids.contains(dst) || alive.contains(dst));
            if !keep {
                alive.remove(id);
            }
            keep
        });
        if active.len() == before {
            break;
        }
    }
    alive
}

pub(crate) fn visible_arrow_ids_set(
    arrows: &[(String, String, String)],
    visible_node_ids: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut alive: HashSet<&str> = HashSet::with_capacity(arrows.len());
    let mut active: Vec<(&str, &str, &str)> = Vec::with_capacity(arrows.len());
    for (id, src, dst) in arrows {
        if id != src && id != dst && alive.insert(id.as_str()) {
            active.push((id.as_str(), src.as_str(), dst.as_str()));
        }
    }
    loop {
        let before = active.len();
        active.retain(|&(id, src, dst)| {
            let keep = (visible_node_ids.contains(src) || alive.contains(src))
                && (visible_node_ids.contains(dst) || alive.contains(dst));
            if !keep {
                alive.remove(id);
            }
            keep
        });
        if active.len() == before {
            break;
        }
    }
    alive.into_iter().map(str::to_owned).collect()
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

type PathEntry = (Vec<String>, Vec<String>);

/// Deterministic shortest paths from `seeds` to `target_ids` using parent-pointer BFS with early
/// termination and zero full-path cloning over non-winning nodes.
fn shortest_paths_for_targets(
    seeds: &[String],
    arrows: &[&CompactArrowMeta],
    target_ids: &HashSet<&str>,
) -> HashMap<String, PathEntry> {
    if target_ids.is_empty() {
        return HashMap::new();
    }
    let mut adjacency: HashMap<&str, Vec<(&str, &str)>> = HashMap::new();
    for arrow in arrows {
        let src = arrow.source_id.as_str();
        let dst = arrow.target_id.as_str();
        let aid = arrow.id.as_str();
        adjacency.entry(src).or_default().push((dst, aid));
        adjacency.entry(dst).or_default().push((src, aid));
    }

    let mut parent: HashMap<&str, Option<(&str, &str)>> = HashMap::new();
    let mut queue: VecDeque<&str> = VecDeque::with_capacity(seeds.len());
    let mut remaining = target_ids.len();
    for seed in seeds {
        let s = seed.as_str();
        if parent.insert(s, None).is_none() {
            if target_ids.contains(s) {
                remaining = remaining.saturating_sub(1);
            }
            queue.push_back(s);
        }
    }

    while remaining > 0 {
        let Some(node) = queue.pop_front() else {
            break;
        };
        if let Some(neighbours) = adjacency.get_mut(node) {
            if neighbours.len() > 1 {
                neighbours.sort_unstable_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));
                neighbours.dedup();
            }
            for &(next, arrow_id) in neighbours.iter() {
                if parent.contains_key(next) {
                    continue;
                }
                parent.insert(next, Some((node, arrow_id)));
                if target_ids.contains(next) {
                    remaining = remaining.saturating_sub(1);
                    if remaining == 0 {
                        break;
                    }
                }
                queue.push_back(next);
            }
        }
    }

    let mut paths: HashMap<String, PathEntry> = HashMap::with_capacity(target_ids.len());
    for &target in target_ids {
        if !parent.contains_key(target) {
            continue;
        }
        let mut node_rev: Vec<&str> = vec![target];
        let mut arrow_rev: Vec<&str> = Vec::new();
        let mut cur = target;
        while let Some(Some((prev, aid))) = parent.get(cur).copied() {
            arrow_rev.push(aid);
            node_rev.push(prev);
            cur = prev;
        }
        node_rev.reverse();
        arrow_rev.reverse();
        paths.insert(
            target.to_owned(),
            (
                node_rev.into_iter().map(str::to_owned).collect(),
                arrow_rev.into_iter().map(str::to_owned).collect(),
            ),
        );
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
