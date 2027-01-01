//! Non-Destructive Epistemic Briefs (`get_topic_brief`, `SPEC.md` §5.3 & §10.2 Tool #12, `WP-U4`).
//!
//! Folds a topic neighborhood in one read-only `ReaderPool` pass into a witness-cited structured
//! brief (`live_canon`, `open_tensions`, `peer_fault_lines`, `negative_space_signals`,
//! `pivot_trail`, `voice_and_posture`, plus a `subgraph_watermark`-gated `compilation.distills`
//! cache)—providing O(1) agent context efficiency with zero destructive overwrites of human canon.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::StoreError;

use super::mcp_tools::{McpToolError, SuperpositionRequest};
use super::model::{ArrowRole, ArrowStatus, ArrowType, AuthorRole, Node, NodeKind};
use super::posture::{normalize_optional_model_id, ModelAiPosture, HIGH_CONF_STANCE_THRESHOLD};
use super::retrieval::{
    compute_rocchio_vector_in_conn, extract_node_turn_index, hydrate_readable_nodes_by_ids_in_conn,
    normalize_dedup_content, query_active_human_preference_edges_in_conn,
    query_active_proposed_stance_edges_in_conn, rocchio_expand_semantic_candidates_in_conn,
    ActivePreferenceEdge, ActiveProposedStanceEdge, BroadcastDedupTracker,
    SearchFieldExtendedRequest, TopologyLens, TopologySnapshot, WalkArrowsRequest,
    SESSION_TURN_DEDUP_WINDOW_MS,
};
use super::signing::canonicalize_jcs;
use super::{now_ms, row_to_node, Vault, NODE_COLUMNS};

/// Input to `get_topic_brief` (`SPEC.md` §5.3, §10.2 Tool #12).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopicBriefRequest {
    pub query: String,
    #[serde(default)]
    pub slice_id: Option<String>,
    #[serde(default)]
    pub peer_slice_id: Option<String>,
    #[serde(default)]
    pub lens: Option<TopologyLens>,
    #[serde(default)]
    pub as_of: Option<i64>,
    #[serde(default)]
    pub max_canon: Option<usize>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub exclude_session_id: Option<String>,
}

/// Optional watermark-validated `compilation.distills` summary node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedDistillation {
    pub node_id: String,
    pub author_role: AuthorRole,
    pub content: String,
    pub subgraph_watermark: String,
    pub created_at: i64,
}

/// One concise hydrated ancestor entry in [`BriefCanonItem::superseded_lineage`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefSupersededItem {
    pub node_id: String,
    pub content: String,
    pub created_at: i64,
}

/// One active canon claim in [`TopicBrief::live_canon`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BriefCanonItem {
    pub node_id: String,
    pub kind: NodeKind,
    pub author_role: AuthorRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_label: Option<String>,
    #[serde(default)]
    pub traced: bool,
    pub parent_id: Option<String>,
    pub content: String,
    pub score: f64,
    pub superseded_ancestors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub superseded_lineage: Vec<BriefSupersededItem>,
    pub created_at: i64,
}

/// One typed argumentative or diachronic relation incident on a [`BriefMemeItem`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefMemeRelation {
    pub direction: String,
    pub relation: String,
    pub peer_meme_id: String,
    pub peer_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

/// One unresolved `associative.contradicts` pair in [`TopicBrief::open_tensions`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefTensionItem {
    pub arrow_id: String,
    pub source_id: String,
    pub target_id: String,
    pub source_excerpt: String,
    pub target_excerpt: String,
    pub status: ArrowStatus,
    pub rationale: Option<String>,
}

/// One active `#meme` or `motif` hub (with optional structural `formula`, plain-English
/// `definition`, verbatim `quote_glosses`, and linked `equivalent_memes`) in
/// [`TopicBrief::active_memes`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefMemeItem {
    pub meme_id: String,
    pub kind: NodeKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formula: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    #[serde(default)]
    pub grounding: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quote_glosses: Vec<super::protocol::MemeQuoteGloss>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub equivalent_memes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub argument_relations: Vec<BriefMemeRelation>,
    pub canon_hits: i64,
    pub ghost_hits: i64,
}

/// One high-`ghost_hits` `#meme` or `motif` anchor in [`BriefNegativeSpace`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefGhostMeme {
    pub meme_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formula: Option<String>,
    pub ghost_hits: i64,
    pub canon_hits: i64,
}

/// One harvested preference contrast in [`BriefNegativeSpace`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BriefDpoContrast {
    pub pair_id: String,
    pub subject_id: String,
    pub signal_source: String,
    pub preferred_text: String,
    pub rejected_text: String,
    pub weight: f64,
}

/// Negative-space signals intersecting the topic neighborhood.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BriefNegativeSpace {
    pub ghost_memes: Vec<BriefGhostMeme>,
    pub dpo_contrasts: Vec<BriefDpoContrast>,
}

/// One `associative.supersedes` pivot step in [`TopicBrief::pivot_trail`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefPivotItem {
    pub arrow_id: String,
    pub newer_node_id: String,
    pub superseded_node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_excerpt: Option<String>,
    pub valid_from: i64,
    pub gloss_summary: Option<String>,
}

/// Pinned voice rules and per-model posture constraints for the calling agent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BriefVoiceAndPosture {
    pub taste_watermark: Option<String>,
    pub pinned_rules: Vec<String>,
    pub model_posture: Option<ModelAiPosture>,
}

/// One provenance-separated readable `bot` or `unverified` synthesis/project `Block` node
/// excluded from verified human `live_canon`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BriefSynthesisItem {
    pub node_id: String,
    pub kind: NodeKind,
    pub author_role: AuthorRole,
    pub provenance_role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    pub excerpt: String,
    pub score: f64,
    pub created_at: i64,
}

/// One human-signed `preference.prefers` / `preference.rejects` / `associative.stet:refines`
/// decision pairing a human `TurnUser` reaction with a `TurnAssistant` proposal in
/// [`TopicBrief::human_decisions`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HumanDecisionEntry {
    /// `"endorsed"` (`preference.prefers`), `"rejected"` (`preference.rejects`), or `"refined"` (`associative.stet:refines`).
    pub stance: String,
    pub user_node_id: String,
    pub user_trigger: String,
    pub assistant_node_id: String,
    pub assistant_excerpt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub created_at: i64,
    pub date_iso: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub score: f64,
}

/// One high-confidence (`>= 0.80`) bot-`proposed` conversational stance (`preference.prefers`,
/// `preference.rejects`, or `associative.stet:refines`) pairing a human `TurnUser` reaction with
/// a `TurnAssistant` proposal in [`TopicBrief::tentative_decisions`] (kept strictly separate from
/// canon [`TopicBrief::human_decisions`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TentativeDecisionEntry {
    /// `"endorsed"` (`preference.prefers`), `"rejected"` (`preference.rejects`), or `"refined"` (`associative.stet:refines`).
    pub stance: String,
    pub arrow_id: String,
    /// Always `"proposed"` — never auto-promoted to human `canon`.
    pub status: String,
    pub confidence: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_model: Option<String>,
    pub user_node_id: String,
    pub user_trigger: String,
    pub assistant_node_id: String,
    pub assistant_excerpt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub created_at: i64,
    pub date_iso: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub score: f64,
}

/// Structured, witness-cited epistemic brief (`SPEC.md` §5.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TopicBrief {
    pub query: String,
    pub abstained: bool,
    pub slice_id: String,
    pub peer_slice_id: Option<String>,
    pub lens: String,
    pub as_of: i64,
    pub subgraph_watermark: String,
    pub cached_distillation: Option<CachedDistillation>,
    pub live_canon: Vec<BriefCanonItem>,
    /// Provenance-separated readable `bot` / `unverified` synthesis or project `Block` nodes
    /// excluded from verified human `live_canon`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub working_syntheses: Vec<BriefSynthesisItem>,
    #[serde(default)]
    pub active_memes: Vec<BriefMemeItem>,
    pub open_tensions: Vec<BriefTensionItem>,
    pub peer_fault_lines: Vec<Value>,
    pub unbacked_claims: Vec<String>,
    pub negative_space_signals: BriefNegativeSpace,
    pub pivot_trail: Vec<BriefPivotItem>,
    /// Active `proposed` `supersedes` arrows touching the topic neighborhood (kept strictly
    /// separate from canon `pivot_trail`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tentative_pivots: Vec<BriefPivotItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chronology_findings: Vec<super::routing::ChronologyFinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompt_quotes: Vec<super::credo_prompts::PromptQuoteHit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub human_decisions: Vec<HumanDecisionEntry>,
    /// High-confidence (`>= 0.80`) bot-`proposed` conversational rejections and refinements
    /// touching the topic neighborhood (kept strictly separate from canon `human_decisions`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tentative_decisions: Vec<TentativeDecisionEntry>,
    /// Unread/surfaced salient crawler findings anchored to nodes/memes in this topic region.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subconscious_inbox: Vec<super::memome::RegionInboxItem>,
    pub voice_and_posture: BriefVoiceAndPosture,
}

const SELF_ECHO_WINDOW_MS: u64 = 15_000;

const BRIEF_QUERY_STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "been", "being", "by", "can", "could", "did", "do",
    "does", "for", "from", "had", "has", "have", "how", "in", "into", "is", "it", "its", "may",
    "might", "more", "most", "must", "no", "not", "of", "on", "or", "our", "out", "over", "shall",
    "should", "so", "some", "such", "than", "that", "the", "their", "them", "then", "there",
    "these", "they", "this", "those", "through", "to", "too", "under", "up", "very", "was", "we",
    "were", "what", "when", "where", "which", "while", "who", "why", "will", "with", "would",
    "your",
];

fn normalize_brief_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn brief_lexical_query_terms(query: &str) -> Vec<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut terms: Vec<String> = trimmed
        .split(|c: char| !c.is_alphanumeric())
        .map(|s| s.trim().to_lowercase())
        .filter(|s| s.chars().count() >= 2)
        .collect();
    if terms
        .iter()
        .any(|t| BRIEF_QUERY_STOPWORDS.binary_search(&t.as_str()).is_err())
    {
        terms.retain(|t| BRIEF_QUERY_STOPWORDS.binary_search(&t.as_str()).is_err());
    }
    terms.sort();
    terms.dedup();
    if terms.is_empty() {
        terms.push(trimmed.to_lowercase());
    }
    terms
}

use super::util::extract_node_session_id_str as extract_node_session_id;

fn extract_node_source_ref(meta_json: &str) -> Option<String> {
    let val: Value = serde_json::from_str(meta_json).ok()?;
    val.get("source_ref")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct PromptQuoteRichness {
    traced: bool,
    has_rich_turn_index: bool,
    source_ref_len: usize,
    has_host: bool,
}

struct PromptQuoteEntry {
    score: f64,
    richness: PromptQuoteRichness,
    hit: super::credo_prompts::PromptQuoteHit,
}

fn prompt_quote_richness(
    node: &Node,
    hit: &super::credo_prompts::PromptQuoteHit,
) -> PromptQuoteRichness {
    let meta = serde_json::from_str::<Value>(&node.meta_json).ok();
    let local_meta = serde_json::from_str::<Value>(&node.local_meta_json).ok();
    let has_rich_turn_index =
        extract_node_turn_index(meta.as_ref(), local_meta.as_ref()).is_some_and(|v| v > 0);
    let source_ref_len = meta
        .as_ref()
        .and_then(|v| v.get("source_ref").and_then(Value::as_str))
        .map(str::len)
        .unwrap_or(0);
    PromptQuoteRichness {
        traced: hit.traced,
        has_rich_turn_index,
        source_ref_len,
        has_host: hit.host.is_some(),
    }
}

fn build_prompt_quote_hit(conn: &Connection, node: &Node) -> super::credo_prompts::PromptQuoteHit {
    let prov = super::routing::resolve_block_provenance_in_conn(conn, node, None);
    let meta_val = serde_json::from_str::<Value>(&node.meta_json).ok();
    let host = meta_val
        .as_ref()
        .and_then(|v| v.get("host").and_then(Value::as_str))
        .map(ToOwned::to_owned);
    let session_id = extract_node_session_id(&node.meta_json);
    super::credo_prompts::PromptQuoteHit {
        node_id: node.id.clone(),
        content: node.content.clone(),
        created_at: node.created_at,
        date_iso: super::routing::format_epoch_ms_iso_date(node.created_at),
        host,
        session_id,
        author_label: prov.author_label,
        traced: prov.traced,
    }
}

fn is_self_echo_turn(
    node: &Node,
    query: &str,
    as_of: i64,
    exclude_session_id: Option<&str>,
) -> bool {
    if node.kind != NodeKind::TurnUser {
        return false;
    }
    if exclude_session_id
        .is_some_and(|ex_sid| extract_node_session_id(&node.meta_json).as_deref() == Some(ex_sid))
    {
        return true;
    }
    if as_of.abs_diff(node.created_at) <= SELF_ECHO_WINDOW_MS {
        let norm_q = normalize_brief_text(query);
        if !norm_q.is_empty() && normalize_brief_text(&node.content) == norm_q {
            return true;
        }
    }
    false
}

fn excerpt(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let head: String = trimmed.chars().take(max_chars).collect();
    format!("{head}…")
}

fn trim_excerpt_max_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if max_chars == 0 {
        return String::new();
    }
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let head: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{head}…")
}

/// Walk active `supersedes` pointers (`old -> newer`) deterministically without looping on cycles.
fn resolve_terminal_successor(
    start_id: &str,
    replaced_by: &BTreeMap<String, String>,
) -> (String, Vec<String>) {
    let mut cur = start_id.to_owned();
    let mut ancestors = Vec::new();
    let mut visited = BTreeSet::new();
    visited.insert(cur.clone());
    while let Some(newer) = replaced_by.get(&cur) {
        if !visited.insert(newer.clone()) {
            break;
        }
        ancestors.push(cur);
        cur = newer.clone();
    }
    (cur, ancestors)
}

const MAX_SUPERSEDES_WALK_DEPTH: usize = 16;

type SupersedesTargetEntry = (String, i64, String);
type PivotEdgeTuple = (i64, String, String, String);

/// Walk `supersedes` pointers backward from `terminal_id` (`newer -> older`) via cycle-safe
/// depth-bounded BFS so direct hits on terminal node `C` in `A <- B <- C` collect ALL transitive
/// readable ancestors `[B, A]` and pivots `C -> B`, `B -> A`.
fn collect_superseded_ancestors_bfs(
    terminal_id: &str,
    supersedes_targets: &BTreeMap<String, Vec<SupersedesTargetEntry>>,
) -> (Vec<String>, Vec<PivotEdgeTuple>) {
    let mut ancestors: Vec<String> = Vec::new();
    let mut pivots: Vec<PivotEdgeTuple> = Vec::new();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    visited.insert(terminal_id.to_owned());
    queue.push_back((terminal_id.to_owned(), 0));
    while let Some((cur, depth)) = queue.pop_front() {
        if depth >= MAX_SUPERSEDES_WALK_DEPTH {
            continue;
        }
        if let Some(children) = supersedes_targets.get(&cur) {
            for (old_id, vf, aid) in children {
                pivots.push((*vf, aid.clone(), cur.clone(), old_id.clone()));
                if visited.insert(old_id.clone()) {
                    ancestors.push(old_id.clone());
                    queue.push_back((old_id.clone(), depth + 1));
                }
            }
        }
    }
    (ancestors, pivots)
}

fn load_voice_and_posture_in_conn(
    conn: &Connection,
    model: Option<&str>,
) -> Result<BriefVoiceAndPosture, StoreError> {
    let has_rules: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'taste_rules'",
        [],
        |r| r.get(0),
    )?;
    let pinned_rules = if has_rules > 0 {
        let mut stmt = conn.prepare(
            "SELECT polarity, instruction FROM taste_rules \
             WHERE active = 1 AND scope = 'global' ORDER BY created_at, rule_id LIMIT 24",
        )?;
        let rows = stmt.query_map([], |r| {
            let pol: String = r.get(0)?;
            let instr: String = r.get(1)?;
            Ok(format!("[{pol}] {instr}"))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };

    let has_snaps: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'taste_snapshots'",
        [],
        |r| r.get(0),
    )?;
    let taste_watermark = if has_snaps > 0 {
        conn.query_row(
            "SELECT corpus_watermark FROM taste_snapshots \
             WHERE scope = 'global' ORDER BY created_at DESC LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    } else {
        None
    };

    let model_posture = if let Some(m) = model {
        let eff = super::posture::resolve_effective_model_policy_in(
            conn,
            crate::lineage::ActiveProfile::Revising,
            m,
        )?;
        eff.empirical_posture
    } else {
        None
    };

    Ok(BriefVoiceAndPosture {
        taste_watermark,
        pinned_rules,
        model_posture,
    })
}

fn hydrate_nodes_map(
    conn: &Connection,
    ids: &BTreeSet<String>,
) -> Result<BTreeMap<String, Node>, StoreError> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let placeholders = (1..=ids.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("SELECT {NODE_COLUMNS} FROM nodes WHERE id IN ({placeholders})");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(ids.iter()), row_to_node)?;
    let mut out = BTreeMap::new();
    for row in rows {
        let node = row?;
        out.insert(node.id.clone(), node);
    }
    Ok(out)
}

pub(crate) fn compute_subgraph_watermark(
    node_ids: &BTreeSet<String>,
    arrow_ids: &BTreeSet<String>,
    taste_watermark: Option<&str>,
) -> String {
    let payload = json!({
        "nodes": node_ids.iter().collect::<Vec<_>>(),
        "arrows": arrow_ids.iter().collect::<Vec<_>>(),
        "taste_watermark": taste_watermark.unwrap_or(""),
    });
    let canonical = canonicalize_jcs(&payload);
    format!("sha256:{}", super::schema::sha256_hex(canonical.as_bytes()))
}

fn find_valid_cached_distillation(
    conn: &Connection,
    anchor_ids: &BTreeSet<String>,
    expected_watermark: &str,
    as_of: i64,
    snapshot: &TopologySnapshot,
) -> Result<Option<CachedDistillation>, StoreError> {
    if anchor_ids.is_empty() {
        return Ok(None);
    }
    let mut candidate_distill_ids: Vec<(String, i64)> = Vec::new();
    for arrow in &snapshot.arrows {
        if arrow.role == ArrowRole::Compilation
            && arrow.arrow_type == ArrowType::Distills
            && arrow.status != ArrowStatus::Pruned
            && arrow.valid_from <= as_of
            && arrow.valid_until.is_none_or(|u| u > as_of)
            && anchor_ids.contains(&arrow.target_id)
        {
            if let Some(src_meta) = snapshot.readable_node_at(&arrow.source_id, as_of) {
                candidate_distill_ids.push((src_meta.id.clone(), arrow.created_at));
            }
        }
    }
    candidate_distill_ids.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    for (nid, _) in candidate_distill_ids {
        let row: Option<(String, String, String, i64)> = conn
            .query_row(
                "SELECT author_role, content, meta_json, created_at FROM nodes WHERE id = ?1",
                params![nid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        if let Some((role_raw, content, meta_json, created_at)) = row {
            if let Ok(meta) = serde_json::from_str::<Value>(&meta_json) {
                if meta.get("subgraph_watermark").and_then(Value::as_str)
                    == Some(expected_watermark)
                {
                    let author_role =
                        AuthorRole::from_stored(&role_raw).map_err(super::stored_err)?;
                    return Ok(Some(CachedDistillation {
                        node_id: nid,
                        author_role,
                        content,
                        subgraph_watermark: expected_watermark.to_owned(),
                        created_at,
                    }));
                }
            }
        }
    }
    Ok(None)
}

impl Vault {
    /// Fold a topic neighborhood in one read-only pass into a witness-cited [`TopicBrief`] (`WP-U4`).
    pub fn get_topic_brief(&self, request: TopicBriefRequest) -> Result<TopicBrief, McpToolError> {
        self.get_topic_brief_with_options(request, false)
    }

    /// Fold a topic neighborhood into a [`TopicBrief`], optionally including repo-tagged Plane 1
    /// human prompts when `slice_id` is `"project:<slug>"`.
    pub fn get_topic_brief_with_options(
        &self,
        request: TopicBriefRequest,
        include_human_prompts: bool,
    ) -> Result<TopicBrief, McpToolError> {
        let query = request.query.trim().to_owned();
        if query.is_empty() || query.chars().count() > 4096 {
            return Err(StoreError::InvalidInput(
                "query must be 1..=4096 non-whitespace characters".into(),
            )
            .into());
        }
        let slice_scope = super::project::SliceScope::parse_mcp(request.slice_id.as_deref())?;
        let slice_id = slice_scope.as_wire();
        let peer_slice_id = request
            .peer_slice_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let max_canon = request.max_canon.unwrap_or(5).clamp(1, 20);
        let lens = request.lens.unwrap_or_default();
        let as_of = request.as_of.unwrap_or_else(now_ms);
        if as_of < 0 {
            return Err(StoreError::InvalidInput("as_of must be >= 0".into()).into());
        }
        let clean_model = normalize_optional_model_id(request.model.as_deref())?;
        let exclude_session_id = request
            .exclude_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        // Validate optional `peer_slice_id` up-front if specified.
        let mut peer_fault_lines: Vec<Value> = Vec::new();
        if let Some(ref peer_slice) = peer_slice_id {
            let sup = self.compute_superposition(SuperpositionRequest {
                slice_a: "solo".into(),
                slice_b: Some(peer_slice.clone()),
                seed_meme: None,
                time_window: None,
            })?;
            if let Ok(sup_val) = serde_json::to_value(&sup) {
                if let Some(fl) = sup_val
                    .get("cross_slice_diff")
                    .and_then(|d| d.get("fault_lines"))
                    .or_else(|| sup_val.get("fault_lines"))
                    .and_then(Value::as_array)
                {
                    peer_fault_lines = fl.iter().take(8).cloned().collect();
                }
            }
        }

        let search = self.search_field_in_slice(
            SearchFieldExtendedRequest {
                query: query.clone(),
                kinds: None,
                as_of: Some(as_of),
                exclude_session_id: exclude_session_id.clone(),
                dedup: Some(true),
                min_score: Some(0.05),
                limit: Some(24),
                ..SearchFieldExtendedRequest::default()
            },
            Some(&slice_id),
            include_human_prompts,
        )?;

        if search.items.is_empty() {
            let m_clone = clean_model.clone();
            let voice = self
                .read_only(move |conn| load_voice_and_posture_in_conn(conn, m_clone.as_deref()))?;
            let wm = compute_subgraph_watermark(
                &BTreeSet::new(),
                &BTreeSet::new(),
                voice.taste_watermark.as_deref(),
            );
            return Ok(TopicBrief {
                query,
                abstained: true,
                slice_id,
                peer_slice_id,
                lens: lens.as_str().to_owned(),
                as_of,
                subgraph_watermark: wm,
                cached_distillation: None,
                live_canon: Vec::new(),
                working_syntheses: Vec::new(),
                active_memes: Vec::new(),
                open_tensions: Vec::new(),
                peer_fault_lines,
                unbacked_claims: Vec::new(),
                negative_space_signals: BriefNegativeSpace::default(),
                pivot_trail: Vec::new(),
                tentative_pivots: Vec::new(),
                chronology_findings: Vec::new(),
                prompt_quotes: Vec::new(),
                human_decisions: Vec::new(),
                tentative_decisions: Vec::new(),
                subconscious_inbox: Vec::new(),
                voice_and_posture: voice,
            });
        }

        let snapshot = self.topology_snapshot()?;

        // Collect all `compilation.distills` source node IDs BEFORE building `non_echo_hits` /
        // `seed_ids` so cached distillation nodes never consume a seed slot, dilute PPR
        // teleportation mass in `walk_arrows`, consume a Rocchio expansion slot, enter
        // `live_canon` / `working_syntheses`, or mutate `subgraph_watermark` when attached or
        // refreshed.
        let distill_source_ids: BTreeSet<String> = snapshot
            .arrows
            .iter()
            .filter(|a| {
                a.role == ArrowRole::Compilation
                    && a.arrow_type == ArrowType::Distills
                    && a.status != ArrowStatus::Pruned
            })
            .map(|a| a.source_id.clone())
            .collect();

        let non_echo_hits: Vec<&super::retrieval::SearchHit> = search
            .items
            .iter()
            .filter(|h| {
                !distill_source_ids.contains(&h.node.id)
                    && !is_self_echo_turn(&h.node, &query, as_of, exclude_session_id.as_deref())
            })
            .take(16)
            .collect();
        let seed_ids: Vec<String> = non_echo_hits
            .iter()
            .take(12)
            .map(|h| h.node.id.clone())
            .collect();
        let search_scores: BTreeMap<String, f64> = non_echo_hits
            .iter()
            .map(|h| (h.node.id.clone(), h.score))
            .collect();

        let (walk_nodes, unbacked_claims) = if seed_ids.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let walk = self.walk_arrows_in_slice(
                WalkArrowsRequest {
                    seed_ids: seed_ids.clone(),
                    roles: Some(vec![
                        ArrowRole::Causal,
                        ArrowRole::Structural,
                        ArrowRole::Associative,
                        ArrowRole::Preference,
                    ]),
                    types: None,
                    lens: Some(lens),
                    as_of: Some(as_of),
                    min_score: Some(0.005),
                    limit: Some(48),
                },
                Some(&slice_id),
                include_human_prompts,
            )?;
            (walk.nodes, walk.unbacked_claims)
        };

        let mut neighborhood_ids: BTreeSet<String> = walk_nodes
            .iter()
            .filter(|w| !distill_source_ids.contains(&w.node.id))
            .map(|w| w.node.id.clone())
            .collect();
        neighborhood_ids.extend(seed_ids.iter().cloned());

        // Map canon `supersedes` arrows (`newer -> old` means `old` is replaced by `newer`).
        // Proposed supersedes arrows must never retire or substitute human canon until canonized.
        // Note: when `C` supersedes `B`, Stet retires `B`'s outgoing arrows (`valid_until = C.valid_from`),
        // including `B -> A`. Historical canon `supersedes` facts (`valid_from <= as_of`) remain
        // transitive so `A -> B -> C` collapses all the way to terminal `C`.
        let mut replaced_by: BTreeMap<String, (String, i64, String)> = BTreeMap::new();
        for arrow in &snapshot.arrows {
            if arrow.role == ArrowRole::Associative
                && arrow.arrow_type == ArrowType::Supersedes
                && arrow.status == ArrowStatus::Canon
                && arrow.valid_from <= as_of
                && snapshot.readable_node_at(&arrow.source_id, as_of).is_some()
                && snapshot.readable_node_at(&arrow.target_id, as_of).is_some()
            {
                let take = match replaced_by.get(&arrow.target_id) {
                    None => true,
                    Some((_, prev_ts, _)) => arrow.valid_from >= *prev_ts,
                };
                if take {
                    replaced_by.insert(
                        arrow.target_id.clone(),
                        (arrow.source_id.clone(), arrow.valid_from, arrow.id.clone()),
                    );
                }
            }
        }
        let simple_replaced_by: BTreeMap<String, String> = replaced_by
            .iter()
            .map(|(old, (newer, _, _))| (old.clone(), newer.clone()))
            .collect();
        let mut supersedes_targets: BTreeMap<String, Vec<(String, i64, String)>> = BTreeMap::new();
        for (old_id, (new_id, vf, aid)) in &replaced_by {
            supersedes_targets.entry(new_id.clone()).or_default().push((
                old_id.clone(),
                *vf,
                aid.clone(),
            ));
        }
        for targets in supersedes_targets.values_mut() {
            targets.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        }

        // Collect all neighborhood + terminal successor + superseded ancestor IDs + meme hubs.
        let mut relevant_memes: BTreeSet<String> = BTreeSet::new();
        for nid in &neighborhood_ids {
            if let Some(meta) = snapshot.readable_node_at(nid, as_of) {
                if matches!(meta.kind, NodeKind::Meme | NodeKind::Motif) {
                    relevant_memes.insert(nid.clone());
                }
            }
        }

        let mut active_subgraph_arrows: BTreeSet<String> = BTreeSet::new();
        let mut raw_tension_arrows: Vec<(String, String, String, ArrowStatus)> = Vec::new();
        let mut meme_hit_totals: BTreeMap<String, (i64, i64)> = BTreeMap::new();
        let mut meme_vault_degree: BTreeMap<String, usize> = BTreeMap::new();

        // Precompute vault-wide `#meme` `tagged_with` degrees so `live_canon` and `open_tensions`
        // scoping can distinguish specific topic memes from generic super-hubs (`#scar`, `#note`,
        // `#draft`). Any `#meme` with degree > `SPECIFIC_MEME_MAX_DEGREE` that was NOT directly
        // matched as a query seed is treated as a generic super-hub and blocked from bridging
        // unrelated nodes into `live_canon` or `open_tensions`.
        const SPECIFIC_MEME_MAX_DEGREE: usize = 12;
        for arrow in &snapshot.arrows {
            if arrow.status == ArrowStatus::Pruned
                || arrow.valid_from > as_of
                || arrow.valid_until.is_some_and(|u| u <= as_of)
            {
                continue;
            }
            if arrow.role == ArrowRole::Associative
                && arrow.arrow_type == ArrowType::TaggedWith
                && snapshot.readable_node_at(&arrow.source_id, as_of).is_some()
                && snapshot.readable_node_at(&arrow.target_id, as_of).is_some()
            {
                *meme_vault_degree
                    .entry(arrow.target_id.clone())
                    .or_insert(0) += 1;
            }
        }
        let seed_set: BTreeSet<String> = seed_ids.iter().cloned().collect();
        let super_hub_memes: BTreeSet<String> = meme_vault_degree
            .iter()
            .filter(|(mid, &deg)| deg > SPECIFIC_MEME_MAX_DEGREE && !seed_set.contains(*mid))
            .map(|(mid, _)| mid.clone())
            .collect();

        // Compute `topic_core_ids`: nodes in `neighborhood_ids` reachable from `seed_set` without
        // bridging through generic `super_hub_memes` or chaining across `contradicts`/`rejects`.
        let mut core_adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for arrow in &snapshot.arrows {
            if arrow.status == ArrowStatus::Pruned
                || arrow.valid_from > as_of
                || arrow.valid_until.is_some_and(|u| u <= as_of)
            {
                continue;
            }
            if arrow.role == ArrowRole::Compilation && arrow.arrow_type == ArrowType::Distills {
                continue;
            }
            if distill_source_ids.contains(&arrow.source_id)
                || distill_source_ids.contains(&arrow.target_id)
            {
                continue;
            }
            if matches!(
                arrow.arrow_type,
                ArrowType::Contradicts | ArrowType::Rejects
            ) {
                continue;
            }
            if arrow.role == ArrowRole::Associative
                && arrow.arrow_type == ArrowType::TaggedWith
                && super_hub_memes.contains(&arrow.target_id)
            {
                continue;
            }
            if !neighborhood_ids.contains(&arrow.source_id)
                || !neighborhood_ids.contains(&arrow.target_id)
            {
                continue;
            }
            if snapshot.readable_node_at(&arrow.source_id, as_of).is_none()
                || snapshot.readable_node_at(&arrow.target_id, as_of).is_none()
            {
                continue;
            }
            core_adj
                .entry(arrow.source_id.clone())
                .or_default()
                .push(arrow.target_id.clone());
            core_adj
                .entry(arrow.target_id.clone())
                .or_default()
                .push(arrow.source_id.clone());
        }
        let mut topic_core_ids: BTreeSet<String> = seed_set.clone();
        let mut bfs: VecDeque<String> = seed_set.iter().cloned().collect();
        while let Some(cur) = bfs.pop_front() {
            if let Some(neighbors) = core_adj.get(&cur) {
                for next in neighbors {
                    if topic_core_ids.insert(next.clone()) {
                        bfs.push_back(next.clone());
                    }
                }
            }
        }

        let mut counted_tag_arrows: BTreeSet<String> = BTreeSet::new();
        for arrow in &snapshot.arrows {
            if arrow.status == ArrowStatus::Pruned
                || arrow.valid_from > as_of
                || arrow.valid_until.is_some_and(|u| u <= as_of)
            {
                continue;
            }
            if arrow.role == ArrowRole::Compilation && arrow.arrow_type == ArrowType::Distills {
                continue;
            }
            if distill_source_ids.contains(&arrow.source_id)
                || distill_source_ids.contains(&arrow.target_id)
            {
                continue;
            }
            let touches = neighborhood_ids.contains(&arrow.source_id)
                || neighborhood_ids.contains(&arrow.target_id);
            if !touches {
                continue;
            }
            if snapshot.readable_node_at(&arrow.source_id, as_of).is_none()
                || snapshot.readable_node_at(&arrow.target_id, as_of).is_none()
            {
                continue;
            }
            active_subgraph_arrows.insert(arrow.id.clone());

            if arrow.role == ArrowRole::Associative && arrow.arrow_type == ArrowType::TaggedWith {
                if let Some(m) = snapshot.readable_node_at(&arrow.target_id, as_of) {
                    if matches!(m.kind, NodeKind::Meme | NodeKind::Motif) {
                        relevant_memes.insert(m.id.clone());
                        if counted_tag_arrows.insert(arrow.id.clone()) {
                            let entry = meme_hit_totals.entry(m.id.clone()).or_insert((0, 0));
                            entry.0 += arrow.canon_hits;
                            entry.1 += arrow.ghost_hits;
                        }
                    }
                }
            }
            if arrow.role == ArrowRole::Associative && arrow.arrow_type == ArrowType::Contradicts {
                raw_tension_arrows.push((
                    arrow.id.clone(),
                    arrow.source_id.clone(),
                    arrow.target_id.clone(),
                    arrow.status,
                ));
            }
        }

        // Also tally total `canon_hits`/`ghost_hits` across the vault for each `relevant_meme`
        // so ghost ruts and vault-wide recurrences on a matched `#meme` sum accurately across all
        // distinct active arrows, even when a tagged node itself isn't in `walk`.
        for arrow in &snapshot.arrows {
            if arrow.status == ArrowStatus::Pruned
                || arrow.valid_from > as_of
                || arrow.valid_until.is_some_and(|u| u <= as_of)
            {
                continue;
            }
            if arrow.role == ArrowRole::Associative
                && arrow.arrow_type == ArrowType::TaggedWith
                && relevant_memes.contains(&arrow.target_id)
                && snapshot.readable_node_at(&arrow.source_id, as_of).is_some()
                && counted_tag_arrows.insert(arrow.id.clone())
            {
                let entry = meme_hit_totals
                    .entry(arrow.target_id.clone())
                    .or_insert((0, 0));
                entry.0 += arrow.canon_hits;
                entry.1 += arrow.ghost_hits;
            }
        }

        // Rank candidate `live_canon` nodes (walking forward through `supersedes` chains!).
        let mut ranked_candidates: Vec<(String, f64, Vec<String>)> = Vec::new();
        let mut seen_terminals: BTreeSet<String> = BTreeSet::new();
        let mut pivot_pairs: BTreeSet<(i64, String, String, String)> = BTreeSet::new();

        let mut raw_ranked: Vec<(String, f64)> = walk_nodes
            .iter()
            .filter(|w| {
                w.stance != "contested"
                    && !distill_source_ids.contains(&w.node.id)
                    && !is_self_echo_turn(&w.node, &query, as_of, exclude_session_id.as_deref())
            })
            .map(|w| {
                let boost = search_scores.get(&w.node.id).copied().unwrap_or(0.0);
                (w.node.id.clone(), w.score + 0.5 * boost)
            })
            .collect();
        for hit in &non_echo_hits {
            if !raw_ranked.iter().any(|(id, _)| id == &hit.node.id) {
                raw_ranked.push((hit.node.id.clone(), 0.5 * hit.score));
            }
        }
        raw_ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        // Collect readable `Block` candidates for provenance-separated `working_syntheses`
        // (bot roadmaps / unverified project notes excluded from verified human `live_canon`).
        // Do not cap prematurely across verified `AuthorRole::Human` blocks (`raw_ranked` is
        // already bounded by `walk_arrows` + `search`), and treat any direct non-echo `search`
        // hit (`search_scores`) as eligible alongside `topic_core_ids` so 0-arrow bot blocks
        // ranking #13..#16 in `search.items` are never dropped.
        let mut synthesis_candidates: Vec<(String, f64)> = Vec::new();
        let mut seen_synth_ids: BTreeSet<String> = BTreeSet::new();
        for (cand_id, score) in &raw_ranked {
            if !topic_core_ids.contains(cand_id) && !search_scores.contains_key(cand_id) {
                continue;
            }
            if simple_replaced_by.contains_key(cand_id) || distill_source_ids.contains(cand_id) {
                continue;
            }
            let Some(meta) = snapshot.readable_node_at(cand_id, as_of) else {
                continue;
            };
            if meta.is_crawler_finding || meta.is_l2_burst || meta.kind != NodeKind::Block {
                continue;
            }
            if seen_synth_ids.insert(cand_id.clone()) {
                synthesis_candidates.push((cand_id.clone(), *score));
            }
        }

        // Collect active `proposed` `supersedes` arrows touching the topic neighborhood, kept
        // strictly separate from canon `pivot_trail` so human canon sovereignty is preserved.
        type TentativePivotTuple = (bool, i64, String, String, String);
        let mut tentative_pivot_edges: Vec<TentativePivotTuple> = Vec::new();
        for arrow in &snapshot.arrows {
            if arrow.role != ArrowRole::Associative
                || arrow.arrow_type != ArrowType::Supersedes
                || arrow.status != ArrowStatus::Proposed
                || arrow.valid_from > as_of
                || arrow.valid_until.is_some_and(|u| u <= as_of)
            {
                continue;
            }
            if distill_source_ids.contains(&arrow.source_id)
                || distill_source_ids.contains(&arrow.target_id)
            {
                continue;
            }
            let touches_core = topic_core_ids.contains(&arrow.source_id)
                || topic_core_ids.contains(&arrow.target_id);
            let touches_neighborhood = touches_core
                || neighborhood_ids.contains(&arrow.source_id)
                || neighborhood_ids.contains(&arrow.target_id);
            if !touches_neighborhood {
                continue;
            }
            let Some(src_meta) = snapshot.readable_node_at(&arrow.source_id, as_of) else {
                continue;
            };
            let Some(dst_meta) = snapshot.readable_node_at(&arrow.target_id, as_of) else {
                continue;
            };
            if src_meta.is_crawler_finding || dst_meta.is_crawler_finding {
                continue;
            }
            tentative_pivot_edges.push((
                touches_core,
                arrow.valid_from,
                arrow.id.clone(),
                arrow.source_id.clone(),
                arrow.target_id.clone(),
            ));
        }
        tentative_pivot_edges.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        tentative_pivot_edges.truncate(8);

        let candidate_pool_limit = (max_canon * 4).max(32);

        for (cand_id, score) in raw_ranked {
            // Never promote nodes reached *only* by bleeding through a generic super-hub `#meme`.
            if !topic_core_ids.contains(&cand_id) {
                continue;
            }
            let (terminal_id, chain_ancestors) =
                resolve_terminal_successor(&cand_id, &simple_replaced_by);
            let Some(meta) = snapshot.readable_node_at(&terminal_id, as_of) else {
                continue;
            };
            if distill_source_ids.contains(&terminal_id) {
                continue;
            }
            if !matches!(
                meta.kind,
                NodeKind::Block | NodeKind::TurnUser | NodeKind::Span
            ) {
                continue;
            }
            if !matches!(
                meta.author_role,
                AuthorRole::Human | AuthorRole::HumanAcceptedAi
            ) {
                continue;
            }
            let (bfs_ancestors, bfs_pivots) =
                collect_superseded_ancestors_bfs(&terminal_id, &supersedes_targets);
            // Record any `supersedes` edges traversed along the forward chain AND all transitive
            // readable backward hops from an eligible `terminal_id` (`C -> B -> A`).
            let mut full_chain = chain_ancestors.clone();
            full_chain.push(terminal_id.clone());
            for win in full_chain.windows(2) {
                let old_id = &win[0];
                let new_id = &win[1];
                if let Some((_, vf, aid)) = replaced_by.get(old_id) {
                    pivot_pairs.insert((*vf, aid.clone(), new_id.clone(), old_id.clone()));
                    active_subgraph_arrows.insert(aid.clone());
                }
            }
            for (vf, aid, new_id, old_id) in bfs_pivots {
                pivot_pairs.insert((vf, aid.clone(), new_id, old_id));
                active_subgraph_arrows.insert(aid);
            }
            if seen_terminals.insert(terminal_id.clone()) {
                let mut prior_ids: Vec<String> = bfs_ancestors;
                for anc in chain_ancestors {
                    if !prior_ids.contains(&anc) {
                        prior_ids.push(anc);
                    }
                }
                ranked_candidates.push((terminal_id, score, prior_ids));
                if ranked_candidates.len() >= candidate_pool_limit {
                    break;
                }
            }
        }

        // Scope `open_tensions`: at least one endpoint must be a query seed, a `live_canon` node
        // (or its superseded ancestor), or share a specific (non-super-hub) `#meme` with the
        // query seeds. Prevents generic super-hubs from leaking unrelated contradictions.
        let mut seed_specific_memes: BTreeSet<String> = BTreeSet::new();
        for sid in &seed_ids {
            if let Some(meta) = snapshot.readable_node_at(sid, as_of) {
                if matches!(meta.kind, NodeKind::Meme | NodeKind::Motif)
                    && meme_vault_degree.get(sid).copied().unwrap_or(0) <= SPECIFIC_MEME_MAX_DEGREE
                {
                    seed_specific_memes.insert(sid.clone());
                }
            }
        }
        for arrow in &snapshot.arrows {
            if arrow.status == ArrowStatus::Pruned
                || arrow.valid_from > as_of
                || arrow.valid_until.is_some_and(|u| u <= as_of)
            {
                continue;
            }
            if arrow.role == ArrowRole::Associative
                && arrow.arrow_type == ArrowType::TaggedWith
                && seed_set.contains(&arrow.source_id)
                && meme_vault_degree
                    .get(&arrow.target_id)
                    .copied()
                    .unwrap_or(0)
                    <= SPECIFIC_MEME_MAX_DEGREE
            {
                seed_specific_memes.insert(arrow.target_id.clone());
            }
        }

        let mut scoped_tension_anchors: BTreeSet<String> = seed_set;
        scoped_tension_anchors.extend(seed_specific_memes.iter().cloned());
        for (tid, _, anc) in &ranked_candidates {
            scoped_tension_anchors.insert(tid.clone());
            scoped_tension_anchors.extend(anc.iter().cloned());
        }
        if !seed_specific_memes.is_empty() {
            for arrow in &snapshot.arrows {
                if arrow.status == ArrowStatus::Pruned
                    || arrow.valid_from > as_of
                    || arrow.valid_until.is_some_and(|u| u <= as_of)
                {
                    continue;
                }
                if arrow.role == ArrowRole::Associative
                    && arrow.arrow_type == ArrowType::TaggedWith
                    && seed_specific_memes.contains(&arrow.target_id)
                    && snapshot.readable_node_at(&arrow.source_id, as_of).is_some()
                {
                    scoped_tension_anchors.insert(arrow.source_id.clone());
                }
            }
        }

        let tension_arrows: Vec<(String, String, String, ArrowStatus)> = raw_tension_arrows
            .into_iter()
            .filter(|(_, src, dst, _)| {
                scoped_tension_anchors.contains(src) || scoped_tension_anchors.contains(dst)
            })
            .collect();

        let mut ids_to_hydrate: BTreeSet<String> = neighborhood_ids.clone();
        ids_to_hydrate.extend(relevant_memes.iter().cloned());
        for (tid, _, anc) in &ranked_candidates {
            ids_to_hydrate.insert(tid.clone());
            ids_to_hydrate.extend(anc.iter().cloned());
        }
        for (_, src, dst, _) in &tension_arrows {
            ids_to_hydrate.insert(src.clone());
            ids_to_hydrate.insert(dst.clone());
        }
        for (_, _, new_id, old_id) in &pivot_pairs {
            ids_to_hydrate.insert(new_id.clone());
            ids_to_hydrate.insert(old_id.clone());
        }
        for (sid, _) in &synthesis_candidates {
            ids_to_hydrate.insert(sid.clone());
            if let Some(pid) = snapshot
                .readable_node_at(sid, as_of)
                .and_then(|meta| meta.parent_id.as_deref())
                .filter(|pid| snapshot.readable_node_at(pid, as_of).is_some())
            {
                ids_to_hydrate.insert(pid.to_owned());
            }
        }
        for (_, _, _, new_id, old_id) in &tentative_pivot_edges {
            ids_to_hydrate.insert(new_id.clone());
            ids_to_hydrate.insert(old_id.clone());
        }

        let mut turn_search = self.search_field_with_options(SearchFieldExtendedRequest {
            query: query.clone(),
            kinds: Some(vec![NodeKind::TurnUser]),
            as_of: Some(as_of),
            exclude_session_id: exclude_session_id.clone(),
            dedup: Some(true),
            min_score: Some(0.05),
            limit: Some(24),
            ..SearchFieldExtendedRequest::default()
        })?;
        turn_search
            .items
            .retain(|h| !distill_source_ids.contains(&h.node.id));

        let mut block_search = self.search_field_with_options(SearchFieldExtendedRequest {
            query: query.clone(),
            kinds: Some(vec![NodeKind::Block]),
            as_of: Some(as_of),
            exclude_session_id: exclude_session_id.clone(),
            dedup: Some(true),
            min_score: Some(0.05),
            limit: Some(24),
            ..SearchFieldExtendedRequest::default()
        })?;
        block_search
            .items
            .retain(|h| !distill_source_ids.contains(&h.node.id));
        for hit in &block_search.items {
            if let Some(pid) = hit
                .node
                .parent_id
                .as_deref()
                .filter(|pid| snapshot.readable_node_at(pid, as_of).is_some())
            {
                ids_to_hydrate.insert(pid.to_owned());
            }
        }

        let mut asst_search = self.search_field_with_options(SearchFieldExtendedRequest {
            query: query.clone(),
            kinds: Some(vec![NodeKind::TurnAssistant]),
            as_of: Some(as_of),
            exclude_session_id: exclude_session_id.clone(),
            dedup: Some(true),
            min_score: Some(0.15),
            limit: Some(12),
            ..SearchFieldExtendedRequest::default()
        })?;
        asst_search.items.retain(|h| {
            !distill_source_ids.contains(&h.node.id)
                && !is_self_echo_turn(&h.node, &query, as_of, exclude_session_id.as_deref())
                && exclude_session_id.as_deref().is_none_or(|ex_sid| {
                    extract_node_session_id(&h.node.meta_json).as_deref() != Some(ex_sid)
                })
        });

        let mut decision_candidate_scores: BTreeMap<String, f64> = BTreeMap::new();
        {
            let mut record_decision_cand = |nid: &str, score: f64| {
                if distill_source_ids.contains(nid) {
                    return;
                }
                if let Some(meta) = snapshot.readable_node_at(nid, as_of) {
                    if matches!(meta.kind, NodeKind::TurnUser | NodeKind::TurnAssistant) {
                        decision_candidate_scores
                            .entry(nid.to_owned())
                            .and_modify(|prev| *prev = prev.max(score))
                            .or_insert(score);
                    }
                }
            };
            for hit in &non_echo_hits {
                if exclude_session_id.as_deref().is_some_and(|ex_sid| {
                    extract_node_session_id(&hit.node.meta_json).as_deref() == Some(ex_sid)
                }) {
                    continue;
                }
                record_decision_cand(&hit.node.id, hit.score);
            }
            for w in &walk_nodes {
                if distill_source_ids.contains(&w.node.id)
                    || is_self_echo_turn(&w.node, &query, as_of, exclude_session_id.as_deref())
                    || exclude_session_id.as_deref().is_some_and(|ex_sid| {
                        extract_node_session_id(&w.node.meta_json).as_deref() == Some(ex_sid)
                    })
                {
                    continue;
                }
                record_decision_cand(&w.node.id, w.score);
            }
            for nid in &neighborhood_ids {
                let sc = search_scores.get(nid).copied().unwrap_or(0.0);
                record_decision_cand(nid, sc);
            }
            for hit in &turn_search.items {
                if is_self_echo_turn(&hit.node, &query, as_of, exclude_session_id.as_deref())
                    || exclude_session_id.as_deref().is_some_and(|ex_sid| {
                        extract_node_session_id(&hit.node.meta_json).as_deref() == Some(ex_sid)
                    })
                {
                    continue;
                }
                record_decision_cand(&hit.node.id, hit.score);
            }
            for hit in &asst_search.items {
                record_decision_cand(&hit.node.id, hit.score);
            }
        }

        let active_semantic_query_vec = self.resolve_active_semantic_query_vec(&snapshot, &query);

        self.read_only(move |conn| {
            let voice = load_voice_and_posture_in_conn(conn, clean_model.as_deref())?;
            let mut hydrated = hydrate_nodes_map(conn, &ids_to_hydrate)?;

            let rocchio_vec = match active_semantic_query_vec.as_ref() {
                Some(q_vec) if !seed_ids.is_empty() => compute_rocchio_vector_in_conn(
                    conn,
                    &snapshot,
                    q_vec,
                    &seed_ids,
                    as_of,
                    5,
                )?,
                _ => None,
            };
            let rocchio_exclude_ids: Vec<String> = {
                let mut excluded: BTreeSet<String> = seed_ids.iter().cloned().collect();
                excluded.extend(distill_source_ids.iter().cloned());
                excluded.into_iter().collect()
            };

            let mut live_canon: Vec<BriefCanonItem> = Vec::with_capacity(max_canon);
            let mut canon_dedup = BroadcastDedupTracker::new();
            for (nid, score, ancestors) in ranked_candidates {
                let Some(node) = hydrated.get(&nid) else {
                    continue;
                };
                let Some(meta) = snapshot.readable_node_at(&nid, as_of) else {
                    continue;
                };
                if is_self_echo_turn(node, &query, as_of, exclude_session_id.as_deref()) {
                    continue;
                }
                let prov = super::routing::resolve_block_provenance_in_conn(conn, node, None);
                // Exclude unverified historical imports, external citations, and bot/proxy prose
                // from verified `human` / `human_accepted_ai` `live_canon`.
                if matches!(
                    prov.author_role.as_str(),
                    "unverified" | "external" | "bot" | "proxy_sim"
                ) {
                    continue;
                }
                if !canon_dedup.accept_node(node) {
                    continue;
                }
                let superseded_lineage: Vec<BriefSupersededItem> = ancestors
                    .iter()
                    .filter_map(|anc_id| {
                        snapshot.readable_node_at(anc_id, as_of)?;
                        let anc_node = hydrated.get(anc_id)?;
                        Some(BriefSupersededItem {
                            node_id: anc_node.id.clone(),
                            content: excerpt(&anc_node.content, 240),
                            created_at: anc_node.created_at,
                        })
                    })
                    .collect();
                live_canon.push(BriefCanonItem {
                    node_id: node.id.clone(),
                    kind: meta.kind,
                    author_role: meta.author_role,
                    provenance_role: Some(prov.author_role),
                    provenance_label: Some(prov.author_label),
                    traced: prov.traced,
                    parent_id: meta.parent_id.clone(),
                    content: node.content.clone(),
                    score,
                    superseded_ancestors: ancestors,
                    superseded_lineage,
                    created_at: meta.created_at,
                });
                if live_canon.len() >= max_canon {
                    break;
                }
            }

            let canon_node_ids: BTreeSet<&str> =
                live_canon.iter().map(|c| c.node_id.as_str()).collect();
            let mut synth_pool: BTreeMap<String, (bool, f64)> = BTreeMap::new();
            for (nid, score) in synthesis_candidates {
                synth_pool
                    .entry(nid)
                    .and_modify(|(is_rocchio, prev_score)| {
                        *is_rocchio = false;
                        *prev_score = prev_score.max(score);
                    })
                    .or_insert((false, score));
            }
            for hit in &block_search.items {
                let nid = &hit.node.id;
                if simple_replaced_by.contains_key(nid) || distill_source_ids.contains(nid) {
                    continue;
                }
                let Some(meta) = snapshot.readable_node_at(nid, as_of) else {
                    continue;
                };
                if meta.is_crawler_finding || meta.is_l2_burst || meta.kind != NodeKind::Block {
                    continue;
                }
                hydrated
                    .entry(nid.clone())
                    .or_insert_with(|| hit.node.clone());
                let block_score = 0.5 * hit.score;
                synth_pool
                    .entry(nid.clone())
                    .and_modify(|(is_rocchio, prev_score)| {
                        *is_rocchio = false;
                        *prev_score = prev_score.max(block_score);
                    })
                    .or_insert((false, block_score));
            }
            if let (Some(q_vec), Some(r_vec)) =
                (active_semantic_query_vec.as_ref(), rocchio_vec.as_ref())
            {
                let rocchio_blocks = rocchio_expand_semantic_candidates_in_conn(
                    conn,
                    &snapshot,
                    q_vec,
                    r_vec,
                    &rocchio_exclude_ids,
                    Some(&[NodeKind::Block]),
                    None,
                    as_of,
                    exclude_session_id.as_deref(),
                    None,
                    0.55,
                    0.35,
                    16,
                )?;
                let mut extra_synth_ids: BTreeSet<String> = BTreeSet::new();
                for (nid, rocchio_cos, _) in rocchio_blocks {
                    if simple_replaced_by.contains_key(&nid) || distill_source_ids.contains(&nid) {
                        continue;
                    }
                    let Some(meta) = snapshot.readable_node_at(&nid, as_of) else {
                        continue;
                    };
                    if meta.is_crawler_finding || meta.is_l2_burst || meta.kind != NodeKind::Block {
                        continue;
                    }
                    if !hydrated.contains_key(&nid) {
                        extra_synth_ids.insert(nid.clone());
                    }
                    if let Some(pid) = meta.parent_id.as_deref().filter(|pid| {
                        !hydrated.contains_key(*pid) && snapshot.readable_node_at(pid, as_of).is_some()
                    }) {
                        extra_synth_ids.insert(pid.to_owned());
                    }
                    let rocchio_score = (rocchio_cos * 0.45).min(0.42);
                    synth_pool
                        .entry(nid)
                        .and_modify(|(_, prev_score)| {
                            *prev_score = prev_score.max(rocchio_score);
                        })
                        .or_insert((true, rocchio_score));
                }
                if !extra_synth_ids.is_empty() {
                    hydrated.extend(hydrate_nodes_map(conn, &extra_synth_ids)?);
                }
            }

            let mut ranked_synth: Vec<(String, bool, f64)> = synth_pool
                .into_iter()
                .map(|(nid, (is_rocchio, score))| (nid, is_rocchio, score))
                .collect();
            ranked_synth.sort_by(|a, b| {
                b.2.total_cmp(&a.2)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.0.cmp(&b.0))
            });

            let mut synth_dedup = BroadcastDedupTracker::new();
            let mut seen_synth_excerpts: BTreeSet<String> = BTreeSet::new();
            let mut eligible_synth: Vec<(String, BriefSynthesisItem)> = Vec::new();
            for (nid, _is_rocchio, score) in ranked_synth {
                if canon_node_ids.contains(nid.as_str())
                    || simple_replaced_by.contains_key(&nid)
                    || distill_source_ids.contains(&nid)
                {
                    continue;
                }
                let Some(meta) = snapshot.readable_node_at(&nid, as_of) else {
                    continue;
                };
                if meta.is_crawler_finding || meta.is_l2_burst || meta.kind != NodeKind::Block {
                    continue;
                }
                let Some(node) = hydrated.get(&nid) else {
                    continue;
                };
                let prov = super::routing::resolve_block_provenance_in_conn(conn, node, None);
                if !matches!(
                    prov.author_role.as_str(),
                    "bot" | "unverified" | "proxy_sim"
                ) {
                    continue;
                }
                let ex = excerpt(&node.content, 280);
                let norm_ex = normalize_brief_text(&ex);
                if norm_ex.is_empty()
                    || seen_synth_excerpts.contains(&norm_ex)
                    || !synth_dedup.accept_node(node)
                {
                    continue;
                }
                seen_synth_excerpts.insert(norm_ex);
                let source_ref = extract_node_source_ref(&node.meta_json).or_else(|| {
                    node.parent_id.as_deref().and_then(|pid| {
                        snapshot.readable_node_at(pid, as_of)?;
                        hydrated
                            .get(pid)
                            .and_then(|p| extract_node_source_ref(&p.meta_json))
                    })
                });
                let doc_key = source_ref
                    .as_deref()
                    .map(normalize_brief_text)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        node.parent_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| node.id.clone());
                eligible_synth.push((
                    doc_key,
                    BriefSynthesisItem {
                        node_id: node.id.clone(),
                        kind: meta.kind,
                        author_role: meta.author_role,
                        provenance_role: prov.author_role,
                        source_ref,
                        excerpt: ex,
                        score,
                        created_at: meta.created_at,
                    },
                ));
            }

            const WORKING_SYNTHESES_CAP: usize = 5;
            const WORKING_SYNTHESES_MAX_PER_DOC: usize = 2;
            let mut working_syntheses: Vec<BriefSynthesisItem> =
                Vec::with_capacity(WORKING_SYNTHESES_CAP);
            let mut synth_doc_counts: BTreeMap<String, usize> = BTreeMap::new();
            let mut deferred_synth: Vec<(String, BriefSynthesisItem)> = Vec::new();
            for (doc_key, item) in eligible_synth {
                if working_syntheses.len() >= WORKING_SYNTHESES_CAP {
                    break;
                }
                let count = synth_doc_counts.get(&doc_key).copied().unwrap_or(0);
                if count == 0 {
                    synth_doc_counts.insert(doc_key, 1);
                    working_syntheses.push(item);
                } else {
                    deferred_synth.push((doc_key, item));
                }
            }
            if working_syntheses.len() < WORKING_SYNTHESES_CAP {
                for (doc_key, item) in deferred_synth {
                    if working_syntheses.len() >= WORKING_SYNTHESES_CAP {
                        break;
                    }
                    let count = synth_doc_counts.get(&doc_key).copied().unwrap_or(0);
                    if count < WORKING_SYNTHESES_MAX_PER_DOC {
                        synth_doc_counts.insert(doc_key, count + 1);
                        working_syntheses.push(item);
                    }
                }
            }

            let mut open_tensions = Vec::new();
            for (aid, src, dst, status) in tension_arrows.into_iter().take(12) {
                let Some(s_node) = hydrated.get(&src) else {
                    continue;
                };
                let Some(t_node) = hydrated.get(&dst) else {
                    continue;
                };
                let rationale: Option<String> = conn
                    .query_row(
                        "SELECT json_extract(meta_json, '$.rationale') FROM arrows WHERE id = ?1",
                        params![aid],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                open_tensions.push(BriefTensionItem {
                    arrow_id: aid,
                    source_id: src,
                    target_id: dst,
                    source_excerpt: excerpt(&s_node.content, 180),
                    target_excerpt: excerpt(&t_node.content, 180),
                    status,
                    rationale,
                });
            }

            // Collect non-pruned `associative.aliases` peer `#meme` IDs AND typed argumentative /
            // diachronic relations (`stet:*`, `supports`, `contradicts`, `supersedes`, etc.).
            let mut equiv_peer_ids: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            let mut meme_arg_edges: BTreeMap<String, Vec<(String, String, String, String)>> =
                BTreeMap::new();
            let mut extra_peer_ids: BTreeSet<String> = BTreeSet::new();
            let is_argument_rel = |at: &ArrowType| -> bool {
                matches!(
                    at,
                    ArrowType::Supports
                        | ArrowType::Contradicts
                        | ArrowType::Supersedes
                        | ArrowType::Synthesizes
                        | ArrowType::Abstracts
                ) || at.as_str().starts_with("stet:")
            };
            for arrow in &snapshot.arrows {
                if arrow.role != ArrowRole::Associative
                    || arrow.status == ArrowStatus::Pruned
                    || arrow.valid_from > as_of
                    || arrow.valid_until.is_some_and(|u| u <= as_of)
                {
                    continue;
                }
                if arrow.arrow_type == ArrowType::Aliases {
                    if relevant_memes.contains(&arrow.source_id)
                        && snapshot.readable_node_at(&arrow.target_id, as_of).is_some()
                    {
                        equiv_peer_ids
                            .entry(arrow.source_id.clone())
                            .or_default()
                            .insert(arrow.target_id.clone());
                        if !hydrated.contains_key(&arrow.target_id) {
                            extra_peer_ids.insert(arrow.target_id.clone());
                        }
                    }
                    if relevant_memes.contains(&arrow.target_id)
                        && snapshot.readable_node_at(&arrow.source_id, as_of).is_some()
                    {
                        equiv_peer_ids
                            .entry(arrow.target_id.clone())
                            .or_default()
                            .insert(arrow.source_id.clone());
                        if !hydrated.contains_key(&arrow.source_id) {
                            extra_peer_ids.insert(arrow.source_id.clone());
                        }
                    }
                } else if is_argument_rel(&arrow.arrow_type) {
                    let rel_str = arrow.arrow_type.as_str().to_owned();
                    if relevant_memes.contains(&arrow.source_id)
                        && snapshot.readable_node_at(&arrow.target_id, as_of).is_some()
                    {
                        meme_arg_edges
                            .entry(arrow.source_id.clone())
                            .or_default()
                            .push((
                                "outgoing".to_owned(),
                                rel_str.clone(),
                                arrow.target_id.clone(),
                                arrow.id.clone(),
                            ));
                        if !hydrated.contains_key(&arrow.target_id) {
                            extra_peer_ids.insert(arrow.target_id.clone());
                        }
                    }
                    if relevant_memes.contains(&arrow.target_id)
                        && snapshot.readable_node_at(&arrow.source_id, as_of).is_some()
                    {
                        meme_arg_edges
                            .entry(arrow.target_id.clone())
                            .or_default()
                            .push((
                                "incoming".to_owned(),
                                rel_str,
                                arrow.source_id.clone(),
                                arrow.id.clone(),
                            ));
                        if !hydrated.contains_key(&arrow.source_id) {
                            extra_peer_ids.insert(arrow.source_id.clone());
                        }
                    }
                }
            }
            let extra_equiv_nodes = hydrate_nodes_map(conn, &extra_peer_ids)?;

            let mut active_memes: Vec<BriefMemeItem> = relevant_memes
                .iter()
                .filter_map(|mid| {
                    let m_node = hydrated.get(mid)?;
                    let (ch, gh) = meme_hit_totals.get(mid).copied().unwrap_or((0, 0));
                    let synth = super::protocol::extract_meme_synthesis(m_node);
                    let mut quote_glosses = Vec::new();
                    for mut g in synth.quote_glosses {
                        if snapshot.readable_node_at(&g.block_id, as_of).is_none() {
                            continue;
                        }
                        if let Ok(Some(bnode)) = super::node_in_tx(conn, &g.block_id) {
                            let qprov =
                                super::routing::resolve_block_provenance_in_conn(conn, &bnode, None);
                            g.author_role = Some(qprov.author_role);
                            g.author_label = Some(qprov.author_label);
                            g.traced = Some(qprov.traced);
                            g.provenance_source = Some(qprov.provenance_source);
                        }
                        quote_glosses.push(g);
                    }
                    let (grounding, authors, _, _) =
                        super::routing::classify_meme_grounding(&quote_glosses);
                    quote_glosses.truncate(4);
                    let mut equivalent_memes: Vec<String> = equiv_peer_ids
                        .get(mid)
                        .into_iter()
                        .flatten()
                        .filter_map(|pid| {
                            hydrated
                                .get(pid)
                                .or_else(|| extra_equiv_nodes.get(pid))
                                .filter(|n| matches!(n.kind, NodeKind::Meme | NodeKind::Motif))
                                .map(|n| n.content.clone())
                        })
                        .collect();
                    equivalent_memes.sort();
                    equivalent_memes.dedup();
                    equivalent_memes.truncate(6);
                    let mut argument_relations: Vec<BriefMemeRelation> = Vec::new();
                    if let Some(edges) = meme_arg_edges.get(mid) {
                        for (dir, rel, peer_id, aid) in edges.iter().take(8) {
                            let Some(peer_node) =
                                hydrated.get(peer_id).or_else(|| extra_equiv_nodes.get(peer_id))
                            else {
                                continue;
                            };
                            let rat: Option<String> = conn
                                .query_row(
                                    "SELECT json_extract(meta_json, '$.rationale') FROM arrows WHERE id = ?1",
                                    params![aid],
                                    |r| r.get(0),
                                )
                                .optional()
                                .ok()
                                .flatten()
                                .flatten();
                            argument_relations.push(BriefMemeRelation {
                                direction: dir.clone(),
                                relation: rel.clone(),
                                peer_meme_id: peer_id.clone(),
                                peer_label: excerpt(&peer_node.content, 120),
                                rationale: rat.map(|r| excerpt(&r, 180)),
                            });
                        }
                    }
                    Some(BriefMemeItem {
                        meme_id: mid.clone(),
                        kind: m_node.kind,
                        label: m_node.content.clone(),
                        formula: synth.formula,
                        definition: synth.definition,
                        grounding,
                        authors,
                        quote_glosses,
                        equivalent_memes,
                        argument_relations,
                        canon_hits: ch,
                        ghost_hits: gh,
                    })
                })
                .collect();
            active_memes.sort_by(|a, b| {
                b.formula
                    .is_some()
                    .cmp(&a.formula.is_some())
                    .then_with(|| (b.canon_hits + b.ghost_hits).cmp(&(a.canon_hits + a.ghost_hits)))
                    .then_with(|| a.label.cmp(&b.label))
            });
            active_memes.truncate(12);

            let mut ghost_memes: Vec<BriefGhostMeme> = relevant_memes
                .iter()
                .filter_map(|mid| {
                    let &(ch, gh) = meme_hit_totals.get(mid)?;
                    if gh <= 0 {
                        return None;
                    }
                    let m_node = hydrated.get(mid)?;
                    Some(BriefGhostMeme {
                        meme_id: mid.clone(),
                        label: m_node.content.clone(),
                        formula: super::protocol::extract_meme_formula(m_node),
                        ghost_hits: gh,
                        canon_hits: ch,
                    })
                })
                .collect();
            ghost_memes.sort_by(|a, b| {
                b.ghost_hits
                    .cmp(&a.ghost_hits)
                    .then_with(|| a.label.cmp(&b.label))
            });
            ghost_memes.truncate(8);

            let mut pivot_trail = Vec::new();
            for (vf, aid, new_id, old_id) in pivot_pairs {
                let gloss_sql = format!(
                    "SELECT n.content FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'trace_gloss' \
                       AND (n.parent_id = ?1 OR n.parent_id = ?2) \
                       AND n.created_at <= ?3 \
                       AND {} \
                     ORDER BY n.created_at DESC LIMIT 1",
                    super::retrieval::READABLE_PREDICATE
                );
                let gloss: Option<String> = conn
                    .query_row(&gloss_sql, params![new_id, old_id, as_of], |r| r.get(0))
                    .optional()?;
                let newer_excerpt = snapshot
                    .readable_node_at(&new_id, as_of)
                    .and_then(|_| hydrated.get(&new_id))
                    .map(|n| excerpt(&n.content, 180));
                let superseded_excerpt = snapshot
                    .readable_node_at(&old_id, as_of)
                    .and_then(|_| hydrated.get(&old_id))
                    .map(|n| excerpt(&n.content, 180));
                pivot_trail.push(BriefPivotItem {
                    arrow_id: aid,
                    newer_node_id: new_id,
                    superseded_node_id: old_id,
                    newer_excerpt,
                    superseded_excerpt,
                    valid_from: vf,
                    gloss_summary: gloss.map(|g| excerpt(&g, 160)),
                });
            }

            // Collect stored chronological audit findings touching any active `#meme` in this brief,
            // strictly filtering out findings referencing `vault_only`, `off_the_record`, or pruned
            // essays, memes, or arrows.
            let mut chronology_findings: Vec<super::routing::ChronologyFinding> = Vec::new();
            if !relevant_memes.is_empty() {
                let mut readable_essay_titles: BTreeSet<String> = BTreeSet::new();
                let mut audit_local_metas: Vec<String> = Vec::new();
                {
                    let mut ca_stmt = conn.prepare(&format!(
                        "SELECT n.id, n.content, n.local_meta_json FROM nodes n \
                         JOIN node_effective_visibility ev ON ev.node_id = n.id \
                         WHERE n.kind = 'block' AND n.parent_id IS NULL \
                           AND {}",
                        super::retrieval::READABLE_PREDICATE
                    ))?;
                    let ca_rows = ca_stmt.query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })?;
                    for row in ca_rows {
                        let (nid, content, local_meta_json) = row?;
                        if snapshot.readable_node_at(&nid, as_of).is_none()
                            || super::privacy::is_off_the_record_local_meta(&local_meta_json)
                        {
                            continue;
                        }
                        let parsed_lm = serde_json::from_str::<Value>(&local_meta_json).ok();
                        let title = parsed_lm
                            .as_ref()
                            .and_then(|v| {
                                v.get("title")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ToOwned::to_owned)
                            })
                            .unwrap_or_else(|| {
                                content
                                    .lines()
                                    .next()
                                    .unwrap_or("Untitled Essay")
                                    .trim_start_matches('#')
                                    .trim()
                                    .to_owned()
                            });
                        readable_essay_titles.insert(title);
                        if parsed_lm
                            .as_ref()
                            .and_then(|v| v.get("chronology_audit"))
                            .is_some_and(|v| !v.is_null())
                        {
                            audit_local_metas.push(local_meta_json);
                        }
                    }
                }

                let non_pruned_arrows: BTreeSet<&str> = snapshot
                    .arrows
                    .iter()
                    .filter(|a| {
                        a.status != ArrowStatus::Pruned
                            && a.valid_from <= as_of
                            && a.valid_until.is_none_or(|u| u > as_of)
                    })
                    .map(|a| a.id.as_str())
                    .collect();

                let mut f_seen: BTreeSet<(String, String, String)> = BTreeSet::new();
                for raw in audit_local_metas {
                    let Some(audit) = serde_json::from_str::<Value>(&raw)
                        .ok()
                        .and_then(|v| v.get("chronology_audit").cloned())
                        .and_then(|a| {
                            serde_json::from_value::<super::routing::ChronologyAuditReport>(a).ok()
                        })
                    else {
                        continue;
                    };
                    for f in audit
                        .contradictions
                        .into_iter()
                        .chain(audit.supersessions)
                        .chain(audit.refinements)
                    {
                        let arrow_ok = f
                            .arrow_id
                            .as_deref()
                            .is_none_or(|aid| non_pruned_arrows.contains(aid));
                        if !readable_essay_titles.contains(&f.older_essay)
                            || snapshot.readable_node_at(&f.newer_meme_id, as_of).is_none()
                            || snapshot.readable_node_at(&f.older_meme_id, as_of).is_none()
                            || !arrow_ok
                        {
                            continue;
                        }
                        if (relevant_memes.contains(&f.newer_meme_id)
                            || relevant_memes.contains(&f.older_meme_id))
                            && f_seen.insert((
                                f.newer_meme_id.clone(),
                                f.older_meme_id.clone(),
                                f.relation.clone(),
                            ))
                        {
                            chronology_findings.push(f);
                        }
                    }
                }
                chronology_findings.truncate(10);
            }

            let mut tentative_pivots: Vec<BriefPivotItem> = Vec::new();
            for (_, vf, aid, new_id, old_id) in tentative_pivot_edges {
                if distill_source_ids.contains(&new_id)
                    || distill_source_ids.contains(&old_id)
                    || snapshot.readable_node_at(&new_id, as_of).is_none()
                    || snapshot.readable_node_at(&old_id, as_of).is_none()
                {
                    continue;
                }
                let gloss_sql = format!(
                    "SELECT n.content FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'trace_gloss' \
                       AND (n.parent_id = ?1 OR n.parent_id = ?2) \
                       AND n.created_at <= ?3 \
                       AND {} \
                     ORDER BY n.created_at DESC LIMIT 1",
                    super::retrieval::READABLE_PREDICATE
                );
                let gloss: Option<String> = conn
                    .query_row(&gloss_sql, params![new_id, old_id, as_of], |r| r.get(0))
                    .optional()?;
                let summary = match gloss {
                    Some(g) => Some(excerpt(&g, 160)),
                    None => conn
                        .query_row(
                            "SELECT json_extract(meta_json, '$.rationale') FROM arrows WHERE id = ?1",
                            params![aid],
                            |r| r.get::<_, Option<String>>(0),
                        )
                        .optional()?
                        .flatten()
                        .map(|r| excerpt(&r, 160)),
                };
                let newer_excerpt = hydrated.get(&new_id).map(|n| excerpt(&n.content, 180));
                let superseded_excerpt = hydrated.get(&old_id).map(|n| excerpt(&n.content, 180));
                tentative_pivots.push(BriefPivotItem {
                    arrow_id: aid,
                    newer_node_id: new_id,
                    superseded_node_id: old_id,
                    newer_excerpt,
                    superseded_excerpt,
                    valid_from: vf,
                    gloss_summary: summary,
                });
            }

            let mut merged_prompts: BTreeMap<String, (f64, super::credo_prompts::PromptQuoteHit)> =
                BTreeMap::new();

            for hit in &turn_search.items {
                let node = &hit.node;
                if distill_source_ids.contains(&node.id)
                    || node.kind != NodeKind::TurnUser
                    || node.author_role != AuthorRole::Human
                    || node.created_at > as_of
                    || snapshot.readable_node_at(&node.id, as_of).is_none()
                {
                    continue;
                }
                if is_self_echo_turn(node, &query, as_of, exclude_session_id.as_deref()) {
                    continue;
                }
                hydrated
                    .entry(node.id.clone())
                    .or_insert_with(|| node.clone());
                let pq = build_prompt_quote_hit(conn, node);
                merged_prompts.insert(node.id.clone(), (hit.score, pq));
            }

            let lexical_prompts =
                super::credo_prompts::query_matching_prompt_quotes_filtered_in_conn(
                    conn,
                    Some(&query),
                    Some(as_of),
                    exclude_session_id.as_deref(),
                    32,
                )?;
            let lex_query_terms = brief_lexical_query_terms(&query);
            let missing_lex_ids: BTreeSet<String> = lexical_prompts
                .iter()
                .filter(|p| {
                    !distill_source_ids.contains(&p.node_id)
                        && p.created_at <= as_of
                        && snapshot
                            .readable_node_at(&p.node_id, as_of)
                            .is_some_and(|meta| {
                                meta.kind == NodeKind::TurnUser
                                    && meta.author_role == AuthorRole::Human
                            })
                        && !hydrated.contains_key(&p.node_id)
                })
                .map(|p| p.node_id.clone())
                .collect();
            if !missing_lex_ids.is_empty() {
                hydrated.extend(hydrate_nodes_map(conn, &missing_lex_ids)?);
            }
            let mut kept_lex_idx = 0usize;
            for mut p in lexical_prompts {
                if distill_source_ids.contains(&p.node_id) || p.created_at > as_of {
                    continue;
                }
                let Some(meta) = snapshot.readable_node_at(&p.node_id, as_of) else {
                    continue;
                };
                if meta.kind != NodeKind::TurnUser || meta.author_role != AuthorRole::Human {
                    continue;
                }
                let Some(node) = hydrated.get(&p.node_id) else {
                    continue;
                };
                if p.session_id.is_none() {
                    p.session_id = extract_node_session_id(&node.meta_json);
                }
                if is_self_echo_turn(node, &query, as_of, exclude_session_id.as_deref()) {
                    continue;
                }
                let lex_coverage = if lex_query_terms.is_empty() {
                    1.0
                } else {
                    let low = p.content.to_lowercase();
                    let matched = lex_query_terms
                        .iter()
                        .filter(|t| low.contains(t.as_str()))
                        .count();
                    (matched.max(1) as f64) / (lex_query_terms.len() as f64)
                };
                let lex_bonus = (0.5 * lex_coverage) / (1.0 + (kept_lex_idx as f64) * 0.15);
                kept_lex_idx += 1;
                decision_candidate_scores
                    .entry(p.node_id.clone())
                    .and_modify(|prev| *prev = prev.max(lex_bonus))
                    .or_insert(lex_bonus);
                merged_prompts
                    .entry(p.node_id.clone())
                    .and_modify(|(score, existing)| {
                        *score += lex_bonus;
                        if existing.session_id.is_none() && p.session_id.is_some() {
                            existing.session_id = p.session_id.clone();
                        }
                    })
                    .or_insert((lex_bonus, p));
            }

            if let (TopologyLens::Lineage, Some(q_vec), Some(r_vec)) = (
                lens,
                active_semantic_query_vec.as_ref(),
                rocchio_vec.as_ref(),
            ) {
                let rocchio_turns = rocchio_expand_semantic_candidates_in_conn(
                    conn,
                    &snapshot,
                    q_vec,
                    r_vec,
                    &rocchio_exclude_ids,
                    Some(&[NodeKind::TurnUser]),
                    None,
                    as_of,
                    exclude_session_id.as_deref(),
                    None,
                    0.55,
                    0.35,
                    12,
                )?;
                let missing_roc_turn_ids: BTreeSet<String> = rocchio_turns
                    .iter()
                    .filter(|(nid, _, _)| {
                        !distill_source_ids.contains(nid)
                            && snapshot.readable_node_at(nid, as_of).is_some_and(|meta| {
                                meta.kind == NodeKind::TurnUser
                                    && meta.author_role == AuthorRole::Human
                                    && meta.created_at <= as_of
                            })
                            && !hydrated.contains_key(nid)
                    })
                    .map(|(nid, _, _)| nid.clone())
                    .collect();
                if !missing_roc_turn_ids.is_empty() {
                    hydrated.extend(hydrate_nodes_map(conn, &missing_roc_turn_ids)?);
                }
                for (nid, rocchio_cos, _) in rocchio_turns {
                    if distill_source_ids.contains(&nid) {
                        continue;
                    }
                    let Some(node) = hydrated.get(&nid) else {
                        continue;
                    };
                    if node.kind != NodeKind::TurnUser
                        || node.author_role != AuthorRole::Human
                        || node.created_at > as_of
                        || snapshot.readable_node_at(&node.id, as_of).is_none()
                    {
                        continue;
                    }
                    if is_self_echo_turn(node, &query, as_of, exclude_session_id.as_deref()) {
                        continue;
                    }
                    let pq = build_prompt_quote_hit(conn, node);
                    let rocchio_score = (rocchio_cos * 0.55).min(0.45);
                    decision_candidate_scores
                        .entry(node.id.clone())
                        .and_modify(|prev| *prev = prev.max(rocchio_score))
                        .or_insert(rocchio_score);
                    merged_prompts
                        .entry(node.id.clone())
                        .and_modify(|(score, _)| *score = score.max(rocchio_score))
                        .or_insert((rocchio_score, pq));
                }
            }

            let mut ranked_prompts: Vec<PromptQuoteEntry> = merged_prompts
                .into_iter()
                .filter_map(|(nid, (score, hit))| {
                    let node = hydrated.get(&nid)?;
                    let richness = prompt_quote_richness(node, &hit);
                    Some(PromptQuoteEntry {
                        score,
                        richness,
                        hit,
                    })
                })
                .collect();
            ranked_prompts.sort_by(|a, b| {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| b.richness.cmp(&a.richness))
                    .then_with(|| b.hit.created_at.cmp(&a.hit.created_at))
                    .then_with(|| a.hit.node_id.cmp(&b.hit.node_id))
            });

            let mut prompt_dedup = BroadcastDedupTracker::new();
            let mut deduped_prompts: Vec<PromptQuoteEntry> =
                Vec::with_capacity(ranked_prompts.len());
            let mut prompt_slot_by_winner: BTreeMap<String, usize> = BTreeMap::new();
            for entry in ranked_prompts {
                let Some(node) = hydrated.get(&entry.hit.node_id) else {
                    continue;
                };
                match prompt_dedup.check_or_insert_node(node) {
                    None => {
                        let idx = deduped_prompts.len();
                        prompt_slot_by_winner.insert(entry.hit.node_id.clone(), idx);
                        deduped_prompts.push(entry);
                    }
                    Some(winner_id) => {
                        if let Some(&idx) = prompt_slot_by_winner.get(&winner_id) {
                            let slot = &mut deduped_prompts[idx];
                            slot.score = slot.score.max(entry.score);
                            if entry.richness > slot.richness {
                                slot.richness = entry.richness;
                                slot.hit = entry.hit;
                            }
                        }
                    }
                }
            }
            deduped_prompts.sort_by(|a, b| {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| b.richness.cmp(&a.richness))
                    .then_with(|| b.hit.created_at.cmp(&a.hit.created_at))
                    .then_with(|| a.hit.node_id.cmp(&b.hit.node_id))
            });

            let prompt_cap = if lens == TopologyLens::Lineage { 10 } else { 6 };
            let mut prompt_quotes: Vec<super::credo_prompts::PromptQuoteHit> = deduped_prompts
                .into_iter()
                .take(prompt_cap)
                .map(|entry| entry.hit)
                .collect();
            if lens == TopologyLens::Lineage {
                prompt_quotes.sort_by(|a, b| {
                    a.created_at
                        .cmp(&b.created_at)
                        .then_with(|| a.node_id.cmp(&b.node_id))
                });
            }

            let decision_candidate_ids: Vec<String> =
                decision_candidate_scores.keys().cloned().collect();
            let mut decision_rows: Vec<(HumanDecisionEntry, String, String)> = Vec::new();
            if !decision_candidate_ids.is_empty() {
                let raw_pref_edges = query_active_human_preference_edges_in_conn(
                    conn,
                    &decision_candidate_ids,
                    as_of,
                )?;
                let mut eligible_edges: Vec<ActivePreferenceEdge> = Vec::new();
                let mut endpoint_ids: BTreeSet<String> = BTreeSet::new();
                for edge in raw_pref_edges {
                    if distill_source_ids.contains(&edge.user_node_id)
                        || distill_source_ids.contains(&edge.assistant_node_id)
                    {
                        continue;
                    }
                    let Some(user_meta) = snapshot.readable_node_at(&edge.user_node_id, as_of)
                    else {
                        continue;
                    };
                    let Some(asst_meta) = snapshot.readable_node_at(&edge.assistant_node_id, as_of)
                    else {
                        continue;
                    };
                    if user_meta.kind != NodeKind::TurnUser
                        || user_meta.author_role != AuthorRole::Human
                        || asst_meta.kind != NodeKind::TurnAssistant
                    {
                        continue;
                    }
                    endpoint_ids.insert(edge.user_node_id.clone());
                    endpoint_ids.insert(edge.assistant_node_id.clone());
                    eligible_edges.push(edge);
                }
                if !eligible_edges.is_empty() {
                    let id_vec: Vec<String> = endpoint_ids.into_iter().collect();
                    let readable_endpoints = hydrate_readable_nodes_by_ids_in_conn(conn, &id_vec)?;
                    let mut seen_pairs: BTreeSet<(String, String)> = BTreeSet::new();
                    for edge in eligible_edges {
                        let Some(user_node) = readable_endpoints.get(&edge.user_node_id) else {
                            continue;
                        };
                        let Some(asst_node) = readable_endpoints.get(&edge.assistant_node_id)
                        else {
                            continue;
                        };
                        if user_node.created_at > as_of || asst_node.created_at > as_of {
                            continue;
                        }
                        if is_self_echo_turn(user_node, &query, as_of, exclude_session_id.as_deref())
                        {
                            continue;
                        }
                        let user_session = extract_node_session_id(&user_node.meta_json);
                        let asst_session = extract_node_session_id(&asst_node.meta_json);
                        if exclude_session_id.as_deref().is_some_and(|ex_sid| {
                            user_session.as_deref() == Some(ex_sid)
                                || asst_session.as_deref() == Some(ex_sid)
                        }) {
                            continue;
                        }
                        if !seen_pairs.insert((user_node.id.clone(), asst_node.id.clone())) {
                            continue;
                        }
                        let user_score = decision_candidate_scores
                            .get(&user_node.id)
                            .copied()
                            .unwrap_or(0.0);
                        let asst_score = decision_candidate_scores
                            .get(&asst_node.id)
                            .copied()
                            .unwrap_or(0.0);
                        let score = user_score.max(asst_score);
                        let created_at = user_node.created_at;
                        decision_rows.push((
                            HumanDecisionEntry {
                                stance: edge.stance.to_owned(),
                                user_node_id: user_node.id.clone(),
                                user_trigger: trim_excerpt_max_chars(&user_node.content, 160),
                                assistant_node_id: asst_node.id.clone(),
                                assistant_excerpt: trim_excerpt_max_chars(&asst_node.content, 480),
                                model: super::posture::extract_node_model(asst_node),
                                created_at,
                                date_iso: super::routing::format_epoch_ms_iso_date(created_at),
                                session_id: user_session.or(asst_session),
                                score,
                            },
                            edge.arrow_id,
                            normalize_dedup_content(&asst_node.content),
                        ));
                    }
                }
            }
            decision_rows.sort_by(|a, b| {
                b.0.score
                    .total_cmp(&a.0.score)
                    .then_with(|| b.0.created_at.cmp(&a.0.created_at))
                    .then_with(|| a.0.user_node_id.cmp(&b.0.user_node_id))
                    .then_with(|| a.0.assistant_node_id.cmp(&b.0.assistant_node_id))
            });
            // Collapse simultaneous cross-session broadcast clones (e.g. forked AGY sessions
            // within ±120s carrying identical normalized proposal text + stance) and same-session
            // hook-vs-backfill duplicates, keeping the highest-scored copy before capping at 6.
            let mut seen_decision_broadcasts: BTreeMap<(String, String), Vec<i64>> =
                BTreeMap::new();
            let mut deduped_decisions: Vec<(HumanDecisionEntry, String)> =
                Vec::with_capacity(decision_rows.len());
            for (entry, arrow_id, norm_asst) in decision_rows {
                if !norm_asst.is_empty() {
                    let key = (entry.stance.clone(), norm_asst);
                    let timestamps = seen_decision_broadcasts.entry(key).or_default();
                    if timestamps
                        .iter()
                        .any(|&ts| entry.created_at.abs_diff(ts) <= SESSION_TURN_DEDUP_WINDOW_MS)
                    {
                        continue;
                    }
                    timestamps.push(entry.created_at);
                }
                deduped_decisions.push((entry, arrow_id));
            }
            let mut decision_rows = deduped_decisions;
            decision_rows.truncate(6);
            if lens == TopologyLens::Lineage {
                decision_rows.sort_by(|a, b| {
                    a.0.created_at
                        .cmp(&b.0.created_at)
                        .then_with(|| a.0.user_node_id.cmp(&b.0.user_node_id))
                        .then_with(|| a.0.assistant_node_id.cmp(&b.0.assistant_node_id))
                });
            }

            let canon_decision_pairs: BTreeSet<(String, String)> = decision_rows
                .iter()
                .map(|(entry, _)| (entry.user_node_id.clone(), entry.assistant_node_id.clone()))
                .collect();
            let canon_decision_users: BTreeSet<String> = decision_rows
                .iter()
                .map(|(entry, _)| entry.user_node_id.clone())
                .collect();
            let mut tentative_decision_rows: Vec<(TentativeDecisionEntry, String, String)> =
                Vec::new();
            if !decision_candidate_ids.is_empty() {
                let raw_proposed_edges = query_active_proposed_stance_edges_in_conn(
                    conn,
                    &decision_candidate_ids,
                    as_of,
                    HIGH_CONF_STANCE_THRESHOLD,
                    true,
                )?;
                let mut eligible_proposed: Vec<ActiveProposedStanceEdge> = Vec::new();
                let mut endpoint_ids: BTreeSet<String> = BTreeSet::new();
                for edge in raw_proposed_edges {
                    if distill_source_ids.contains(&edge.user_node_id)
                        || distill_source_ids.contains(&edge.assistant_node_id)
                        || canon_decision_pairs
                            .contains(&(edge.user_node_id.clone(), edge.assistant_node_id.clone()))
                        || canon_decision_users.contains(&edge.user_node_id)
                    {
                        continue;
                    }
                    let Some(user_meta) = snapshot.readable_node_at(&edge.user_node_id, as_of)
                    else {
                        continue;
                    };
                    let Some(asst_meta) = snapshot.readable_node_at(&edge.assistant_node_id, as_of)
                    else {
                        continue;
                    };
                    if user_meta.kind != NodeKind::TurnUser
                        || user_meta.author_role != AuthorRole::Human
                        || asst_meta.kind != NodeKind::TurnAssistant
                    {
                        continue;
                    }
                    endpoint_ids.insert(edge.user_node_id.clone());
                    endpoint_ids.insert(edge.assistant_node_id.clone());
                    eligible_proposed.push(edge);
                }
                if !eligible_proposed.is_empty() {
                    let id_vec: Vec<String> = endpoint_ids.into_iter().collect();
                    let readable_endpoints = hydrate_readable_nodes_by_ids_in_conn(conn, &id_vec)?;
                    let mut seen_pairs: BTreeSet<(String, String)> = BTreeSet::new();
                    for edge in eligible_proposed {
                        let Some(user_node) = readable_endpoints.get(&edge.user_node_id) else {
                            continue;
                        };
                        let Some(asst_node) = readable_endpoints.get(&edge.assistant_node_id)
                        else {
                            continue;
                        };
                        if user_node.created_at > as_of || asst_node.created_at > as_of {
                            continue;
                        }
                        if is_self_echo_turn(user_node, &query, as_of, exclude_session_id.as_deref())
                        {
                            continue;
                        }
                        let user_session = extract_node_session_id(&user_node.meta_json);
                        let asst_session = extract_node_session_id(&asst_node.meta_json);
                        if exclude_session_id.as_deref().is_some_and(|ex_sid| {
                            user_session.as_deref() == Some(ex_sid)
                                || asst_session.as_deref() == Some(ex_sid)
                        }) {
                            continue;
                        }
                        if !seen_pairs.insert((user_node.id.clone(), asst_node.id.clone())) {
                            continue;
                        }
                        let user_score = decision_candidate_scores
                            .get(&user_node.id)
                            .copied()
                            .unwrap_or(0.0);
                        let asst_score = decision_candidate_scores
                            .get(&asst_node.id)
                            .copied()
                            .unwrap_or(0.0);
                        let score = user_score.max(asst_score);
                        let created_at = user_node.created_at;
                        tentative_decision_rows.push((
                            TentativeDecisionEntry {
                                stance: edge.stance.to_owned(),
                                arrow_id: edge.arrow_id.clone(),
                                status: "proposed".to_owned(),
                                confidence: edge.confidence,
                                rationale: edge.rationale,
                                classifier_model: edge.classifier_model,
                                user_node_id: user_node.id.clone(),
                                user_trigger: trim_excerpt_max_chars(&user_node.content, 160),
                                assistant_node_id: asst_node.id.clone(),
                                assistant_excerpt: trim_excerpt_max_chars(&asst_node.content, 480),
                                model: super::posture::extract_node_model(asst_node),
                                created_at,
                                date_iso: super::routing::format_epoch_ms_iso_date(created_at),
                                session_id: user_session.or(asst_session),
                                score,
                            },
                            edge.arrow_id,
                            normalize_dedup_content(&asst_node.content),
                        ));
                    }
                }
            }
            tentative_decision_rows.sort_by(|a, b| {
                b.0.score
                    .total_cmp(&a.0.score)
                    .then_with(|| b.0.confidence.total_cmp(&a.0.confidence))
                    .then_with(|| b.0.created_at.cmp(&a.0.created_at))
                    .then_with(|| a.0.user_node_id.cmp(&b.0.user_node_id))
                    .then_with(|| a.0.assistant_node_id.cmp(&b.0.assistant_node_id))
            });
            let mut seen_tent_users: BTreeSet<String> = BTreeSet::new();
            let mut seen_tent_broadcasts: BTreeMap<(String, String), Vec<i64>> = BTreeMap::new();
            let mut deduped_tentative: Vec<(TentativeDecisionEntry, String)> =
                Vec::with_capacity(tentative_decision_rows.len());
            for (entry, arrow_id, norm_asst) in tentative_decision_rows {
                if !seen_tent_users.insert(entry.user_node_id.clone()) {
                    continue;
                }
                if !norm_asst.is_empty() {
                    let key = (entry.stance.clone(), norm_asst);
                    let timestamps = seen_tent_broadcasts.entry(key).or_default();
                    if timestamps
                        .iter()
                        .any(|&ts| entry.created_at.abs_diff(ts) <= SESSION_TURN_DEDUP_WINDOW_MS)
                    {
                        continue;
                    }
                    timestamps.push(entry.created_at);
                }
                deduped_tentative.push((entry, arrow_id));
            }
            let mut tentative_decision_rows = deduped_tentative;
            tentative_decision_rows.truncate(6);
            if lens == TopologyLens::Lineage {
                tentative_decision_rows.sort_by(|a, b| {
                    a.0.created_at
                        .cmp(&b.0.created_at)
                        .then_with(|| a.0.user_node_id.cmp(&b.0.user_node_id))
                        .then_with(|| a.0.assistant_node_id.cmp(&b.0.assistant_node_id))
                });
            }

            // Match up to 6 visible `dpo_pairs` contrasts tied to relevant memes, canon nodes,
            // prompt quotes, or human/tentative conversational decisions in this neighborhood.
            let mut dpo_subjects: Vec<String> = relevant_memes.iter().cloned().collect();
            for item in &live_canon {
                dpo_subjects.push(item.node_id.clone());
                if let Some(pid) = &item.parent_id {
                    if snapshot.readable_node_at(pid, as_of).is_some() {
                        dpo_subjects.push(pid.clone());
                    }
                }
            }
            for item in &prompt_quotes {
                dpo_subjects.push(item.node_id.clone());
            }
            for (item, _) in &decision_rows {
                dpo_subjects.push(item.user_node_id.clone());
                dpo_subjects.push(item.assistant_node_id.clone());
            }
            for (item, _) in &tentative_decision_rows {
                dpo_subjects.push(item.user_node_id.clone());
                dpo_subjects.push(item.assistant_node_id.clone());
            }
            dpo_subjects.sort();
            dpo_subjects.dedup();
            let mut dpo_contrasts = Vec::new();
            if !dpo_subjects.is_empty() {
                let placeholders = (1..=dpo_subjects.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let as_of_param = dpo_subjects.len() + 1;
                let sql = format!(
                    "SELECT d.id, d.meme_or_node_id, d.signal_source, d.preferred_text, \
                            d.rejected_text, d.weight \
                     FROM dpo_pairs d \
                     LEFT JOIN node_effective_visibility ev ON ev.node_id = d.meme_or_node_id \
                     WHERE d.meme_or_node_id IN ({placeholders}) \
                       AND d.created_at <= ?{as_of_param} \
                       AND COALESCE(ev.effective_visibility, 'public') <> 'vault_only' \
                     ORDER BY d.weight DESC, d.created_at DESC, d.id ASC LIMIT 24"
                );
                let mut stmt = conn.prepare(&sql)?;
                let mut bound_vals: Vec<rusqlite::types::Value> = dpo_subjects
                    .iter()
                    .map(|s| rusqlite::types::Value::Text(s.clone()))
                    .collect();
                bound_vals.push(rusqlite::types::Value::Integer(as_of));
                let rows = stmt.query_map(params_from_iter(bound_vals.iter()), |r| {
                    Ok(BriefDpoContrast {
                        pair_id: r.get(0)?,
                        subject_id: r.get(1)?,
                        signal_source: r.get(2)?,
                        preferred_text: excerpt(&r.get::<_, String>(3)?, 200),
                        rejected_text: excerpt(&r.get::<_, String>(4)?, 200),
                        weight: r.get(5)?,
                    })
                })?;
                let mut seen_dpo_keys = BTreeSet::new();
                for row in rows {
                    let contrast = row?;
                    if seen_dpo_keys
                        .insert((contrast.subject_id.clone(), contrast.preferred_text.clone()))
                    {
                        dpo_contrasts.push(contrast);
                        if dpo_contrasts.len() >= 6 {
                            break;
                        }
                    }
                }
            }

            let mut watermark_nodes: BTreeSet<String> = BTreeSet::new();
            for item in &live_canon {
                watermark_nodes.insert(item.node_id.clone());
            }
            for item in &working_syntheses {
                watermark_nodes.insert(item.node_id.clone());
            }
            watermark_nodes.extend(relevant_memes.iter().cloned());
            for item in &open_tensions {
                watermark_nodes.insert(item.source_id.clone());
                watermark_nodes.insert(item.target_id.clone());
            }
            for item in &tentative_pivots {
                watermark_nodes.insert(item.newer_node_id.clone());
                watermark_nodes.insert(item.superseded_node_id.clone());
                active_subgraph_arrows.insert(item.arrow_id.clone());
            }
            for item in &prompt_quotes {
                watermark_nodes.insert(item.node_id.clone());
            }
            for (item, arrow_id) in &decision_rows {
                watermark_nodes.insert(item.user_node_id.clone());
                watermark_nodes.insert(item.assistant_node_id.clone());
                active_subgraph_arrows.insert(arrow_id.clone());
            }
            for (item, arrow_id) in &tentative_decision_rows {
                watermark_nodes.insert(item.user_node_id.clone());
                watermark_nodes.insert(item.assistant_node_id.clone());
                active_subgraph_arrows.insert(arrow_id.clone());
            }
            let subgraph_watermark = compute_subgraph_watermark(
                &watermark_nodes,
                &active_subgraph_arrows,
                voice.taste_watermark.as_deref(),
            );

            let mut anchor_ids = relevant_memes.clone();
            for item in &live_canon {
                anchor_ids.insert(item.node_id.clone());
            }
            for item in &working_syntheses {
                anchor_ids.insert(item.node_id.clone());
            }
            for item in &tentative_pivots {
                anchor_ids.insert(item.newer_node_id.clone());
                anchor_ids.insert(item.superseded_node_id.clone());
            }
            for item in &prompt_quotes {
                anchor_ids.insert(item.node_id.clone());
            }
            for (item, _) in &decision_rows {
                anchor_ids.insert(item.user_node_id.clone());
                anchor_ids.insert(item.assistant_node_id.clone());
            }
            for (item, _) in &tentative_decision_rows {
                anchor_ids.insert(item.user_node_id.clone());
                anchor_ids.insert(item.assistant_node_id.clone());
            }
            let cached_distillation = find_valid_cached_distillation(
                conn,
                &anchor_ids,
                &subgraph_watermark,
                as_of,
                &snapshot,
            )?;

            let mut inbox_region_ids: BTreeSet<String> = relevant_memes.clone();
            for item in &live_canon {
                inbox_region_ids.insert(item.node_id.clone());
                if let Some(pid) = &item.parent_id {
                    inbox_region_ids.insert(pid.clone());
                }
            }
            for item in &working_syntheses {
                inbox_region_ids.insert(item.node_id.clone());
            }
            for item in &active_memes {
                inbox_region_ids.insert(item.meme_id.clone());
            }
            for item in &tentative_pivots {
                inbox_region_ids.insert(item.newer_node_id.clone());
                inbox_region_ids.insert(item.superseded_node_id.clone());
                inbox_region_ids.insert(item.arrow_id.clone());
            }
            for item in &prompt_quotes {
                inbox_region_ids.insert(item.node_id.clone());
            }
            for (item, arrow_id) in &decision_rows {
                inbox_region_ids.insert(item.user_node_id.clone());
                inbox_region_ids.insert(item.assistant_node_id.clone());
                inbox_region_ids.insert(arrow_id.clone());
            }
            for (item, arrow_id) in &tentative_decision_rows {
                inbox_region_ids.insert(item.user_node_id.clone());
                inbox_region_ids.insert(item.assistant_node_id.clone());
                inbox_region_ids.insert(arrow_id.clone());
            }
            let mut subconscious_inbox =
                super::memome::surface_region_inbox_in_conn(conn, &inbox_region_ids, 16)?;
            subconscious_inbox.retain(|item| item.created_at <= as_of);
            subconscious_inbox.truncate(8);

            let human_decisions: Vec<HumanDecisionEntry> =
                decision_rows.into_iter().map(|(entry, _)| entry).collect();
            let tentative_decisions: Vec<TentativeDecisionEntry> = tentative_decision_rows
                .into_iter()
                .map(|(entry, _)| entry)
                .collect();

            Ok(TopicBrief {
                query,
                abstained: live_canon.is_empty()
                    && open_tensions.is_empty()
                    && active_memes.is_empty()
                    && prompt_quotes.is_empty()
                    && working_syntheses.is_empty()
                    && tentative_pivots.is_empty()
                    && human_decisions.is_empty()
                    && tentative_decisions.is_empty(),
                slice_id,
                peer_slice_id,
                lens: lens.as_str().to_owned(),
                as_of,
                subgraph_watermark,
                cached_distillation,
                live_canon,
                working_syntheses,
                active_memes,
                open_tensions,
                peer_fault_lines,
                unbacked_claims,
                negative_space_signals: BriefNegativeSpace {
                    ghost_memes,
                    dpo_contrasts,
                },
                pivot_trail,
                tentative_pivots,
                chronology_findings,
                prompt_quotes,
                human_decisions,
                tentative_decisions,
                subconscious_inbox,
                voice_and_posture: voice,
            })
        })
        .map_err(McpToolError::from)
    }
}
