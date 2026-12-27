//! Deterministic, $0-LLM Graph Densification Engine (`v8::densify`).
//!
//! Densifies sparse historical vaults across four composable, fail-closed, idempotent passes:
//! 1. **Pass 1 — Host wrapper detection & optional soft-prune (`prune_wrappers`):**
//!    Detects readable `TurnUser` boilerplate injected by agent harnesses (`<SYSTEM_MESSAGE>`,
//!    `<environment_context>`, `[OUT-OF-BAND USER MESSAGE`, etc.), excludes them from semantic
//!    linking in all modes, and optionally marks `local_meta_json.ui_state = "pruned"` while
//!    purging their vector rows (never deleting immutable `nodes` rows).
//! 2. **Pass 2 — Historical `causal.replies_to` backfill (`backfill_replies_to`):**
//!    Chains consecutive non-pruned, non-shredded, non-`off_the_record` `TurnUser` turns within
//!    strict `(session_id, effective_visibility)` partitions using human-signed `canon`
//!    `causal.replies_to` arrows, respecting existing active or pruned tombstones and acyclic-DAG
//!    invariants.
//! 3. **Pass 3 — Local $0 Semantic `#meme` Auto-Linking (`wire_semantic_memes`):**
//!    Matches readable substantive `TurnUser`, `Block`, and human-stance-anchored `TurnAssistant`
//!    semantic vectors against clean, non-insulated readable `#meme` hubs in the active
//!    `nodes_semantic_vec` space, proposing up to `max_memes_per_node` `associative.tagged_with`
//!    arrows authored by `stet:autowire`.
//! 4. **Pass 4 — Topic-Episode Segmentation & Cross-Scope Mutual-kNN Backbone (`wire_mutual_knn`):**
//!    Segments `TurnUser` threads into topic episodes (splitting on >30 min gaps, cosine < 0.42,
//!    or 8 turns), caps per-document `Block` and per-session stance-anchored `TurnAssistant`
//!    anchors, and emits degree-bounded chronological (`newer -> older`)
//!    `associative.stet:semantic_bridge` proposals strictly across mutual-kNN cross-session /
//!    cross-document pairs while suppressing `±120s` broadcast duplicates.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::StoreError;

use super::autowire::is_stopword_meme_label;
use super::credo_prompts::is_micro_turn_node;
use super::embedding::{normalize_embedding_model_id, vector_from_blob, EMBEDDING_DIM};
use super::model::{ArrowRole, ArrowStatus, ArrowType, AuthorRole, NewArrow, NodeKind, Visibility};
use super::privacy::{is_off_the_record_local_meta, is_shredded_local_meta};
use super::protocol::upsert_witness_if_source_node_in_tx;
use super::retrieval::{
    extract_node_session_id, extract_node_turn_index, normalize_dedup_content,
    read_active_embedding_space, semantic_embedding_models, ACTIVE_HUMAN_PREFERENCE_TARGET_EXISTS,
    PRUNED_REPLY_TOMBSTONE_EXISTS, READABLE_PREDICATE,
};
use super::routing::is_opaque_filename_meme;
use super::signing::compute_arrow_id;
use super::{
    arrow_in_tx, endpoint_is_non_vault_only_in, ensure_derived_actor_in_tx,
    insert_arrow_returning_id_in_tx, insert_verified_acyclic_arrow_in_tx, merge_meta, now_ms,
    root_seed, stored_err, Vault,
};

/// Open associative predicate emitted by Pass 4 for cross-session / cross-document Mutual-kNN edges.
pub const PRED_SEMANTIC_BRIDGE: &str = "stet:semantic_bridge";

/// Default cosine similarity threshold for Pass 3 semantic `#meme` linking.
/// Calibrated on real-vault Leave-One-Out & sampled-precision audits (95%+ precision with
/// exemplar-centroid hybrid prototypes and `MIN_HYBRID_BARE_COS` guard).
pub const DEFAULT_MEME_SIM_THRESHOLD: f64 = 0.72;

/// Default cosine similarity threshold for Pass 4 Mutual-kNN bridging.
/// Calibrated safely (`+0.06`) above the empirically measured `0.66` Mutual-kNN precision cliff
/// (`93–100%` sampled cross-scope precision across `0.70–0.82`).
pub const DEFAULT_KNN_SIM_THRESHOLD: f64 = 0.72;

const AUTOWIRE_BOT_LABEL: &str = "stet:autowire";
const MIN_MEME_LINK_CHARS: usize = 40;
const MIN_TURN_EPISODE_CHARS: usize = 60;
const MIN_BLOCK_ANCHOR_CHARS: usize = 80;
const MIN_ASSISTANT_ANCHOR_CHARS: usize = 80;
const EPISODE_MAX_GAP_MS: i64 = 30 * 60 * 1_000;
const EPISODE_SPLIT_MIN_COS: f64 = 0.42;
const ARCHIVE_THREAD_MAX_GAP_MS: i64 = 5 * 60 * 1_000;
const ARCHIVE_THREAD_SPLIT_MIN_COS: f64 = 0.65;
const EPISODE_MAX_TURNS: usize = 8;
const MAX_BLOCKS_PER_ROOT_DOC: usize = 6;
const MAX_ASSISTANTS_PER_SESSION: usize = 6;
const DEFAULT_MAX_ANCHORS: usize = 12_000;
const MIN_MAX_ANCHORS: usize = 16;
const MAX_MAX_ANCHORS: usize = 24_000;
const MUTUAL_KNN_K: usize = 10;
const BROADCAST_DUP_WINDOW_MS: u64 = 120_000;
const MIN_PROTOTYPE_CANON_EXEMPLARS: usize = 2;
const HYBRID_MEME_BARE_WEIGHT: f64 = 0.55;
const HYBRID_MEME_CENTROID_WEIGHT: f64 = 0.45;
const MIN_HYBRID_BARE_COS: f64 = 0.55;

const HOST_WRAPPER_PREFIXES: &[&str] = &[
    "[OUT-OF-BAND USER MESSAGE",
    "[IMPORTANT: You are running as a scheduled cron",
    "[IMPORTANT: Background process",
    "[ASYNC DELEGATION BATCH COMPLETE",
    "<SYSTEM_MESSAGE>",
    "<CONTEXT_SUMMARY>",
    "<permissions instructions>",
    "<recommended_plugins>",
    "<environment_context>",
    "<system-reminder>",
    "<task-notification>",
    "<codex_delegation>",
    "<skill>",
    "<subagent_notification>",
    "<talker_agent_context>",
];

fn default_true() -> bool {
    true
}

/// Configuration for [`Vault::densify_graph`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DensifyGraphRequest {
    #[serde(default = "default_true")]
    pub backfill_replies_to: bool,
    #[serde(default = "default_true")]
    pub wire_semantic_memes: bool,
    #[serde(default = "default_true")]
    pub wire_mutual_knn: bool,
    #[serde(default)]
    pub prune_wrappers: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub meme_sim_threshold: Option<f64>,
    #[serde(default)]
    pub knn_sim_threshold: Option<f64>,
    #[serde(default)]
    pub max_memes_per_node: Option<usize>,
    #[serde(default)]
    pub max_knn_per_anchor: Option<usize>,
    #[serde(default)]
    pub limit: Option<usize>,
}

impl Default for DensifyGraphRequest {
    fn default() -> Self {
        Self {
            backfill_replies_to: true,
            wire_semantic_memes: true,
            wire_mutual_knn: true,
            prune_wrappers: false,
            dry_run: false,
            meme_sim_threshold: None,
            knn_sim_threshold: None,
            max_memes_per_node: None,
            max_knn_per_anchor: None,
            limit: None,
        }
    }
}

/// Summary statistics produced by [`Vault::densify_graph`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DensifyGraphOutcome {
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_embedding_space: Option<String>,
    pub scanned_nodes: usize,
    pub eligible_nodes: usize,
    pub skipped_noise_nodes: usize,
    pub wrappers_found: usize,
    pub wrappers_pruned: usize,
    pub replies_to_created: usize,
    pub episodes_built: usize,
    pub semantic_meme_arrows: usize,
    pub mutual_knn_arrows: usize,
    pub newly_connected_nodes: usize,
}

enum DensifyMode<'a, 'tx> {
    DryRun(&'a Connection),
    Commit(&'a Transaction<'tx>),
}

impl<'a, 'tx> DensifyMode<'a, 'tx> {
    fn conn(&self) -> &Connection {
        match self {
            Self::DryRun(conn) => conn,
            Self::Commit(tx) => tx,
        }
    }

    fn as_tx(&self) -> Option<&Transaction<'tx>> {
        match self {
            Self::DryRun(_) => None,
            Self::Commit(tx) => Some(tx),
        }
    }
}

#[derive(Clone, Debug)]
struct ScannedContentNode {
    id: String,
    kind: NodeKind,
    parent_id: Option<String>,
    content: String,
    char_len: usize,
    created_at: i64,
    session_id: Option<String>,
    host: Option<String>,
    vec: Option<Vec<f32>>,
}

#[derive(Clone, Debug)]
struct SessionTurnRow {
    id: String,
    created_at: i64,
    turn_index: Option<i64>,
}

#[derive(Clone, Debug)]
struct CleanMeme {
    id: String,
    bare_vec: Vec<f32>,
    hybrid_vec: Option<Vec<f32>>,
}

#[derive(Clone, Debug)]
struct KnnAnchor {
    id: String,
    scope: String,
    is_block: bool,
    created_at: i64,
    norm_content: String,
    vec: Vec<f32>,
}

fn json_flag_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n
            .as_i64()
            .map(|v| v != 0)
            .or_else(|| n.as_u64().map(|v| v != 0))
            .or_else(|| n.as_f64().map(|v| v != 0.0 && !v.is_nan()))
            .unwrap_or(true),
        _ => true,
    }
}

pub(crate) fn is_host_wrapper_content(content: &str) -> bool {
    let trimmed = content.trim();
    HOST_WRAPPER_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
}

/// True for synthetic bulk-archive session buckets (e.g., monthly Twitter archive imports
/// `host = "twitter"` / `session_id = "twitter_YYYY-MM"`) where chronologically adjacent posts
/// are independent items rather than turns in a continuous dialogue.
pub(crate) fn is_synthetic_archive_session(host: Option<&str>, session_id: Option<&str>) -> bool {
    if host.is_some_and(|h| h.trim().eq_ignore_ascii_case("twitter")) {
        return true;
    }
    session_id.is_some_and(|s| s.trim().to_ascii_lowercase().starts_with("twitter_"))
}

fn is_bare_skill_invocation(trimmed: &str) -> bool {
    trimmed.starts_with("[$")
        && trimmed.lines().count() <= 2
        && trimmed.chars().count() <= 240
        && trimmed
            .rsplit_once("SKILL.md)")
            .is_some_and(|(_, tail)| tail.trim().chars().count() < MIN_MEME_LINK_CHARS)
}

fn is_crawler_finding_meta(meta: Option<&Value>, local_meta: Option<&Value>) -> bool {
    if let Some(m) = meta {
        if m.get("stet_role").and_then(Value::as_str) == Some("crawler_finding") {
            return true;
        }
        if m.get("crawler_species")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
        if m.get("crawler_finding").is_some_and(json_flag_truthy) {
            return true;
        }
    }
    if let Some(lm) = local_meta {
        if lm.get("crawler_finding").is_some_and(json_flag_truthy) {
            return true;
        }
    }
    false
}

fn is_l2_burst_meta(kind: NodeKind, meta: Option<&Value>) -> bool {
    if meta
        .and_then(|m| m.get("snapshot_role"))
        .and_then(Value::as_str)
        == Some("l2_burst")
    {
        return true;
    }
    kind == NodeKind::Snapshot
        && meta
            .and_then(|m| m.get("snapshot_role"))
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("l2_burst"))
}

fn is_link_only_stub(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    let stripped = lower.trim_start_matches(['*', '_', '-', '>', ' ']);
    stripped.starts_with("see also:") || stripped.starts_with("related:")
}

fn is_code_like_line(raw_line: &str) -> bool {
    let t = raw_line.trim();
    if t.is_empty() {
        return false;
    }
    // Preserve Markdown table rows (`| col1 | col2 |` and `|---|---|`) as prose/structured notes.
    if t.starts_with('|') && t.ends_with('|') {
        return false;
    }
    if raw_line.starts_with("    ") || raw_line.starts_with('\t') {
        return true;
    }
    if t.starts_with("```")
        || t.starts_with("$ ")
        || t.starts_with(">>> ")
        || t.starts_with("diff --git")
        || t.starts_with("@@ ")
        || t.starts_with("+++ ")
        || t.starts_with("--- ")
        || t.starts_with("Traceback (most recent")
        || t.starts_with("error[E")
        || t.starts_with("warning:")
        || t.starts_with("ERROR ")
        || t.starts_with("WARN ")
        || t.starts_with("INFO ")
        || t.starts_with("DEBUG ")
        || t.starts_with("//")
        || t.starts_with("/*")
        || t.starts_with("*/")
        || t.starts_with("import ")
        || t.starts_with("export ")
        || t.starts_with("const ")
        || t.starts_with("let ")
        || t.starts_with("var ")
        || t.starts_with("fn ")
        || t.starts_with("pub fn ")
        || t.starts_with("pub struct ")
        || t.starts_with("struct ")
        || t.starts_with("impl ")
        || t.starts_with("def ")
        || t.starts_with("class ")
        || t.starts_with("use ")
        || t.starts_with("#include")
        || t.starts_with("SELECT ")
        || t.starts_with("INSERT ")
        || t.starts_with("UPDATE ")
        || t.starts_with("DELETE ")
        || t.starts_with("CREATE TABLE")
    {
        return true;
    }
    if (t.starts_with("from ") && t.contains(" import "))
        || (t.starts_with("at ") && (t.contains('(') || t.contains(':')))
        || (t.starts_with("return ") && (t.ends_with(';') || t.contains('(')))
    {
        return true;
    }
    if t.ends_with('{') || t.ends_with('}') || t == "}," || t == "]," {
        return true;
    }
    // Treat trailing `;` as code only when paired with syntactic code tokens, avoiding false
    // positives on human prose that uses semicolons as clause separators.
    if t.ends_with(';')
        && (t.contains('=')
            || t.contains('(')
            || t.contains(')')
            || t.contains('{')
            || t.contains('}')
            || t.contains("::")
            || t.contains("->")
            || t.contains("=>"))
    {
        return true;
    }
    if t.starts_with('"') && t.contains("\":") {
        return true;
    }
    if t.contains("::")
        || t.contains("=>")
        || t.contains("===")
        || t.contains("!=")
        || t.contains("&&")
        || t.contains("||")
    {
        return true;
    }
    let mut code_syms = 0usize;
    let mut total = 0usize;
    for ch in t.chars() {
        if !ch.is_whitespace() {
            total += 1;
            if matches!(
                ch,
                '{' | '}' | '[' | ']' | ';' | '=' | '<' | '>' | '|' | '\\' | '^' | '~' | '`'
            ) {
                code_syms += 1;
            }
        }
    }
    total >= 8 && code_syms * 100 >= total * 22
}

fn is_high_code_ratio_log(trimmed: &str) -> bool {
    let non_empty: Vec<&str> = trimmed.lines().filter(|l| !l.trim().is_empty()).collect();
    if non_empty.len() < 2 {
        return false;
    }
    let code_lines = non_empty.iter().filter(|l| is_code_like_line(l)).count();
    code_lines * 10 >= non_empty.len() * 4
}

pub(crate) fn is_noise_content_node(
    kind: NodeKind,
    content: &str,
    meta_json: &str,
    local_meta_json: &str,
    meta: Option<&Value>,
    local_meta: Option<&Value>,
) -> bool {
    if is_crawler_finding_meta(meta, local_meta) || is_l2_burst_meta(kind, meta) {
        return true;
    }
    if kind == NodeKind::TurnUser && is_micro_turn_node(content, meta_json, local_meta_json) {
        return true;
    }
    let trimmed = content.trim();
    if trimmed.is_empty() || is_host_wrapper_content(trimmed) || is_bare_skill_invocation(trimmed) {
        return true;
    }
    if !trimmed.contains('\n') && trimmed.starts_with('#') {
        return true;
    }
    if is_link_only_stub(trimmed) {
        return true;
    }
    if trimmed.starts_with("```") {
        return true;
    }
    if is_high_code_ratio_log(trimmed) {
        return true;
    }
    trimmed.chars().count() < MIN_MEME_LINK_CHARS
}

pub(crate) fn is_excluded_meme_label(label: &str) -> bool {
    let trimmed = label.trim().trim_start_matches('#').trim();
    if trimmed.is_empty() {
        return true;
    }
    if is_stopword_meme_label(trimmed) || is_opaque_filename_meme(trimmed) {
        return true;
    }
    // Exclude code/bracket syntax artifacts (e.g. `dispatch [:process-nostr-response ...]`) and
    // purely numeric/punctuation tuples (e.g. `254, 267`, `226,234`).
    if trimmed.contains('[')
        || trimmed.contains(']')
        || trimmed.contains('{')
        || trimmed.contains('}')
        || trimmed.contains("::")
        || !trimmed.chars().any(char::is_alphabetic)
    {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".md") || trimmed.contains('/') {
        return true;
    }
    let bytes = trimmed.as_bytes();
    // Exclude Nostr single-letter tag tuple artifacts — both comma-separated (`e, event-id`,
    // `g, geohash`) and space-separated protocol field descriptors (`r relay`, `p pubkey`,
    // `e event-id`, `g geohash`, `r relay-url`) while keeping literary titles like `i, robot`
    // and `i ching`.
    if bytes.len() >= 3
        && matches!(
            bytes[0].to_ascii_lowercase(),
            b'e' | b'p' | b'r' | b'g' | b'd' | b't' | b'a'
        )
        && bytes[1] == b','
    {
        return true;
    }
    if bytes.len() >= 3
        && matches!(
            bytes[0].to_ascii_lowercase(),
            b'e' | b'p' | b'r' | b'g' | b'd' | b't' | b'a'
        )
        && bytes[1] == b' '
    {
        let rest = lower[2..].trim();
        if matches!(
            rest,
            "event-id" | "pubkey" | "relay" | "relay-url" | "geohash" | "identifier"
        ) {
            return true;
        }
    }
    if bytes.len() >= 5 && &bytes[0..3] == b"202" && bytes[3].is_ascii_digit() && bytes[4] == b'-' {
        return true;
    }
    false
}

pub(crate) fn unit_normalize_vec(raw: &[f32]) -> Option<Vec<f32>> {
    if raw.len() != EMBEDDING_DIM {
        return None;
    }
    let mut sum_sq = 0.0_f64;
    for &x in raw {
        let xf = f64::from(x);
        if !xf.is_finite() {
            return None;
        }
        sum_sq += xf * xf;
    }
    if sum_sq <= 1e-18 {
        return None;
    }
    let inv = 1.0 / sum_sq.sqrt();
    Some(raw.iter().map(|&x| (f64::from(x) * inv) as f32).collect())
}

pub(crate) fn unit_normalize_mean(vecs: &[&[f32]]) -> Option<Vec<f32>> {
    let dim = vecs.first()?.len();
    if dim == 0 {
        return None;
    }
    let mut acc = vec![0.0_f64; dim];
    let mut count = 0usize;
    for v in vecs {
        if v.len() != dim {
            continue;
        }
        for (slot, &val) in acc.iter_mut().zip(v.iter()) {
            let f = f64::from(val);
            if !f.is_finite() {
                return None;
            }
            *slot += f;
        }
        count += 1;
    }
    if count == 0 {
        return None;
    }
    let inv_n = 1.0 / (count as f64);
    let mut sum_sq = 0.0_f64;
    for slot in &mut acc {
        *slot *= inv_n;
        sum_sq += *slot * *slot;
    }
    if sum_sq <= 1e-18 {
        return None;
    }
    let inv_norm = 1.0 / sum_sq.sqrt();
    Some(acc.into_iter().map(|x| (x * inv_norm) as f32).collect())
}

fn unit_normalize_blend(a: &[f32], wa: f64, b: &[f32], wb: f64) -> Option<Vec<f32>> {
    if a.len() != b.len() || a.is_empty() {
        return None;
    }
    let mut acc = Vec::with_capacity(a.len());
    let mut sum_sq = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let v = wa * f64::from(x) + wb * f64::from(y);
        if !v.is_finite() {
            return None;
        }
        acc.push(v);
        sum_sq += v * v;
    }
    if sum_sq <= 1e-18 {
        return None;
    }
    let inv = 1.0 / sum_sq.sqrt();
    Some(acc.into_iter().map(|v| (v * inv) as f32).collect())
}

#[inline]
pub(crate) fn dot_product(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut s0 = 0.0_f32;
    let mut s1 = 0.0_f32;
    let mut s2 = 0.0_f32;
    let mut s3 = 0.0_f32;
    let mut a_chunks = a.chunks_exact(4);
    let mut b_chunks = b.chunks_exact(4);
    for (ac, bc) in a_chunks.by_ref().zip(b_chunks.by_ref()) {
        s0 += ac[0] * bc[0];
        s1 += ac[1] * bc[1];
        s2 += ac[2] * bc[2];
        s3 += ac[3] * bc[3];
    }
    let mut acc = f64::from(s0 + s1) + f64::from(s2 + s3);
    for (&x, &y) in a_chunks.remainder().iter().zip(b_chunks.remainder().iter()) {
        acc += f64::from(x) * f64::from(y);
    }
    if acc.is_finite() {
        acc.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn unordered_pair(a: &str, b: &str) -> (String, String) {
    if a <= b {
        (a.to_owned(), b.to_owned())
    } else {
        (b.to_owned(), a.to_owned())
    }
}

#[inline]
fn is_better_neighbor(cos_a: f64, id_a: &str, cos_b: f64, id_b: &str) -> bool {
    match cos_a.total_cmp(&cos_b) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => id_a < id_b,
    }
}

fn insert_top_k(
    list: &mut Vec<(f64, usize)>,
    cos: f64,
    other: usize,
    anchors: &[KnnAnchor],
    k: usize,
) {
    if k == 0 {
        return;
    }
    if list.len() == k {
        let (last_cos, last_idx) = list[k - 1];
        if !is_better_neighbor(cos, &anchors[other].id, last_cos, &anchors[last_idx].id) {
            return;
        }
    }
    let pos = list.partition_point(|&(c, idx)| {
        is_better_neighbor(c, &anchors[idx].id, cos, &anchors[other].id)
    });
    if pos < k {
        list.insert(pos, (cos, other));
        if list.len() > k {
            list.pop();
        }
    }
}

fn would_cycle_in_adj(adj: &BTreeMap<String, Vec<String>>, source: &str, target: &str) -> bool {
    if source == target {
        return true;
    }
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    visited.insert(target);
    queue.push_back(target);
    while let Some(cur) = queue.pop_front() {
        if cur == source {
            return true;
        }
        if let Some(nexts) = adj.get(cur) {
            for nxt in nexts {
                if visited.insert(nxt.as_str()) {
                    queue.push_back(nxt.as_str());
                }
            }
        }
    }
    false
}

pub(crate) fn compute_expected_arrow_id(input: &NewArrow) -> Result<String, StoreError> {
    let base = match &input.rationale {
        Some(r) => json!({ "rationale": r }),
        None => json!({}),
    };
    let merged_meta = merge_meta(base, input.meta_json.as_deref())?;
    Ok(compute_arrow_id(input, &merged_meta))
}

fn sort_session_partition(turns: &mut [SessionTurnRow]) {
    let zero_count = turns.iter().filter(|t| t.turn_index == Some(0)).count();
    let use_turn_index_primary = turns.iter().all(|t| t.turn_index.is_some_and(|v| v > 0))
        || (zero_count <= 1 && turns.iter().all(|t| t.turn_index.is_some_and(|v| v >= 0)));

    if use_turn_index_primary {
        turns.sort_by(|a, b| {
            a.turn_index
                .unwrap_or(i64::MAX)
                .cmp(&b.turn_index.unwrap_or(i64::MAX))
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });
    } else {
        turns.sort_by(|a, b| {
            let ta = a.turn_index.filter(|&v| v > 0).unwrap_or(i64::MAX);
            let tb = b.turn_index.filter(|&v| v > 0).unwrap_or(i64::MAX);
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| ta.cmp(&tb))
                .then_with(|| a.id.cmp(&b.id))
        });
    }
}

/// Single-pass fail-closed bulk load of unit-normalized semantic vectors for `needed_ids`.
/// Only decodes rows whose `node_id` is in `needed_ids` (already filtered by `READABLE_PREDICATE`
/// and verified in `v8_embedding_meta` for `expected_space`), avoiding O(N) individual `vec0`
/// point-lookups on 39k-node vaults while never touching private or unattributed embeddings.
pub(crate) fn load_semantic_vecs_bulk_for_readable_ids(
    conn: &Connection,
    needed_ids: &HashSet<String>,
    expected_space: &str,
    embed_models: &BTreeMap<String, String>,
) -> Result<HashMap<String, Vec<f32>>, StoreError> {
    if needed_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut verified_needed: HashSet<&str> = HashSet::with_capacity(needed_ids.len());
    for nid in needed_ids {
        let Some(model) = embed_models.get(nid) else {
            continue;
        };
        if normalize_embedding_model_id(model) == expected_space {
            verified_needed.insert(nid.as_str());
        }
    }
    if verified_needed.is_empty() {
        return Ok(HashMap::new());
    }
    let mut out = HashMap::with_capacity(verified_needed.len().min(65_536));
    let mut stmt = conn.prepare("SELECT node_id, embedding FROM nodes_semantic_vec")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let nid: String = row.get(0)?;
        if !verified_needed.contains(nid.as_str()) {
            continue;
        }
        let blob: Vec<u8> = row.get(1)?;
        if let Some(arr) = vector_from_blob(&blob) {
            if let Some(unit) = unit_normalize_vec(&arr) {
                out.insert(nid, unit);
            }
        }
    }
    Ok(out)
}

fn has_any_readable_semantic_vec(
    conn: &Connection,
    expected_space: &str,
    embed_models: &BTreeMap<String, String>,
) -> Result<bool, StoreError> {
    let sql = format!(
        "SELECT m.node_id, m.model FROM v8_embedding_meta m \
         JOIN nodes n ON n.id = m.node_id \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE {READABLE_PREDICATE}"
    );
    let mut meta_stmt = conn.prepare(&sql)?;
    let mut readable_attributed: HashSet<String> = HashSet::new();
    let rows = meta_stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (nid, model) = row?;
        if normalize_embedding_model_id(&model) == expected_space
            && embed_models
                .get(&nid)
                .is_some_and(|m| normalize_embedding_model_id(m) == expected_space)
        {
            readable_attributed.insert(nid);
        }
    }
    if readable_attributed.is_empty() {
        return Ok(false);
    }
    let mut stmt = conn.prepare("SELECT node_id, embedding FROM nodes_semantic_vec")?;
    let mut vec_rows = stmt.query([])?;
    while let Some(row) = vec_rows.next()? {
        let nid: String = row.get(0)?;
        if !readable_attributed.contains(&nid) {
            continue;
        }
        let blob: Vec<u8> = row.get(1)?;
        if let Some(arr) = vector_from_blob(&blob) {
            if unit_normalize_vec(&arr).is_some() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Post-batch cycle sweep over active `proposed` acyclic (`causal`/`structural`/`compilation`)
/// arrows. Equivalent to running `prune_conflicting_proposed_acyclic_arrows_in_tx` per inserted
/// canon arrow, but executes in O(E + P * (V + E_comp)) instead of O(N * E) when backfilling
/// thousands of historical `replies_to` arrows in a single transaction.
fn prune_cyclic_proposed_acyclic_arrows_in_tx(tx: &Transaction<'_>) -> Result<usize, StoreError> {
    let edges: Vec<(String, String, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT id, source_id, target_id, status FROM arrows \
             WHERE status <> 'pruned' AND role IN ('causal','structural','compilation') \
             ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let proposed: Vec<(String, String, String)> = edges
        .iter()
        .filter(|(_, _, _, st)| st == "proposed")
        .map(|(id, src, dst, _)| (id.clone(), src.clone(), dst.clone()))
        .collect();
    if proposed.is_empty() {
        return Ok(0);
    }
    let mut forward: HashMap<&str, Vec<(&str, &str)>> = HashMap::new();
    for (id, from, to, _) in &edges {
        forward
            .entry(from.as_str())
            .or_default()
            .push((to.as_str(), id.as_str()));
    }
    let mut pruned_ids: HashSet<String> = HashSet::new();
    let mut pruned_count = 0usize;
    for (pid, pfrom, pto) in &proposed {
        if pruned_ids.contains(pid) {
            continue;
        }
        // If `pfrom` is reachable from `pto` in the remaining non-pruned acyclic graph, then
        // `(pfrom -> pto)` participates in a cycle and must be pruned.
        let mut visited: HashSet<&str> = HashSet::new();
        let mut q: VecDeque<&str> = VecDeque::new();
        visited.insert(pto.as_str());
        q.push_back(pto.as_str());
        let mut cyclic = false;
        while let Some(cur) = q.pop_front() {
            if cur == pfrom.as_str() {
                cyclic = true;
                break;
            }
            if let Some(nexts) = forward.get(cur) {
                for &(nxt, eid) in nexts {
                    if pruned_ids.contains(eid) {
                        continue;
                    }
                    if visited.insert(nxt) {
                        q.push_back(nxt);
                    }
                }
            }
        }
        if cyclic {
            pruned_count += tx.execute(
                "UPDATE arrows SET status = 'pruned', weight = -1.0 \
                 WHERE id = ?1 AND status = 'proposed'",
                params![pid],
            )?;
            pruned_ids.insert(pid.clone());
        }
    }
    Ok(pruned_count)
}

fn resolve_autowire_bot_pubkey(
    mode: &DensifyMode<'_, '_>,
    cache: &mut Option<Option<String>>,
) -> Result<Option<String>, StoreError> {
    if let Some(cached) = cache {
        return Ok(cached.clone());
    }
    let resolved = match mode {
        DensifyMode::Commit(tx) => {
            let actor = ensure_derived_actor_in_tx(tx, AuthorRole::Bot, AUTOWIRE_BOT_LABEL)?;
            Some(actor.pubkey)
        }
        DensifyMode::DryRun(conn) => {
            let (operator, _) = root_seed(conn)?;
            conn.query_row(
                "SELECT pubkey FROM actors \
                 WHERE key_origin = 'derived_child' AND operator_key = ?1 \
                   AND author_role = 'bot' AND display_name = ?2 \
                 ORDER BY created_at, pubkey LIMIT 1",
                params![operator, AUTOWIRE_BOT_LABEL],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        }
    };
    *cache = Some(resolved.clone());
    Ok(resolved)
}

fn densify_graph_in_mode(
    mode: &DensifyMode<'_, '_>,
    request: &DensifyGraphRequest,
) -> Result<DensifyGraphOutcome, StoreError> {
    let conn = mode.conn();
    let now = now_ms();
    let mut outcome = DensifyGraphOutcome {
        dry_run: request.dry_run,
        ..DensifyGraphOutcome::default()
    };

    // ---- Step 1: Single readable scan of `TurnUser`, `Block`, and stance-anchored `TurnAssistant` ----
    let mut wrapper_rows: Vec<(String, String)> = Vec::new();
    let mut wrapper_ids: BTreeSet<String> = BTreeSet::new();
    let mut eligible_nodes: Vec<ScannedContentNode> = Vec::new();

    {
        let sql = format!(
            "SELECT n.id, n.kind, n.parent_id, n.content, n.meta_json, n.local_meta_json, n.created_at \
             FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE ( \
                 n.kind IN ('turn_user', 'block') \
                 OR ( \
                   n.kind = 'turn_assistant' \
                   AND {ACTIVE_HUMAN_PREFERENCE_TARGET_EXISTS} \
                 ) \
               ) \
               AND {READABLE_PREDICATE} \
             ORDER BY n.created_at DESC, n.id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                NodeKind::from_stored(&r.get::<_, String>(1)?).map_err(stored_err)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
            ))
        })?;

        for row in rows {
            let (id, kind, parent_id, content, meta_json, local_meta_json, created_at) = row?;
            outcome.scanned_nodes += 1;

            if kind == NodeKind::TurnUser && is_host_wrapper_content(&content) {
                wrapper_ids.insert(id.clone());
                wrapper_rows.push((id, local_meta_json));
                outcome.skipped_noise_nodes += 1;
                continue;
            }

            let meta = serde_json::from_str::<Value>(&meta_json).ok();
            let local_meta = serde_json::from_str::<Value>(&local_meta_json).ok();
            if is_noise_content_node(
                kind,
                &content,
                &meta_json,
                &local_meta_json,
                meta.as_ref(),
                local_meta.as_ref(),
            ) {
                outcome.skipped_noise_nodes += 1;
                continue;
            }

            let char_len = content.trim().chars().count();
            let session_id = extract_node_session_id(meta.as_ref());
            let host = meta
                .as_ref()
                .and_then(|m| {
                    m.get("host").and_then(Value::as_str).or_else(|| {
                        m.get("dsh")
                            .and_then(|d| d.get("host"))
                            .and_then(Value::as_str)
                    })
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            eligible_nodes.push(ScannedContentNode {
                id,
                kind,
                parent_id,
                content,
                char_len,
                created_at,
                session_id,
                host,
                vec: None,
            });
        }
    }

    outcome.wrappers_found = wrapper_rows.len();
    outcome.eligible_nodes = eligible_nodes.len();

    // ---- Pass 1: Optional soft-prune of host wrapper `TurnUser` nodes ---------------------
    if request.prune_wrappers {
        if let Some(tx) = mode.as_tx() {
            for (wrapper_id, local_meta_json) in &wrapper_rows {
                if !endpoint_is_non_vault_only_in(tx, wrapper_id, true)? {
                    continue;
                }
                let mut obj = serde_json::from_str::<Value>(local_meta_json)
                    .ok()
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                obj.insert("ui_state".to_owned(), Value::String("pruned".to_owned()));
                let updated_local = Value::Object(obj).to_string();
                tx.execute(
                    "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                    params![updated_local, wrapper_id],
                )?;
                tx.execute(
                    "DELETE FROM nodes_vec WHERE node_id = ?1",
                    params![wrapper_id],
                )?;
                tx.execute(
                    "DELETE FROM nodes_semantic_vec WHERE node_id = ?1",
                    params![wrapper_id],
                )?;
                tx.execute(
                    "DELETE FROM v8_embedding_meta WHERE node_id = ?1",
                    params![wrapper_id],
                )?;
                outcome.wrappers_pruned += 1;
            }
        }
    }

    // ---- Pass 2: Historical `causal.replies_to` backfill ----------------------------------
    if request.backfill_replies_to {
        let mut partitions: BTreeMap<(String, Visibility), Vec<SessionTurnRow>> = BTreeMap::new();
        {
            let sql = format!(
                "SELECT n.id, n.created_at, n.meta_json, n.local_meta_json, ev.effective_visibility \
                 FROM nodes n \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE n.kind = 'turn_user' \
                   AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
                   AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                   AND NOT ({PRUNED_REPLY_TOMBSTONE_EXISTS}) \
                 ORDER BY n.created_at ASC, n.id ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    Visibility::from_stored(&r.get::<_, String>(4)?).map_err(stored_err)?,
                ))
            })?;
            for row in rows {
                let (id, created_at, meta_json, local_meta_json, eff_vis) = row?;
                if is_shredded_local_meta(&local_meta_json)
                    || is_off_the_record_local_meta(&local_meta_json)
                {
                    continue;
                }
                if request.prune_wrappers && wrapper_ids.contains(&id) {
                    continue;
                }
                let meta = serde_json::from_str::<Value>(&meta_json).ok();
                let Some(session_id) = extract_node_session_id(meta.as_ref()) else {
                    continue;
                };
                let host = meta.as_ref().and_then(|m| {
                    m.get("host").and_then(Value::as_str).or_else(|| {
                        m.get("dsh")
                            .and_then(|d| d.get("host"))
                            .and_then(Value::as_str)
                    })
                });
                if is_synthetic_archive_session(host, Some(session_id.as_str())) {
                    continue;
                }
                let local_meta = serde_json::from_str::<Value>(&local_meta_json).ok();
                let turn_index = extract_node_turn_index(meta.as_ref(), local_meta.as_ref());
                partitions
                    .entry((session_id, eff_vis))
                    .or_default()
                    .push(SessionTurnRow {
                        id,
                        created_at,
                        turn_index,
                    });
            }
        }

        let mut has_outgoing_replies_to: BTreeSet<String> = {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT source_id FROM arrows \
                 WHERE role = 'causal' AND type = 'replies_to'",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
        };

        let mut acyclic_adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut acyclic_targets: BTreeSet<String> = BTreeSet::new();
        {
            let mut stmt = conn.prepare(
                "SELECT source_id, target_id FROM arrows \
                 WHERE status = 'canon' AND role IN ('causal','structural','compilation')",
            )?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (src, dst) = row?;
                acyclic_targets.insert(dst.clone());
                acyclic_adj.entry(src).or_default().push(dst);
            }
        }

        let has_proposed_acyclic = if let Some(tx) = mode.as_tx() {
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM arrows \
                 WHERE status = 'proposed' \
                   AND role IN ('causal','structural','compilation'))",
                [],
                |r| Ok(r.get::<_, i64>(0)? != 0),
            )?
        } else {
            false
        };

        let (root_pubkey, _) = root_seed(conn)?;
        for mut turns in partitions.into_values() {
            if turns.len() < 2 {
                continue;
            }
            sort_session_partition(&mut turns);
            for pair in turns.windows(2) {
                let prev = &pair[0];
                let cur = &pair[1];
                if prev.id == cur.id || has_outgoing_replies_to.contains(&cur.id) {
                    continue;
                }
                if acyclic_targets.contains(&cur.id)
                    && would_cycle_in_adj(&acyclic_adj, &cur.id, &prev.id)
                {
                    continue;
                }
                let arrow_ts = cur.created_at.max(1);
                let candidate = NewArrow {
                    id: String::new(),
                    source_id: cur.id.clone(),
                    target_id: prev.id.clone(),
                    role: ArrowRole::Causal,
                    arrow_type: ArrowType::RepliesTo,
                    author_pubkey: root_pubkey.clone(),
                    status: ArrowStatus::Canon,
                    rationale: Some("sequential harness turn".into()),
                    meta_json: None,
                    valid_from: arrow_ts,
                    valid_until: None,
                    created_at: arrow_ts,
                };
                let expected_id = compute_expected_arrow_id(&candidate)?;
                if arrow_in_tx(conn, &expected_id)?.is_some() {
                    continue;
                }
                if let Some(tx) = mode.as_tx() {
                    // Always skip per-insert proposed-arrow table scan; if any proposed acyclic
                    // arrow exists in the vault, run one O(E + P*(V+E_comp)) sweep after the loop.
                    insert_verified_acyclic_arrow_in_tx(tx, &candidate, true)?;
                }
                outcome.replies_to_created += 1;
                has_outgoing_replies_to.insert(cur.id.clone());
                acyclic_adj
                    .entry(cur.id.clone())
                    .or_default()
                    .push(prev.id.clone());
                acyclic_targets.insert(prev.id.clone());
            }
        }
        if outcome.replies_to_created > 0 && has_proposed_acyclic {
            if let Some(tx) = mode.as_tx() {
                let _ = prune_cyclic_proposed_acyclic_arrows_in_tx(tx)?;
            }
        }
    }

    // ---- Step 2: Resolve active semantic space & load readable embeddings -----------------
    let Some(active_space) = read_active_embedding_space(conn)? else {
        return Ok(outcome);
    };
    let embed_models = semantic_embedding_models(conn)?;

    if !request.wire_semantic_memes && !request.wire_mutual_knn {
        if has_any_readable_semantic_vec(conn, &active_space, &embed_models)? {
            outcome.active_embedding_space = Some(active_space);
        }
        return Ok(outcome);
    }

    let insulated_ids: BTreeSet<String> = {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT target_id FROM v8_memome_flags \
             WHERE mark_kind = 'insulator' \
               AND (expires_at IS NULL OR expires_at > ?1)",
        )?;
        let rows = stmt.query_map(params![now], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
    };

    let mut clean_memes: Vec<CleanMeme> = Vec::new();
    let mut eligible_meme_ids: BTreeSet<String> = BTreeSet::new();
    let mut loaded_vec_count = 0usize;

    {
        let meme_sql = format!(
            "SELECT n.id, n.content FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.kind = 'meme' AND {READABLE_PREDICATE} \
             ORDER BY n.id ASC"
        );
        let mut meme_stmt = conn.prepare(&meme_sql)?;
        let meme_rows = meme_stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut clean_meme_ids: Vec<String> = Vec::new();
        for (meme_id, label) in meme_rows {
            if insulated_ids.contains(&meme_id) || is_excluded_meme_label(&label) {
                continue;
            }
            eligible_meme_ids.insert(meme_id.clone());
            clean_meme_ids.push(meme_id);
        }

        // Load readable active `canon` `tagged_with` exemplar source IDs for clean memes so
        // Pass 3 can build grounded exemplar-centroid hybrid prototypes without ever touching
        // `vault_only`, pruned, OTR, or bot-proposed rows (guaranteeing fail-closed privacy and
        // strict re-run idempotency).
        let mut meme_canon_exemplars: HashMap<String, Vec<String>> = HashMap::new();
        if request.wire_semantic_memes && !clean_meme_ids.is_empty() {
            let ex_sql = format!(
                "SELECT a.target_id, a.source_id \
                 FROM arrows a \
                 JOIN nodes n ON n.id = a.source_id \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE a.role = 'associative' \
                   AND a.type = 'tagged_with' \
                   AND a.status = 'canon' \
                   AND a.valid_until IS NULL \
                   AND {READABLE_PREDICATE} \
                   AND (n.kind <> 'turn_assistant' OR {ACTIVE_HUMAN_PREFERENCE_TARGET_EXISTS}) \
                 ORDER BY a.created_at ASC, a.id ASC"
            );
            let mut ex_stmt = conn.prepare(&ex_sql)?;
            let ex_rows =
                ex_stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in ex_rows {
                let (meme_id, src_id) = row?;
                if request.prune_wrappers && wrapper_ids.contains(&src_id) {
                    continue;
                }
                if eligible_meme_ids.contains(&meme_id) && src_id != meme_id {
                    meme_canon_exemplars
                        .entry(meme_id)
                        .or_default()
                        .push(src_id);
                }
            }
        }

        let mut needed_ids: HashSet<String> =
            HashSet::with_capacity(eligible_nodes.len() + clean_meme_ids.len());
        for node in &eligible_nodes {
            needed_ids.insert(node.id.clone());
        }
        for meme_id in &clean_meme_ids {
            needed_ids.insert(meme_id.clone());
        }
        for src_ids in meme_canon_exemplars.values() {
            for src_id in src_ids {
                needed_ids.insert(src_id.clone());
            }
        }

        let mut loaded_vecs = load_semantic_vecs_bulk_for_readable_ids(
            conn,
            &needed_ids,
            &active_space,
            &embed_models,
        )?;

        // Build clean meme prototypes BEFORE moving node vectors out of `loaded_vecs`.
        for meme_id in clean_meme_ids {
            let Some(bare_vec) = loaded_vecs.get(&meme_id).cloned() else {
                continue;
            };
            loaded_vec_count += 1;
            let hybrid_vec = meme_canon_exemplars.get(&meme_id).and_then(|ex_ids| {
                let mut seen_ex: HashSet<&str> = HashSet::with_capacity(ex_ids.len());
                let ex_vecs: Vec<&[f32]> = ex_ids
                    .iter()
                    .filter(|eid| seen_ex.insert(eid.as_str()))
                    .filter_map(|eid| loaded_vecs.get(eid).map(Vec::as_slice))
                    .collect();
                if ex_vecs.len() < MIN_PROTOTYPE_CANON_EXEMPLARS {
                    return None;
                }
                let centroid = unit_normalize_mean(&ex_vecs)?;
                unit_normalize_blend(
                    &bare_vec,
                    HYBRID_MEME_BARE_WEIGHT,
                    &centroid,
                    HYBRID_MEME_CENTROID_WEIGHT,
                )
            });
            clean_memes.push(CleanMeme {
                id: meme_id,
                bare_vec,
                hybrid_vec,
            });
        }

        for node in &mut eligible_nodes {
            if let Some(v) = loaded_vecs.remove(&node.id) {
                node.vec = Some(v);
                loaded_vec_count += 1;
            }
        }
    }

    if loaded_vec_count == 0 && !has_any_readable_semantic_vec(conn, &active_space, &embed_models)?
    {
        return Ok(outcome);
    }
    outcome.active_embedding_space = Some(active_space);

    // ---- Step 3: Snapshot existing active associative edges once in RAM -------------------
    let mut prior_assoc_nodes: BTreeSet<String> = BTreeSet::new();
    let mut existing_tagged_with: BTreeSet<(String, String)> = BTreeSet::new();
    let mut existing_assoc_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    let mut bridge_degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut canon_aliases: BTreeMap<String, String> = BTreeMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT source_id, target_id, type, status FROM arrows \
             WHERE role = 'associative' AND status <> 'pruned' AND valid_until IS NULL \
             ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (src, dst, atype, status) = row?;
            prior_assoc_nodes.insert(src.clone());
            prior_assoc_nodes.insert(dst.clone());
            existing_assoc_pairs.insert(unordered_pair(&src, &dst));
            if atype == "tagged_with" {
                existing_tagged_with.insert((src.clone(), dst.clone()));
            } else if atype == PRED_SEMANTIC_BRIDGE {
                *bridge_degree.entry(src.clone()).or_insert(0) += 1;
                *bridge_degree.entry(dst.clone()).or_insert(0) += 1;
            } else if atype == "aliases" && status == "canon" {
                canon_aliases.entry(src).or_insert(dst);
            }
        }
    }

    let mut newly_connected_set: BTreeSet<String> = BTreeSet::new();
    let mut autowire_bot_cache: Option<Option<String>> = None;

    // ---- Pass 3: Local $0 Semantic `#meme` Auto-Linking -----------------------------------
    if request.wire_semantic_memes && !clean_memes.is_empty() {
        let meme_thresh = request
            .meme_sim_threshold
            .unwrap_or(DEFAULT_MEME_SIM_THRESHOLD)
            .clamp(0.50, 0.98);
        let max_memes = request.max_memes_per_node.unwrap_or(2).clamp(1, 4);

        let embedded_indices: Vec<usize> = eligible_nodes
            .iter()
            .enumerate()
            .filter_map(|(idx, n)| n.vec.as_ref().map(|_| idx))
            .take(request.limit.map(|l| l.max(1)).unwrap_or(usize::MAX))
            .collect();

        for idx in embedded_indices {
            let node = &eligible_nodes[idx];
            let Some(node_vec) = node.vec.as_deref() else {
                continue;
            };

            let mut scored: Vec<(f64, Option<f64>, &str)> = Vec::new();
            for meme in &clean_memes {
                if meme.id == node.id || meme.bare_vec.len() != node_vec.len() {
                    continue;
                }
                let bare_cos = dot_product(node_vec, &meme.bare_vec);
                let (cos, proto_bare) = match meme.hybrid_vec.as_deref() {
                    Some(hv) if bare_cos >= MIN_HYBRID_BARE_COS => {
                        let hcos = dot_product(node_vec, hv);
                        if hcos > bare_cos {
                            (hcos, Some(bare_cos))
                        } else {
                            (bare_cos, None)
                        }
                    }
                    _ => (bare_cos, None),
                };
                if cos >= meme_thresh {
                    scored.push((cos, proto_bare, meme.id.as_str()));
                }
            }
            if scored.is_empty() {
                continue;
            }
            scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.2.cmp(b.2)));
            scored.truncate(max_memes);

            let witness_ts = if node.created_at > 0 {
                node.created_at
            } else {
                now
            };
            let mut seen_targets = BTreeSet::new();

            for (cos, proto_bare, raw_meme_id) in scored {
                let mut target_meme_id = raw_meme_id;
                let mut alias_hops = BTreeSet::new();
                alias_hops.insert(target_meme_id);
                while let Some(next) = canon_aliases.get(target_meme_id) {
                    if !eligible_meme_ids.contains(next.as_str())
                        || !alias_hops.insert(next.as_str())
                    {
                        break;
                    }
                    target_meme_id = next.as_str();
                }
                if !eligible_meme_ids.contains(target_meme_id)
                    || target_meme_id == node.id
                    || !seen_targets.insert(target_meme_id)
                {
                    continue;
                }
                let pair_key = (node.id.clone(), target_meme_id.to_owned());
                if existing_tagged_with.contains(&pair_key) {
                    continue;
                }

                let rationale = match proto_bare {
                    Some(bc) => format!("L2.5 semantic meme match (cos={cos:.2}, bare={bc:.2})"),
                    None => format!("L2.5 semantic meme match (cos={cos:.2})"),
                };
                if let Some(bot_pubkey) =
                    resolve_autowire_bot_pubkey(mode, &mut autowire_bot_cache)?
                {
                    let candidate = NewArrow {
                        id: String::new(),
                        source_id: node.id.clone(),
                        target_id: target_meme_id.to_owned(),
                        role: ArrowRole::Associative,
                        arrow_type: ArrowType::TaggedWith,
                        author_pubkey: bot_pubkey,
                        status: ArrowStatus::Proposed,
                        rationale: Some(rationale),
                        meta_json: None,
                        valid_from: witness_ts,
                        valid_until: None,
                        created_at: witness_ts,
                    };
                    let expected_id = compute_expected_arrow_id(&candidate)?;
                    if arrow_in_tx(conn, &expected_id)?.is_some() {
                        continue;
                    }
                    if let Some(tx) = mode.as_tx() {
                        if !endpoint_is_non_vault_only_in(tx, &node.id, true)?
                            || !endpoint_is_non_vault_only_in(tx, target_meme_id, true)?
                        {
                            continue;
                        }
                        let aid = insert_arrow_returning_id_in_tx(tx, &candidate)?;
                        upsert_witness_if_source_node_in_tx(tx, &node.id, &aid, true, witness_ts)?;
                    }
                } else if !endpoint_is_non_vault_only_in(conn, &node.id, true)?
                    || !endpoint_is_non_vault_only_in(conn, target_meme_id, true)?
                {
                    continue;
                }

                existing_tagged_with.insert(pair_key);
                existing_assoc_pairs.insert(unordered_pair(&node.id, target_meme_id));
                outcome.semantic_meme_arrows += 1;
                if !prior_assoc_nodes.contains(&node.id) {
                    newly_connected_set.insert(node.id.clone());
                }
                if !prior_assoc_nodes.contains(target_meme_id) {
                    newly_connected_set.insert(target_meme_id.to_owned());
                }
            }
        }
    }

    // ---- Pass 4: Topic-Episode Segmentation + Cross-Scope Mutual-kNN Backbone -------------
    if request.wire_mutual_knn {
        let knn_thresh = request
            .knn_sim_threshold
            .unwrap_or(DEFAULT_KNN_SIM_THRESHOLD)
            .clamp(0.60, 0.98);
        let max_knn = request.max_knn_per_anchor.unwrap_or(2).clamp(1, 4);
        let max_anchors = request
            .limit
            .unwrap_or(DEFAULT_MAX_ANCHORS)
            .clamp(MIN_MAX_ANCHORS, MAX_MAX_ANCHORS);

        let mut anchors: Vec<KnnAnchor> = Vec::new();

        // 4a. Segment eligible `TurnUser` nodes (`>= 60` chars, embedded) into topic episodes.
        let mut session_turns: BTreeMap<String, Vec<&ScannedContentNode>> = BTreeMap::new();
        let mut sessionless_turns: Vec<&ScannedContentNode> = Vec::new();
        let mut blocks_by_root: BTreeMap<String, Vec<&ScannedContentNode>> = BTreeMap::new();
        let mut assistants_by_scope: BTreeMap<String, Vec<&ScannedContentNode>> = BTreeMap::new();

        for node in &eligible_nodes {
            if node.vec.is_none() {
                continue;
            }
            match node.kind {
                NodeKind::TurnUser => {
                    if node.char_len < MIN_TURN_EPISODE_CHARS {
                        continue;
                    }
                    if let Some(ref sid) = node.session_id {
                        session_turns.entry(sid.clone()).or_default().push(node);
                    } else {
                        sessionless_turns.push(node);
                    }
                }
                NodeKind::Block => {
                    if node.char_len < MIN_BLOCK_ANCHOR_CHARS {
                        continue;
                    }
                    let root_id = node.parent_id.as_deref().unwrap_or(&node.id).to_owned();
                    blocks_by_root.entry(root_id).or_default().push(node);
                }
                NodeKind::TurnAssistant => {
                    if node.char_len < MIN_ASSISTANT_ANCHOR_CHARS {
                        continue;
                    }
                    let scope = match node.session_id {
                        Some(ref sid) => format!("sess:{sid}"),
                        None => format!("asst:{}", node.id),
                    };
                    assistants_by_scope.entry(scope).or_default().push(node);
                }
                _ => {}
            }
        }

        let flush_episode =
            |ep: &[&ScannedContentNode], scope: String, out: &mut Vec<KnnAnchor>| -> bool {
                if ep.is_empty() {
                    return false;
                }
                let anchor = ep
                    .iter()
                    .copied()
                    .min_by(|a, b| {
                        b.char_len
                            .cmp(&a.char_len)
                            .then_with(|| a.created_at.cmp(&b.created_at))
                            .then_with(|| a.id.cmp(&b.id))
                    })
                    .expect("non-empty episode");
                let vec_slices: Vec<&[f32]> = ep.iter().filter_map(|n| n.vec.as_deref()).collect();
                let Some(mean_vec) = unit_normalize_mean(&vec_slices) else {
                    return false;
                };
                out.push(KnnAnchor {
                    id: anchor.id.clone(),
                    scope,
                    is_block: false,
                    created_at: anchor.created_at,
                    norm_content: normalize_dedup_content(&anchor.content),
                    vec: mean_vec,
                });
                true
            };

        for (sid, mut turns) in session_turns {
            turns.sort_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then_with(|| a.id.cmp(&b.id))
            });
            let is_archive_session = turns
                .iter()
                .any(|t| is_synthetic_archive_session(t.host.as_deref(), Some(sid.as_str())));
            let (max_gap_ms, split_min_cos) = if is_archive_session {
                (ARCHIVE_THREAD_MAX_GAP_MS, ARCHIVE_THREAD_SPLIT_MIN_COS)
            } else {
                (EPISODE_MAX_GAP_MS, EPISODE_SPLIT_MIN_COS)
            };
            let scope = format!("sess:{sid}");
            let mut cur_ep: Vec<&ScannedContentNode> = Vec::new();
            for turn in turns {
                let should_split = if let Some(prev) = cur_ep.last() {
                    let gap_split = turn.created_at.saturating_sub(prev.created_at) > max_gap_ms;
                    let sim_split = match (turn.vec.as_deref(), prev.vec.as_deref()) {
                        (Some(cv), Some(pv)) => dot_product(cv, pv) < split_min_cos,
                        _ => false,
                    };
                    let len_split = cur_ep.len() >= EPISODE_MAX_TURNS;
                    gap_split || sim_split || len_split
                } else {
                    false
                };
                if should_split {
                    if flush_episode(&cur_ep, scope.clone(), &mut anchors) {
                        outcome.episodes_built += 1;
                    }
                    cur_ep.clear();
                }
                cur_ep.push(turn);
            }
            if !cur_ep.is_empty() && flush_episode(&cur_ep, scope, &mut anchors) {
                outcome.episodes_built += 1;
            }
        }

        sessionless_turns.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        for turn in sessionless_turns {
            let scope = format!("turn:{}", turn.id);
            if flush_episode(&[turn], scope, &mut anchors) {
                outcome.episodes_built += 1;
            }
        }

        // 4b. Select up to 6 longest substantive `Block` anchors per root document.
        for (root_id, mut blocks) in blocks_by_root {
            blocks.sort_by(|a, b| {
                b.char_len
                    .cmp(&a.char_len)
                    .then_with(|| b.created_at.cmp(&a.created_at))
                    .then_with(|| a.id.cmp(&b.id))
            });
            blocks.truncate(MAX_BLOCKS_PER_ROOT_DOC);
            let scope = format!("doc:{root_id}");
            for blk in blocks {
                let Some(vec) = blk.vec.clone() else {
                    continue;
                };
                anchors.push(KnnAnchor {
                    id: blk.id.clone(),
                    scope: scope.clone(),
                    is_block: true,
                    created_at: blk.created_at,
                    norm_content: normalize_dedup_content(&blk.content),
                    vec,
                });
            }
        }

        // 4b'. Select up to 6 longest stance-anchored `TurnAssistant` proposals per session scope.
        for (scope, mut assistants) in assistants_by_scope {
            assistants.sort_by(|a, b| {
                b.char_len
                    .cmp(&a.char_len)
                    .then_with(|| b.created_at.cmp(&a.created_at))
                    .then_with(|| a.id.cmp(&b.id))
            });
            assistants.truncate(MAX_ASSISTANTS_PER_SESSION);
            for asst in assistants {
                let Some(vec) = asst.vec.clone() else {
                    continue;
                };
                anchors.push(KnnAnchor {
                    id: asst.id.clone(),
                    scope: scope.clone(),
                    is_block: false,
                    created_at: asst.created_at,
                    norm_content: normalize_dedup_content(&asst.content),
                    vec,
                });
            }
        }

        // 4c. Scale bound: balanced recency retention reserving up to 1/3 of slots for `Block`
        // anchors so high-frequency chat sessions cannot evict older essay documents.
        if anchors.len() > max_anchors {
            let (mut block_anchors, mut other_anchors): (Vec<KnnAnchor>, Vec<KnnAnchor>) =
                anchors.into_iter().partition(|a| a.is_block);
            let by_recent = |a: &KnnAnchor, b: &KnnAnchor| {
                b.created_at
                    .cmp(&a.created_at)
                    .then_with(|| a.id.cmp(&b.id))
            };
            block_anchors.sort_by(by_recent);
            other_anchors.sort_by(by_recent);
            let min_block_reserve = (max_anchors / 3).min(block_anchors.len());
            let other_take = (max_anchors - min_block_reserve).min(other_anchors.len());
            let block_take = (max_anchors - other_take).min(block_anchors.len());
            block_anchors.truncate(block_take);
            other_anchors.truncate(other_take);
            anchors = block_anchors;
            anchors.extend(other_anchors);
        }
        anchors.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });

        // 4d. Exact symmetric cross-scope Mutual-kNN (`K = 10`).
        let n = anchors.len();
        let mut top_k: Vec<Vec<(f64, usize)>> = (0..n)
            .map(|_| Vec::with_capacity(MUTUAL_KNN_K + 1))
            .collect();

        for i in 0..n {
            for j in (i + 1)..n {
                if anchors[i].scope == anchors[j].scope || anchors[i].id == anchors[j].id {
                    continue;
                }
                if anchors[i].created_at.abs_diff(anchors[j].created_at) <= BROADCAST_DUP_WINDOW_MS
                    && anchors[i].norm_content == anchors[j].norm_content
                {
                    continue;
                }
                let cos = dot_product(&anchors[i].vec, &anchors[j].vec);
                if cos < knn_thresh {
                    continue;
                }
                insert_top_k(&mut top_k[i], cos, j, &anchors, MUTUAL_KNN_K);
                insert_top_k(&mut top_k[j], cos, i, &anchors, MUTUAL_KNN_K);
            }
        }

        let mut mutual_pairs: Vec<(f64, usize, usize)> = Vec::new();
        for i in 0..n {
            for &(cos, j) in &top_k[i] {
                if i < j && top_k[j].iter().any(|&(_, back)| back == i) {
                    let (a_idx, b_idx) = if anchors[i].id <= anchors[j].id {
                        (i, j)
                    } else {
                        (j, i)
                    };
                    mutual_pairs.push((cos, a_idx, b_idx));
                }
            }
        }
        mutual_pairs.sort_by(|x, y| {
            y.0.total_cmp(&x.0)
                .then_with(|| anchors[x.1].id.cmp(&anchors[y.1].id))
                .then_with(|| anchors[x.2].id.cmp(&anchors[y.2].id))
        });

        let bridge_type = ArrowType::Namespaced(PRED_SEMANTIC_BRIDGE.to_owned());
        for (cos, a_idx, b_idx) in mutual_pairs {
            let a = &anchors[a_idx];
            let b = &anchors[b_idx];
            let pair_key = unordered_pair(&a.id, &b.id);
            if existing_assoc_pairs.contains(&pair_key) {
                continue;
            }
            let deg_a = bridge_degree.get(&a.id).copied().unwrap_or(0);
            let deg_b = bridge_degree.get(&b.id).copied().unwrap_or(0);
            if deg_a >= max_knn || deg_b >= max_knn {
                continue;
            }

            // Chronological orientation: `newer -> older`, tie-break `a_id < b_id`.
            let (source, target) = if a.created_at > b.created_at {
                (a, b)
            } else if b.created_at > a.created_at {
                (b, a)
            } else {
                // `a.id <= b.id` by construction above.
                (a, b)
            };

            let arrow_ts = if source.created_at > 0 {
                source.created_at
            } else {
                now
            };
            let rationale = format!("L2.5 episode mutual-kNN bridge (cos={cos:.2})");

            if let Some(bot_pubkey) = resolve_autowire_bot_pubkey(mode, &mut autowire_bot_cache)? {
                let candidate = NewArrow {
                    id: String::new(),
                    source_id: source.id.clone(),
                    target_id: target.id.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: bridge_type.clone(),
                    author_pubkey: bot_pubkey,
                    status: ArrowStatus::Proposed,
                    rationale: Some(rationale),
                    meta_json: None,
                    valid_from: arrow_ts,
                    valid_until: None,
                    created_at: arrow_ts,
                };
                let expected_id = compute_expected_arrow_id(&candidate)?;
                if arrow_in_tx(conn, &expected_id)?.is_some() {
                    continue;
                }
                if let Some(tx) = mode.as_tx() {
                    if !endpoint_is_non_vault_only_in(tx, &source.id, true)?
                        || !endpoint_is_non_vault_only_in(tx, &target.id, true)?
                    {
                        continue;
                    }
                    let aid = insert_arrow_returning_id_in_tx(tx, &candidate)?;
                    upsert_witness_if_source_node_in_tx(tx, &source.id, &aid, true, arrow_ts)?;
                }
            } else if !endpoint_is_non_vault_only_in(conn, &source.id, true)?
                || !endpoint_is_non_vault_only_in(conn, &target.id, true)?
            {
                continue;
            }

            existing_assoc_pairs.insert(pair_key);
            *bridge_degree.entry(a.id.clone()).or_insert(0) += 1;
            *bridge_degree.entry(b.id.clone()).or_insert(0) += 1;
            outcome.mutual_knn_arrows += 1;
            if !prior_assoc_nodes.contains(&source.id) {
                newly_connected_set.insert(source.id.clone());
            }
            if !prior_assoc_nodes.contains(&target.id) {
                newly_connected_set.insert(target.id.clone());
            }
        }
    }

    outcome.newly_connected_nodes = newly_connected_set.len();
    Ok(outcome)
}

impl Vault {
    /// Run deterministic, fail-closed graph densification across Passes 1–4:
    /// host wrapper detection/soft-pruning, historical `causal.replies_to` backfill,
    /// $0 local semantic `#meme` auto-linking, and topic-episode Mutual-kNN cross-scope bridging.
    pub fn densify_graph(
        &self,
        request: DensifyGraphRequest,
    ) -> Result<DensifyGraphOutcome, StoreError> {
        if let Some(t) = request.meme_sim_threshold {
            if !t.is_finite() || !(0.0..=1.0).contains(&t) {
                return Err(StoreError::InvalidInput(
                    "meme_sim_threshold must be a finite number in [0.0, 1.0]".into(),
                ));
            }
        }
        if let Some(t) = request.knn_sim_threshold {
            if !t.is_finite() || !(0.0..=1.0).contains(&t) {
                return Err(StoreError::InvalidInput(
                    "knn_sim_threshold must be a finite number in [0.0, 1.0]".into(),
                ));
            }
        }

        if request.dry_run {
            self.read_only(move |conn| densify_graph_in_mode(&DensifyMode::DryRun(conn), &request))
        } else {
            self.writer
                .write_value(move |tx| densify_graph_in_mode(&DensifyMode::Commit(tx), &request))
        }
    }
}
