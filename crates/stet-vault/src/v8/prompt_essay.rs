//! Prompt-to-Essay 3-Layer Integration (`WP-A`, `WP-B`, `WP-C`):
//!
//! - **Micro (`L0–L2`):** `mint_quote_span` (`kind = 'span'` + `structural.span_of`),
//!   `stage_prompt_trace` (`@stet/trace` `dsh-slot` pre-submit ring with Substance & Friction Gate),
//!   `post_tool_events` persistence, and cross-turn `human_edit_of_ai` `dpo_pairs` harvesting when
//!   a human rewrites `stet_composition` prose in CM6.
//! - **Semantic (`L3`):** `meme_prompt_hits` scaffolding counters in `burst_graph` and
//!   `stet:catalyzed_by` linkage on `trace_gloss`.
//! - **Macro:** Explicit engagement gate (`[stet_ref ...]`, `stet_composition`, margin cards, or
//!   explicit chat pin) minting `associative` `stet:quotes` / `stet:prompts_on` / `stet:edits_draft`
//!   arrows (preserving `public` essay `node_effective_visibility` while elevating turns touching
//!   `vault_only` essays to `vault_only`), plus `compilation.compiles_from` (`stet:composition:<model>`)
//!   and `compilation.distills` on `settle_edition`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::burst::{analyze, BurstThresholds, L0Kind};
use crate::store::StoreError;

use super::model::{
    ArrowRole, ArrowStatus, ArrowType, AttestationStanding, NewArrow, NewNode, Node, NodeKind,
    Visibility,
};
use super::posture::normalize_model_id;
use super::protocol::{
    convert_pulse_events, insert_root_attestation_in_tx, rebuild_bursts_and_trace_in_tx,
    upsert_witness_if_source_node_in_tx,
};
use super::trace::{TraceCommitment, TraceLeaf};
use super::{
    arrow_in_tx, insert_arrow_returning_id_in_tx, insert_node_with_local_meta_in_tx, node_in_tx,
    now_ms, root_seed, row_to_node, schema, signing, Vault, NODE_COLUMNS,
};

const MAX_STAGED_PROMPTS: usize = 16;
const STAGED_PROMPT_TTL_MS: i64 = 5 * 60 * 1_000;
/// Lossless typed-prompt floor: any genuinely typed or revised prompt (`paste_ratio <= 0.50`)
/// qualifies for `stet.trace.v1` staging; paste-dominated dumps remain rejected.
const MIN_TRACED_PROMPT_TYPED_BYTES: i64 = 1;
const MAX_TRACED_PROMPT_PASTE_RATIO: f64 = 0.50;
const MIN_TRACED_PROMPT_DELETED_CHARS: usize = 1;
const MAX_DISTILLS_PER_BLOCK: usize = 8;

/// Open namespaced `associative` predicates for cross-surface Turn ↔ Essay wiring.
pub const PRED_PROMPTS_ON: &str = "stet:prompts_on";
pub const PRED_QUOTES: &str = "stet:quotes";
pub const PRED_EDITS_DRAFT: &str = "stet:edits_draft";
pub const PRED_CATALYZED_BY: &str = "stet:catalyzed_by";

// ---- DTOs ----------------------------------------------------------------------------------

/// `mint_quote_span`: mint (or reuse) an immutable `kind = 'span'` node + `structural.span_of`
/// arrow over a settled block, quote-anchor snapshot, or essay root document.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MintQuoteSpanRequest {
    pub doc_id: String,
    #[serde(default)]
    pub block_id: Option<String>,
    #[serde(default)]
    pub span_start: Option<i64>,
    #[serde(default)]
    pub span_end: Option<i64>,
    #[serde(default)]
    pub quote_text: Option<String>,
    #[serde(default)]
    pub anchor_tx_id: Option<i64>,
}

/// Outcome of `mint_quote_span`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MintQuoteSpanOutcome {
    pub doc_id: String,
    pub parent_node_id: String,
    pub span_node: Node,
    pub arrow_id: String,
    pub anchor_tx_id: i64,
    pub reused: bool,
}

/// `stage_prompt_trace`: pre-submit Head Prompter `@stet/trace` (`dsh-slot`) staging request.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StagePromptTraceRequest {
    #[serde(default)]
    pub draft_id: Option<String>,
    pub prompt_text: String,
    #[serde(default)]
    pub events: Vec<Value>,
    #[serde(default)]
    pub batches: Vec<Value>,
}

/// Outcome of `stage_prompt_trace`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StagePromptTraceOutcome {
    pub staged: bool,
    pub qualifies_for_trace: bool,
    pub typed_bytes: i64,
    pub paste_bytes: i64,
    pub paste_ratio: f64,
    pub deleted_chars: usize,
    pub undo_count: usize,
    pub high_friction_bursts: usize,
    pub burst_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_commitment: Option<TraceCommitment>,
}

/// One explicit engagement link between a DSH chat turn and an Essay document / block / span.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngagedEssayRef {
    pub doc_id: String,
    /// `"quoted_passage"` | `"essay_snapshot"` | `"composition_edit"` | `"composition_read"`
    /// | `"margin_card"` | `"pinned_chat"`
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub block_id: Option<String>,
    #[serde(default)]
    pub span_id: Option<String>,
    #[serde(default)]
    pub anchor_tx_id: Option<i64>,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub block_ids: Vec<String>,
    #[serde(default)]
    pub before_head_hash: Option<String>,
    #[serde(default)]
    pub after_head_hash: Option<String>,
}

/// One tool execution event persisted into `post_tool_events` for an assistant turn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportedToolEvent {
    pub run_id: String,
    pub seq: i64,
    /// `"tool_call"` | `"tool_result"` | `"subagent_start"` | `"subagent_complete"`
    pub event_type: String,
    #[serde(default)]
    pub payload: Value,
    #[serde(default)]
    pub created_at: Option<i64>,
}

/// Optional engagement & tool-trace payload accompanying `ImportDshTurnRequest`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ImportDshTurnEngagement {
    #[serde(default)]
    pub engaged_refs: Vec<EngagedEssayRef>,
    #[serde(default)]
    pub tool_events: Vec<ImportedToolEvent>,
}

/// Stored provenance metadata for an AI-written block in `local_meta_json.agent_block_provenance`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AgentBlockProvenance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_text: Option<String>,
}

// ---- Visibility Rank Helpers ---------------------------------------------------------------

pub(crate) fn visibility_rank(vis: Visibility) -> u8 {
    match vis {
        Visibility::Public => 1,
        Visibility::Staged => 2,
        Visibility::Obfuscated => 3,
        Visibility::VaultOnly => 4,
    }
}

pub(crate) fn max_visibility(a: Visibility, b: Visibility) -> Visibility {
    if visibility_rank(b) > visibility_rank(a) {
        b
    } else {
        a
    }
}

pub(crate) fn effective_visibility_in(
    conn: &Connection,
    node_id: &str,
) -> Result<Option<Visibility>, StoreError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
            params![node_id],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|s| Visibility::from_stored(&s)).transpose()
}

// ---- `[stet_ref ...]` Prompt Parser & Prompt Matching -------------------------------------

fn unquote_attr(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        serde_json::from_str::<String>(trimmed)
            .unwrap_or_else(|_| trimmed[1..trimmed.len() - 1].to_owned())
    } else {
        trimmed.to_owned()
    }
}

fn parse_stet_ref_line(line: &str) -> Option<EngagedEssayRef> {
    let trimmed = line.trim();
    let inner = trimmed
        .strip_prefix("[stet_ref ")
        .and_then(|s| s.strip_suffix(']'))?;
    let mut attrs: BTreeMap<String, String> = BTreeMap::new();
    let bytes = inner.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key_start = i;
        while i < bytes.len() && bytes[i] != b'=' && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            continue;
        }
        let key = inner[key_start..i].trim().to_owned();
        i += 1; // skip '='
        if i >= bytes.len() {
            break;
        }
        let val = if bytes[i] == b'"' {
            let val_start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            unquote_attr(&inner[val_start..i])
        } else {
            let val_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            inner[val_start..i].to_owned()
        };
        if !key.is_empty() {
            attrs.insert(key, val);
        }
    }

    let doc_id = attrs.remove("doc_id")?.trim().to_owned();
    if doc_id.is_empty() {
        return None;
    }
    let kind = attrs.remove("kind").filter(|s| !s.trim().is_empty());
    let block_id = attrs
        .remove("block_id")
        .or_else(|| attrs.remove("target_block_id"))
        .filter(|s| !s.trim().is_empty());
    let span_id = attrs.remove("span_id").filter(|s| !s.trim().is_empty());
    let anchor_tx_id = attrs
        .remove("anchor_tx_id")
        .and_then(|s| s.parse::<i64>().ok());

    Some(EngagedEssayRef {
        doc_id,
        kind,
        block_id,
        span_id,
        anchor_tx_id,
        action: None,
        block_ids: Vec::new(),
        before_head_hash: None,
        after_head_hash: None,
    })
}

/// Extract all structured `[stet_ref ...]` engagement markers from a user prompt string.
pub fn parse_stet_refs_from_prompt(prompt_text: &str) -> Vec<EngagedEssayRef> {
    let mut out = Vec::new();
    for line in prompt_text.lines() {
        if let Some(parsed) = parse_stet_ref_line(line) {
            out.push(parsed);
        }
    }
    out
}

fn normalize_prompt_for_match(raw: &str) -> String {
    let mut kept_lines = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("[stet_ref ") && trimmed.ends_with(']') {
            continue;
        }
        if trimmed.starts_with("[Stet margin-only context:") && trimmed.ends_with(']') {
            continue;
        }
        kept_lines.push(trimmed);
    }
    kept_lines
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

// ---- Ephemeral Prompt Trace Ring (`WP-B`) --------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct StagedPromptTrace {
    pub raw_hash: String,
    pub stripped_hash: String,
    pub stripped_prefix: String,
    pub events_jcs: String,
    pub batch_hash: String,
    pub event_count: usize,
    pub paste_bytes: i64,
    pub typed_bytes: i64,
    pub min_hw_ts_us: Option<i64>,
    pub max_hw_ts_us: Option<i64>,
    pub commitment: TraceCommitment,
    pub staged_at_ms: i64,
}

/// Bounded thread-safe ring of pre-submit Head Prompter `@stet/trace` sessions awaiting `turn/end`.
pub struct V8PromptTraceRing {
    inner: Mutex<VecDeque<StagedPromptTrace>>,
}

impl Default for V8PromptTraceRing {
    fn default() -> Self {
        Self::new()
    }
}

impl V8PromptTraceRing {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(VecDeque::new()),
        }
    }

    pub(crate) fn push(&self, entry: StagedPromptTrace) {
        if let Ok(mut guard) = self.inner.lock() {
            let cutoff = entry.staged_at_ms.saturating_sub(STAGED_PROMPT_TTL_MS);
            guard.retain(|item| item.staged_at_ms >= cutoff);
            while guard.len() >= MAX_STAGED_PROMPTS {
                guard.pop_front();
            }
            guard.push_back(entry);
        }
    }

    pub(crate) fn take_matching(&self, prompt_text: &str, now: i64) -> Option<StagedPromptTrace> {
        let mut guard = self.inner.lock().ok()?;
        let cutoff = now.saturating_sub(STAGED_PROMPT_TTL_MS);
        guard.retain(|item| item.staged_at_ms >= cutoff);

        let raw_hash = schema::sha256_hex(prompt_text.trim().as_bytes());
        let stripped = normalize_prompt_for_match(prompt_text);
        let stripped_hash = schema::sha256_hex(stripped.as_bytes());
        let stripped_prefix: String = stripped.chars().take(64).collect();

        let pos = guard
            .iter()
            .rposition(|item| item.raw_hash == raw_hash || item.stripped_hash == stripped_hash)
            .or_else(|| {
                if stripped_prefix.chars().count() >= 24 {
                    guard.iter().rposition(|item| {
                        !item.stripped_prefix.is_empty() && item.stripped_prefix == stripped_prefix
                    })
                } else {
                    None
                }
            })?;
        guard.remove(pos)
    }
}

// ---- `local_meta_json` Provenance & `pending_distills` Helpers -----------------------------

pub(crate) fn read_agent_provenance_map(
    local_meta_json: &str,
) -> BTreeMap<String, AgentBlockProvenance> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(local_meta_json) else {
        return BTreeMap::new();
    };
    let Some(Value::Object(prov_obj)) = map.get("agent_block_provenance") else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (bid, val) in prov_obj {
        let trimmed = bid.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(parsed) = serde_json::from_value::<AgentBlockProvenance>(val.clone()) {
            out.insert(trimmed.to_owned(), parsed);
        }
    }
    out
}

pub(crate) fn read_pending_distills_map(local_meta_json: &str) -> BTreeMap<String, Vec<String>> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(local_meta_json) else {
        return BTreeMap::new();
    };
    let Some(Value::Object(dist_obj)) = map.get("pending_distills") else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (bid, val) in dist_obj {
        let trimmed = bid.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(arr) = val.as_array() {
            let mut ids = Vec::new();
            for item in arr {
                if let Some(id) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    if !ids.iter().any(|existing| existing == id) {
                        ids.push(id.to_owned());
                    }
                }
            }
            if !ids.is_empty() {
                out.insert(trimmed.to_owned(), ids);
            }
        }
    }
    out
}

pub(crate) fn write_provenance_and_distills_into_local_meta(
    local_meta_json: &str,
    provenance: &BTreeMap<String, AgentBlockProvenance>,
    pending_distills: &BTreeMap<String, Vec<String>>,
) -> Result<String, StoreError> {
    let mut map = match serde_json::from_str::<Value>(local_meta_json) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    if provenance.is_empty() {
        map.remove("agent_block_provenance");
    } else {
        map.insert(
            "agent_block_provenance".into(),
            serde_json::to_value(provenance)
                .map_err(|e| StoreError::Internal(format!("serialize provenance: {e}")))?,
        );
    }
    if pending_distills.is_empty() {
        map.remove("pending_distills");
    } else {
        map.insert(
            "pending_distills".into(),
            serde_json::to_value(pending_distills)
                .map_err(|e| StoreError::Internal(format!("serialize pending_distills: {e}")))?,
        );
    }
    // Always strip transient patch keys if a caller passed them inside `local_meta`.
    map.remove("agent_block_provenance_patch");
    map.remove("pending_distills_patch");
    serde_json::to_string(&Value::Object(map))
        .map_err(|e| StoreError::Internal(format!("serialize local_meta_json: {e}")))
}

pub(crate) fn push_pending_distill_id(
    pending: &mut BTreeMap<String, Vec<String>>,
    block_id: &str,
    turn_id: &str,
) {
    let bid = block_id.trim();
    let tid = turn_id.trim();
    if bid.is_empty() || tid.is_empty() {
        return;
    }
    let list = pending.entry(bid.to_owned()).or_default();
    if !list.iter().any(|x| x == tid) {
        if list.len() >= MAX_DISTILLS_PER_BLOCK {
            list.remove(0);
        }
        list.push(tid.to_owned());
    }
}

/// Apply `agent_block_provenance_patch` (and seed `original_text` for newly flagged `agent_blocks`)
/// during `save_essay_draft`.
pub(crate) fn update_provenance_on_save_draft(
    current_local_meta: &str,
    patch: Option<&Value>,
    blocks: &[super::protocol::EssayDraftBlockInput],
    active_agent_blocks: &BTreeSet<String>,
) -> (
    BTreeMap<String, AgentBlockProvenance>,
    BTreeMap<String, Vec<String>>,
) {
    let mut prov = read_agent_provenance_map(current_local_meta);
    let mut distills = read_pending_distills_map(current_local_meta);

    if !blocks.is_empty() {
        let keep_ids: BTreeSet<&str> = blocks.iter().map(|b| b.block_id.trim()).collect();
        prov.retain(|bid, _| keep_ids.contains(bid.as_str()));
        distills.retain(|bid, _| keep_ids.contains(bid.as_str()));
    }
    prov.retain(|bid, _| active_agent_blocks.contains(bid));

    let block_text_by_id: BTreeMap<&str, &str> = blocks
        .iter()
        .map(|b| (b.block_id.trim(), b.content.as_str()))
        .collect();

    if let Some(Value::Object(patch_map)) =
        patch.and_then(|v| v.get("agent_block_provenance_patch"))
    {
        for (raw_bid, val) in patch_map {
            let bid = raw_bid.trim();
            if bid.is_empty() || !active_agent_blocks.contains(bid) {
                continue;
            }
            if let Ok(mut entry) = serde_json::from_value::<AgentBlockProvenance>(val.clone()) {
                entry.model = entry
                    .model
                    .as_deref()
                    .and_then(|m| normalize_model_id(m).ok());
                if entry.original_text.is_none() {
                    if let Some(txt) = block_text_by_id.get(bid) {
                        entry.original_text = Some((*txt).to_owned());
                    }
                }
                prov.insert(bid.to_owned(), entry);
            }
        }
    }

    for bid in active_agent_blocks {
        let entry = prov.entry(bid.clone()).or_default();
        if entry.original_text.is_none() {
            if let Some(txt) = block_text_by_id.get(bid.as_str()) {
                entry.original_text = Some((*txt).to_owned());
            }
        }
    }

    if let Some(Value::Object(dist_patch)) = patch.and_then(|v| v.get("pending_distills_patch")) {
        for (raw_bid, val) in dist_patch {
            if let Some(arr) = val.as_array() {
                for item in arr {
                    if let Some(tid) = item.as_str() {
                        push_pending_distill_id(&mut distills, raw_bid, tid);
                    }
                }
            }
        }
    }

    (prov, distills)
}

/// Record a `human_edit_of_ai` `dpo_pairs` contrast and promote `source_turn_id` to
/// `pending_distills` when human typing in CM6 reclaims an AI-authored block.
pub(crate) fn on_human_reclaim_agent_block_in_tx(
    tx: &Transaction<'_>,
    doc_id: &str,
    block_id: &str,
    current_block_text: &str,
    provenance: &mut BTreeMap<String, AgentBlockProvenance>,
    pending_distills: &mut BTreeMap<String, Vec<String>>,
    now: i64,
) -> Result<(), StoreError> {
    let Some(removed) = provenance.remove(block_id) else {
        return Ok(());
    };
    if let Some(ref turn_id) = removed.source_turn_id {
        push_pending_distill_id(pending_distills, block_id, turn_id);
    }
    let Some(ref original_text) = removed.original_text else {
        return Ok(());
    };
    let pref = current_block_text.trim();
    let rej = original_text.trim();
    if pref.is_empty() || rej.is_empty() || pref == rej {
        return Ok(());
    }
    super::posture::ensure_dpo_model_columns(tx)?;
    let norm_model = removed
        .model
        .as_deref()
        .and_then(|m| normalize_model_id(m).ok());
    let proposer_pk: Option<String> = if let Some(ref m) = norm_model {
        let dsh_label = format!("dsh:{m}");
        let comp_label = format!("stet:composition:{m}");
        tx.query_row(
            "SELECT pubkey FROM actors \
             WHERE display_name = ?1 OR display_name = ?2 \
             ORDER BY created_at, pubkey LIMIT 1",
            params![dsh_label, comp_label],
            |row| row.get(0),
        )
        .optional()?
    } else {
        None
    };

    let mut hasher = Sha256::new();
    hasher.update(b"stet.dpo.reclaim.v1\0");
    hasher.update(doc_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(block_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(rej.as_bytes());
    hasher.update(b"\0");
    hasher.update(pref.as_bytes());
    let dpo_id = format!("dpo_{}", &hex::encode(hasher.finalize())[..24]);

    tx.execute(
        "INSERT INTO dpo_pairs(id, meme_or_node_id, prompt_context, preferred_text, \
                               rejected_text, signal_source, weight, created_at, \
                               proposer_pubkey, model_id) \
         VALUES (?1, ?2, ?3, ?4, ?5, 'human_edit_of_ai', 1.0, ?6, ?7, ?8) \
         ON CONFLICT(id) DO NOTHING",
        params![
            dpo_id,
            doc_id,
            format!("human rewrite of agent composition block `{block_id}`"),
            pref,
            rej,
            now,
            proposer_pk,
            norm_model,
        ],
    )?;
    Ok(())
}

// ---- Idempotent Cross-Surface Arrow Helper ------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(crate) fn ensure_canon_or_proposed_arrow_in_tx(
    tx: &Transaction<'_>,
    source_id: &str,
    target_id: &str,
    role: ArrowRole,
    arrow_type: ArrowType,
    author_pubkey: &str,
    status: ArrowStatus,
    rationale: Option<String>,
    meta_json: Option<String>,
    attest_by_root: bool,
    now: i64,
) -> Result<(String, bool), StoreError> {
    if source_id == target_id {
        return Err(StoreError::InvalidInput(
            "self-loop arrow is not permitted".into(),
        ));
    }
    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM arrows \
             WHERE source_id = ?1 AND target_id = ?2 AND role = ?3 AND type = ?4 \
               AND status <> 'pruned' AND valid_until IS NULL \
             ORDER BY CASE status WHEN 'canon' THEN 0 ELSE 1 END, created_at, id LIMIT 1",
            params![source_id, target_id, role.as_str(), arrow_type.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        return Ok((id, true));
    }
    let arrow_id = insert_arrow_returning_id_in_tx(
        tx,
        &NewArrow {
            id: String::new(),
            source_id: source_id.to_owned(),
            target_id: target_id.to_owned(),
            role,
            arrow_type,
            author_pubkey: author_pubkey.to_owned(),
            status,
            rationale,
            meta_json,
            valid_from: now,
            valid_until: None,
            created_at: now,
        },
    )?;
    if attest_by_root && status == ArrowStatus::Canon {
        insert_root_attestation_in_tx(tx, &arrow_id, AttestationStanding::Canon, None, now)?;
    }
    upsert_witness_if_source_node_in_tx(tx, source_id, &arrow_id, true, now)?;
    Ok((arrow_id, false))
}

// ---- `Vault` Methods (`mint_quote_span`, `stage_prompt_trace`, Turn Engagement) -----------

fn char_slice_bounds(
    haystack: &str,
    quote_text: Option<&str>,
    start: Option<i64>,
    end: Option<i64>,
) -> (i64, i64, String) {
    let total_chars = haystack.chars().count() as i64;
    if total_chars == 0 {
        return (0, 1, " ".to_owned());
    }
    if let Some(q) = quote_text.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(byte_pos) = haystack.find(q) {
            let c_start = haystack[..byte_pos].chars().count() as i64;
            let c_len = q.chars().count() as i64;
            return (c_start, c_start + c_len.max(1), q.to_owned());
        }
    }
    if let (Some(s), Some(e)) = (start, end) {
        let cs = s.clamp(0, (total_chars - 1).max(0));
        let ce = e.clamp(cs + 1, total_chars);
        let slice: String = haystack
            .chars()
            .skip(cs as usize)
            .take((ce - cs) as usize)
            .collect();
        if !slice.is_empty() {
            return (cs, ce, slice);
        }
    }
    (0, total_chars, haystack.to_owned())
}

impl Vault {
    /// `mint_quote_span`: create or reuse a content-addressed `kind = 'span'` node anchored via
    /// `structural.span_of` to a settled `block` node (or an immutable `quote_anchor` `snapshot`
    /// when quoting an unsettled `live_projections` draft block).
    pub fn mint_quote_span(
        &self,
        request: MintQuoteSpanRequest,
    ) -> Result<MintQuoteSpanOutcome, StoreError> {
        let doc_id = request.doc_id.trim().to_owned();
        if doc_id.is_empty() {
            return Err(StoreError::InvalidInput("doc_id must not be empty".into()));
        }
        let block_id = request
            .block_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        self.writer.write_value(move |tx| {
            let Some(doc_node) = node_in_tx(tx, &doc_id)? else {
                return Err(StoreError::PostNotFound(doc_id));
            };
            if super::privacy::is_off_the_record_local_meta(&doc_node.local_meta_json) {
                return Err(StoreError::InvalidInput(
                    "cannot mint persistent quote span from an Off-the-Record scratchpad".into(),
                ));
            }
            let eff_vis = effective_visibility_in(tx, &doc_id)?.unwrap_or(doc_node.visibility);
            let (root_pubkey, _) = root_seed(tx)?;
            let now = now_ms().max(doc_node.created_at + 1);

            // Resolve parent node + anchor_tx_id:
            // 1. Live projection for `(doc_id, block_id)` -> match identical settled block if one
            //    exists, else mint/reuse an immutable `quote_anchor` `snapshot` under `doc_id`.
            // 2. Latest settled block for `(doc_id, block_id)` if no live projection exists.
            // 3. Fallback to `doc_node`.
            let (parent_node_id, parent_content, anchor_tx_id) = if let Some(ref bid) = block_id {
                let live_row: Option<(String, i64)> = tx
                    .query_row(
                        "SELECT content, updated_at FROM live_projections \
                         WHERE doc_id = ?1 AND block_id = ?2",
                        params![doc_id, bid],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let settled_row: Option<(String, String, i64)> = tx
                    .query_row(
                        "SELECT id, content, created_at FROM nodes \
                         WHERE parent_id = ?1 AND kind = 'block' \
                           AND json_extract(meta_json, '$.settled_from.block_id') = ?2 \
                         ORDER BY created_at DESC, id DESC LIMIT 1",
                        params![doc_id, bid],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;

                match (live_row, settled_row) {
                    (Some((live_text, live_updated)), Some((s_id, s_text, _)))
                        if live_text == s_text && !s_text.is_empty() =>
                    {
                        (
                            s_id,
                            s_text,
                            request.anchor_tx_id.unwrap_or(live_updated).max(1),
                        )
                    }
                    (Some((live_text, live_updated)), _) if !live_text.is_empty() => {
                        let anchor = request.anchor_tx_id.unwrap_or(live_updated).max(1);
                        let existing_snap: Option<String> = tx
                            .query_row(
                                "SELECT id FROM nodes \
                                 WHERE parent_id = ?1 AND kind = 'snapshot' AND content = ?2 \
                                   AND json_extract(meta_json, '$.snapshot_role') = 'quote_anchor' \
                                   AND json_extract(meta_json, '$.block_id') = ?3 \
                                 ORDER BY created_at DESC, id LIMIT 1",
                                params![doc_id, live_text, bid],
                                |row| row.get(0),
                            )
                            .optional()?;
                        let snap_id = match existing_snap {
                            Some(id) => id,
                            None => {
                                let snap_meta = json!({
                                    "snapshot_role": "quote_anchor",
                                    "block_id": bid,
                                    "anchor_tx_id": anchor,
                                })
                                .to_string();
                                insert_node_with_local_meta_in_tx(
                                    tx,
                                    &NewNode {
                                        id: String::new(),
                                        kind: NodeKind::Snapshot,
                                        author_pubkey: root_pubkey.clone(),
                                        parent_id: Some(doc_id.clone()),
                                        span: None,
                                        content: live_text.clone(),
                                        visibility: eff_vis,
                                        publish_after: None,
                                        heads: Vec::new(),
                                        meta_json: Some(snap_meta),
                                        created_at: now,
                                    },
                                    "{}",
                                )?
                            }
                        };
                        (snap_id, live_text, anchor)
                    }
                    (_, Some((s_id, s_text, s_created))) if !s_text.is_empty() => (
                        s_id,
                        s_text,
                        request.anchor_tx_id.unwrap_or(s_created).max(1),
                    ),
                    _ => (
                        doc_node.id.clone(),
                        doc_node.content.clone(),
                        request.anchor_tx_id.unwrap_or(doc_node.created_at).max(1),
                    ),
                }
            } else {
                (
                    doc_node.id.clone(),
                    doc_node.content.clone(),
                    request.anchor_tx_id.unwrap_or(doc_node.created_at).max(1),
                )
            };

            let (s_start, s_end, slice_text) = char_slice_bounds(
                &parent_content,
                request.quote_text.as_deref(),
                request.span_start,
                request.span_end,
            );

            let existing_span: Option<Node> = tx
                .query_row(
                    &format!(
                        "SELECT {NODE_COLUMNS} FROM nodes \
                         WHERE kind = 'span' AND parent_id = ?1 \
                           AND span_start = ?2 AND span_end = ?3 AND content = ?4 \
                         ORDER BY created_at, id LIMIT 1"
                    ),
                    params![parent_node_id, s_start, s_end, slice_text],
                    row_to_node,
                )
                .optional()?;

            let (span_node, reused) = if let Some(existing) = existing_span {
                (existing, true)
            } else {
                let mut span_meta = Map::new();
                span_meta.insert("doc_id".into(), Value::String(doc_id.clone()));
                span_meta.insert("anchor_tx_id".into(), json!(anchor_tx_id));
                if let Some(ref bid) = block_id {
                    span_meta.insert("block_id".into(), Value::String(bid.clone()));
                }
                let span_id = insert_node_with_local_meta_in_tx(
                    tx,
                    &NewNode {
                        id: String::new(),
                        kind: NodeKind::Span,
                        author_pubkey: root_pubkey.clone(),
                        parent_id: Some(parent_node_id.clone()),
                        span: Some((s_start, s_end)),
                        content: slice_text,
                        visibility: eff_vis,
                        publish_after: None,
                        heads: Vec::new(),
                        meta_json: Some(
                            serde_json::to_string(&Value::Object(span_meta))
                                .map_err(|e| StoreError::Internal(e.to_string()))?,
                        ),
                        created_at: now,
                    },
                    "{}",
                )?;
                let minted = node_in_tx(tx, &span_id)?
                    .ok_or_else(|| StoreError::Internal("minted span node vanished".into()))?;
                (minted, false)
            };

            let (arrow_id, _) = ensure_canon_or_proposed_arrow_in_tx(
                tx,
                &span_node.id,
                &parent_node_id,
                ArrowRole::Structural,
                ArrowType::SpanOf,
                &root_pubkey,
                ArrowStatus::Canon,
                Some(format!("quoted span [{s_start}..{s_end}]")),
                Some(
                    json!({
                        "doc_id": doc_id,
                        "block_id": block_id,
                        "span_start": s_start,
                        "span_end": s_end,
                        "anchor_tx_id": anchor_tx_id,
                    })
                    .to_string(),
                ),
                true,
                now,
            )?;
            let _ = arrow_in_tx(tx, &arrow_id)?;

            Ok(MintQuoteSpanOutcome {
                doc_id,
                parent_node_id,
                span_node,
                arrow_id,
                anchor_tx_id,
                reused,
            })
        })
    }

    /// `stage_prompt_trace`: evaluate a pre-submit Head Prompter `@stet/trace` session against the
    /// Paste-Ratio & Typing Gate, buffering genuinely typed or revised prompts (`paste_ratio <= 0.50`)
    /// for `import_dsh_turn` so every human-typed prompt mints a `traced` `turn_user` node + L2
    /// prompt burst snapshot while paste-dominated dumps stay untraced `signed` turns.
    pub fn stage_prompt_trace(
        &self,
        request: StagePromptTraceRequest,
    ) -> Result<StagePromptTraceOutcome, StoreError> {
        let prompt_trimmed = request.prompt_text.trim();
        if prompt_trimmed.is_empty() {
            return Err(StoreError::InvalidInput(
                "prompt_text must be a non-empty string".into(),
            ));
        }

        let mut all_events: Vec<Value> = request.events;
        for batch in request.batches {
            if let Some(arr) = batch.get("events").and_then(Value::as_array) {
                all_events.extend(arr.iter().cloned());
            }
        }
        if all_events.is_empty() {
            return Ok(StagePromptTraceOutcome {
                staged: false,
                qualifies_for_trace: false,
                typed_bytes: 0,
                paste_bytes: 0,
                paste_ratio: 0.0,
                deleted_chars: 0,
                undo_count: 0,
                high_friction_bursts: 0,
                burst_count: 0,
                trace_commitment: None,
            });
        }

        let parsed = convert_pulse_events("dsh_prompt_draft", &all_events)?;
        let total_input = parsed.paste_bytes.saturating_add(parsed.typed_bytes);
        let paste_ratio = if total_input <= 0 {
            0.0
        } else {
            TraceCommitment::round_paste_ratio(
                (parsed.paste_bytes as f64 / total_input as f64).clamp(0.0, 1.0),
            )
        };

        let thresholds = BurstThresholds::default();
        let max_hw = parsed
            .burst_events
            .iter()
            .map(|e| e.hw_ts_us)
            .max()
            .unwrap_or(0);
        let drafts = analyze(
            &parsed.burst_events,
            &thresholds,
            max_hw.saturating_add(thresholds.pause_us + 1),
        );

        let deleted_chars: usize = drafts.iter().map(|d| d.chars_deleted as usize).sum();
        let explicit_undos = parsed
            .burst_events
            .iter()
            .filter(|ev| matches!(ev.pulse.as_ref().map(|p| &p.kind), Some(L0Kind::Undo)))
            .count();
        let burst_undos: usize = drafts.iter().map(|d| d.undo_count as usize).sum();
        let undo_count = explicit_undos.max(burst_undos);
        let high_friction_bursts = drafts.iter().filter(|d| d.high_friction).count();
        let revision_bursts = drafts
            .iter()
            .filter(|d| d.is_revision() || d.undo_count > 0)
            .count();

        let qualifies = !drafts.is_empty()
            && paste_ratio <= MAX_TRACED_PROMPT_PASTE_RATIO
            && (parsed.typed_bytes >= MIN_TRACED_PROMPT_TYPED_BYTES
                || deleted_chars >= MIN_TRACED_PROMPT_DELETED_CHARS
                || undo_count >= 1
                || high_friction_bursts >= 1);

        if !qualifies {
            return Ok(StagePromptTraceOutcome {
                staged: false,
                qualifies_for_trace: false,
                typed_bytes: parsed.typed_bytes,
                paste_bytes: parsed.paste_bytes,
                paste_ratio,
                deleted_chars,
                undo_count,
                high_friction_bursts,
                burst_count: drafts.len(),
                trace_commitment: None,
            });
        }

        let now = now_ms();
        let base_ts_ms = now.saturating_sub((max_hw / 1_000) as i64).max(1);
        let exact_paste_ratio = if total_input <= 0 {
            0.0
        } else {
            (parsed.paste_bytes as f64 / total_input as f64).clamp(0.0, 1.0)
        };
        let total_draft_chars: u64 = drafts.iter().map(|d| d.chars_inserted).sum();
        let mut leaves = Vec::with_capacity(drafts.len());
        let mut cum_chars: u64 = 0;
        let mut assigned_pasted: u64 = 0;
        let mut next_seq: u64 = 0;

        for (idx, draft) in drafts.iter().enumerate() {
            let ts_ms = base_ts_ms + (draft.t_end_hw_us / 1_000) as i64;
            let del_u32 = u32::try_from(draft.chars_deleted).unwrap_or(u32::MAX);

            if parsed.paste_bytes == 0 {
                let head_seed = format!(
                    "prompt:{idx}:{}:{}:{}",
                    draft.t_end_hw_us, draft.chars_inserted, draft.chars_deleted
                );
                leaves.push(TraceLeaf {
                    seq: next_seq,
                    timestamp_ms: ts_ms,
                    chars_inserted: u32::try_from(draft.chars_inserted).unwrap_or(u32::MAX),
                    chars_deleted: del_u32,
                    pasted: false,
                    head_hash: schema::sha256_hex(head_seed.as_bytes()),
                });
                next_seq += 1;
            } else if total_draft_chars == 0 && idx + 1 == drafts.len() {
                let typed_u32 = u32::try_from(parsed.typed_bytes.max(0)).unwrap_or(u32::MAX);
                let pasted_u32 = u32::try_from(parsed.paste_bytes.max(0)).unwrap_or(u32::MAX);
                if typed_u32 > 0 || del_u32 > 0 {
                    let typed_seed = format!(
                        "prompt:{idx}:typed:{}:{typed_u32}:{del_u32}",
                        draft.t_end_hw_us
                    );
                    leaves.push(TraceLeaf {
                        seq: next_seq,
                        timestamp_ms: ts_ms,
                        chars_inserted: typed_u32,
                        chars_deleted: del_u32,
                        pasted: false,
                        head_hash: schema::sha256_hex(typed_seed.as_bytes()),
                    });
                    next_seq += 1;
                }
                if pasted_u32 > 0 {
                    let pasted_seed =
                        format!("prompt:{idx}:pasted:{}:{pasted_u32}:0", draft.t_end_hw_us);
                    leaves.push(TraceLeaf {
                        seq: next_seq,
                        timestamp_ms: ts_ms,
                        chars_inserted: pasted_u32,
                        chars_deleted: 0,
                        pasted: true,
                        head_hash: schema::sha256_hex(pasted_seed.as_bytes()),
                    });
                    next_seq += 1;
                }
            } else {
                cum_chars = cum_chars.saturating_add(draft.chars_inserted);
                let next_pasted_cum = ((cum_chars as f64) * exact_paste_ratio).round() as u64;
                let pasted_u64 = next_pasted_cum
                    .saturating_sub(assigned_pasted)
                    .min(draft.chars_inserted);
                let typed_u64 = draft.chars_inserted.saturating_sub(pasted_u64);
                assigned_pasted = assigned_pasted.saturating_add(pasted_u64);

                let typed_u32 = u32::try_from(typed_u64).unwrap_or(u32::MAX);
                let pasted_u32 = u32::try_from(pasted_u64).unwrap_or(u32::MAX);

                if typed_u32 > 0 || pasted_u32 == 0 {
                    let typed_seed = format!(
                        "prompt:{idx}:typed:{}:{typed_u32}:{del_u32}",
                        draft.t_end_hw_us
                    );
                    leaves.push(TraceLeaf {
                        seq: next_seq,
                        timestamp_ms: ts_ms,
                        chars_inserted: typed_u32,
                        chars_deleted: del_u32,
                        pasted: false,
                        head_hash: schema::sha256_hex(typed_seed.as_bytes()),
                    });
                    next_seq += 1;
                }
                if pasted_u32 > 0 {
                    let pasted_del = if typed_u32 == 0 { del_u32 } else { 0 };
                    let pasted_seed = format!(
                        "prompt:{idx}:pasted:{}:{pasted_u32}:{pasted_del}",
                        draft.t_end_hw_us
                    );
                    leaves.push(TraceLeaf {
                        seq: next_seq,
                        timestamp_ms: ts_ms,
                        chars_inserted: pasted_u32,
                        chars_deleted: pasted_del,
                        pasted: true,
                        head_hash: schema::sha256_hex(pasted_seed.as_bytes()),
                    });
                    next_seq += 1;
                }
            }
        }
        let commitment = TraceCommitment::from_leaves(&leaves, revision_bursts as u32)?;

        let events_jcs = signing::canonicalize_jcs(&Value::Array(all_events));
        let batch_hash = schema::sha256_hex(events_jcs.as_bytes());
        let raw_hash = schema::sha256_hex(prompt_trimmed.as_bytes());
        let stripped = normalize_prompt_for_match(prompt_trimmed);
        let stripped_hash = schema::sha256_hex(stripped.as_bytes());
        let stripped_prefix: String = stripped.chars().take(64).collect();

        self.prompt_traces.push(StagedPromptTrace {
            raw_hash,
            stripped_hash,
            stripped_prefix,
            events_jcs,
            batch_hash,
            event_count: parsed.burst_events.len(),
            paste_bytes: parsed.paste_bytes,
            typed_bytes: parsed.typed_bytes,
            min_hw_ts_us: parsed.min_hw_ts_us,
            max_hw_ts_us: parsed.max_hw_ts_us,
            commitment: commitment.clone(),
            staged_at_ms: now,
        });

        Ok(StagePromptTraceOutcome {
            staged: true,
            qualifies_for_trace: true,
            typed_bytes: parsed.typed_bytes,
            paste_bytes: parsed.paste_bytes,
            paste_ratio,
            deleted_chars,
            undo_count,
            high_friction_bursts,
            burst_count: drafts.len(),
            trace_commitment: Some(commitment),
        })
    }
}

// ---- Turn-to-Essay Transaction Wiring (called inside `import_dsh_turn`) --------------------

pub(crate) fn merge_engaged_refs(
    prompt_text: &str,
    explicit: &[EngagedEssayRef],
) -> Vec<EngagedEssayRef> {
    let mut merged = parse_stet_refs_from_prompt(prompt_text);
    for item in explicit {
        let doc_id = item.doc_id.trim();
        if doc_id.is_empty() {
            continue;
        }
        let dup = merged.iter().any(|m| {
            m.doc_id == doc_id
                && m.kind == item.kind
                && m.block_id == item.block_id
                && m.span_id == item.span_id
                && m.action == item.action
        });
        if !dup {
            let mut clean = item.clone();
            clean.doc_id = doc_id.to_owned();
            merged.push(clean);
        }
    }
    merged
}

pub(crate) fn compute_turn_visibility_in_tx(
    tx: &Transaction<'_>,
    refs: &[EngagedEssayRef],
) -> Result<Visibility, StoreError> {
    let mut turn_vis = Visibility::Staged;
    for item in refs {
        if let Some(doc_vis) = effective_visibility_in(tx, &item.doc_id)? {
            turn_vis = max_visibility(turn_vis, doc_vis);
        }
        if let Some(ref sid) = item.span_id {
            if let Some(span_vis) = effective_visibility_in(tx, sid)? {
                turn_vis = max_visibility(turn_vis, span_vis);
            }
        }
    }
    Ok(turn_vis)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn wire_imported_turn_engagement_in_tx(
    tx: &Transaction<'_>,
    prompt_node_id: &str,
    response_node_id: &str,
    root_pubkey: &str,
    bot_pubkey: &str,
    model: Option<&str>,
    session_id: &str,
    turn: i64,
    started_at_ms: i64,
    ended_at_ms: i64,
    staged_trace: Option<StagedPromptTrace>,
    refs: &[EngagedEssayRef],
    tool_events: &[ImportedToolEvent],
) -> Result<(), StoreError> {
    // 1. Persist Prompt-Grade `@stet/trace` batches & L2 burst snapshots (`WP-B`).
    if let Some(staged) = staged_trace {
        tx.execute(
            "INSERT INTO v8_trace_batches(doc_id, session_id, batch_seq, event_count, \
                                          paste_bytes, typed_bytes, min_hw_ts_us, max_hw_ts_us, \
                                          batch_hash, events_json, created_at) \
             VALUES (?1, 'dsh_prompt', 0, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
             ON CONFLICT(session_id, doc_id, batch_seq) DO NOTHING",
            params![
                prompt_node_id,
                staged.event_count as i64,
                staged.paste_bytes,
                staged.typed_bytes,
                staged.min_hw_ts_us,
                staged.max_hw_ts_us,
                staged.batch_hash,
                staged.events_jcs,
                started_at_ms
            ],
        )?;
        let compiled = rebuild_bursts_and_trace_in_tx(tx, prompt_node_id, started_at_ms, true)?;
        for burst_nid in compiled.burst_node_ids {
            let _ = ensure_canon_or_proposed_arrow_in_tx(
                tx,
                prompt_node_id,
                &burst_nid,
                ArrowRole::Compilation,
                ArrowType::CompilesFrom,
                root_pubkey,
                ArrowStatus::Canon,
                Some("traced prompt compiled from L2 typing burst".into()),
                Some(json!({"session_id": session_id, "turn": turn}).to_string()),
                true,
                started_at_ms,
            )?;
        }
    }

    // 2. Persist `post_tool_events` (`WP-A`).
    for ev in tool_events {
        let run_id = ev.run_id.trim();
        if run_id.is_empty() || ev.seq < 0 {
            continue;
        }
        let valid_type = matches!(
            ev.event_type.as_str(),
            "tool_call" | "tool_result" | "subagent_start" | "subagent_complete"
        );
        if !valid_type {
            continue;
        }
        let payload_obj = if ev.payload.is_object() {
            ev.payload.clone()
        } else {
            json!({"value": ev.payload})
        };
        let payload_str = serde_json::to_string(&payload_obj)
            .map_err(|e| StoreError::Internal(format!("serialize tool payload: {e}")))?;
        let mut hasher = Sha256::new();
        hasher.update(b"stet.tool_event.v1\0");
        hasher.update(response_node_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(run_id.as_bytes());
        hasher.update(ev.seq.to_le_bytes());
        let event_id = format!("pte_{}", &hex::encode(hasher.finalize())[..24]);
        tx.execute(
            "INSERT INTO post_tool_events(id, node_id, run_id, seq, event_type, payload_json, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
             ON CONFLICT(run_id, seq) DO NOTHING",
            params![
                event_id,
                response_node_id,
                run_id,
                ev.seq,
                ev.event_type,
                payload_str,
                ev.created_at.unwrap_or(ended_at_ms).max(0),
            ],
        )?;
    }

    // 3. Wire Cross-Surface Macro & Micro Engagement Arrows + Essay Provenance Backfill (`WP-A`).
    let norm_model = model.and_then(|m| normalize_model_id(m).ok());
    let mut prompted_docs: BTreeSet<String> = BTreeSet::new();

    for item in refs {
        let Some(doc_node) = node_in_tx(tx, &item.doc_id)? else {
            continue;
        };
        if prompted_docs.insert(doc_node.id.clone()) {
            let _ = ensure_canon_or_proposed_arrow_in_tx(
                tx,
                prompt_node_id,
                &doc_node.id,
                ArrowRole::Associative,
                ArrowType::Namespaced(PRED_PROMPTS_ON.to_owned()),
                root_pubkey,
                ArrowStatus::Canon,
                Some(format!("DSH turn {turn} engaged essay `{}`", doc_node.id)),
                Some(
                    json!({
                        "session_id": session_id,
                        "turn": turn,
                        "kind": item.kind,
                    })
                    .to_string(),
                ),
                true,
                started_at_ms,
            )?;
        }

        let kind_str = item.kind.as_deref().unwrap_or("");
        let is_quote = kind_str == "quoted_passage" || item.span_id.is_some();
        if is_quote {
            let quote_target = if let Some(ref sid) = item.span_id {
                if node_in_tx(tx, sid)?.is_some() {
                    Some(sid.clone())
                } else {
                    None
                }
            } else {
                None
            }
            .or_else(|| {
                let bid = item.block_id.as_deref()?;
                tx.query_row(
                    "SELECT id FROM nodes \
                     WHERE parent_id = ?1 AND kind = 'block' \
                       AND json_extract(meta_json, '$.settled_from.block_id') = ?2 \
                     ORDER BY created_at DESC, id DESC LIMIT 1",
                    params![doc_node.id, bid],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .ok()
                .flatten()
            })
            .unwrap_or_else(|| doc_node.id.clone());

            let _ = ensure_canon_or_proposed_arrow_in_tx(
                tx,
                prompt_node_id,
                &quote_target,
                ArrowRole::Associative,
                ArrowType::Namespaced(PRED_QUOTES.to_owned()),
                root_pubkey,
                ArrowStatus::Canon,
                Some(format!("DSH turn {turn} quoted passage")),
                Some(
                    json!({
                        "doc_id": doc_node.id,
                        "block_id": item.block_id,
                        "span_id": item.span_id,
                        "anchor_tx_id": item.anchor_tx_id,
                    })
                    .to_string(),
                ),
                true,
                started_at_ms,
            )?;
        }

        let is_edit = kind_str == "composition_edit"
            || matches!(
                item.action.as_deref(),
                Some("write" | "replace" | "replace_block" | "create")
            );
        if is_edit {
            let _ = ensure_canon_or_proposed_arrow_in_tx(
                tx,
                response_node_id,
                &doc_node.id,
                ArrowRole::Associative,
                ArrowType::Namespaced(PRED_EDITS_DRAFT.to_owned()),
                root_pubkey,
                ArrowStatus::Canon,
                Some(format!(
                    "DSH turn {turn} edited composition via {}",
                    item.action.as_deref().unwrap_or("stet_composition")
                )),
                Some(
                    json!({
                        "session_id": session_id,
                        "turn": turn,
                        "action": item.action,
                        "block_ids": item.block_ids,
                        "before_head_hash": item.before_head_hash,
                        "after_head_hash": item.after_head_hash,
                        "model": norm_model,
                        "bot_pubkey": bot_pubkey,
                    })
                    .to_string(),
                ),
                true,
                ended_at_ms,
            )?;
        }

        // Update `local_meta_json` on `doc_node.id` to backfill `source_turn_id` on touched
        // `agent_block_provenance` entries or record `pending_distills` on quoted/sparred blocks.
        let latest_local_meta: String = tx.query_row(
            "SELECT local_meta_json FROM nodes WHERE id = ?1",
            params![doc_node.id],
            |row| row.get(0),
        )?;
        let active_agent_blocks: BTreeSet<String> = {
            let mut out = BTreeSet::new();
            if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&latest_local_meta) {
                if let Some(Value::Array(arr)) = m.get("agent_blocks") {
                    for v in arr {
                        if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            out.insert(s.to_owned());
                        }
                    }
                }
            }
            out
        };
        let mut prov = read_agent_provenance_map(&latest_local_meta);
        let mut distills = read_pending_distills_map(&latest_local_meta);
        let mut meta_changed = false;

        if is_edit {
            let target_bids: Vec<String> = if !item.block_ids.is_empty() {
                item.block_ids.clone()
            } else if let Some(ref bid) = item.block_id {
                vec![bid.clone()]
            } else {
                active_agent_blocks.iter().cloned().collect()
            };
            for bid in target_bids {
                if !active_agent_blocks.contains(&bid) {
                    continue;
                }
                let entry = prov.entry(bid.clone()).or_default();
                entry.source_turn_id = Some(response_node_id.to_owned());
                entry.session_id = Some(session_id.to_owned());
                entry.turn = Some(turn);
                if entry.model.is_none() {
                    entry.model.clone_from(&norm_model);
                }
                if entry.original_text.is_none() {
                    if let Some(live_txt) = tx
                        .query_row(
                            "SELECT content FROM live_projections WHERE doc_id = ?1 AND block_id = ?2",
                            params![doc_node.id, bid],
                            |row| row.get::<_, String>(0),
                        )
                        .optional()?
                    {
                        entry.original_text = Some(live_txt);
                    }
                }
                meta_changed = true;
            }
        } else if let Some(ref bid) = item.block_id {
            if !active_agent_blocks.contains(bid) {
                push_pending_distill_id(&mut distills, bid, response_node_id);
                meta_changed = true;
            }
        }

        if meta_changed {
            let updated_local_meta = write_provenance_and_distills_into_local_meta(
                &latest_local_meta,
                &prov,
                &distills,
            )?;
            tx.execute(
                "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                params![updated_local_meta, doc_node.id],
            )?;
        }
    }

    Ok(())
}

/// Discover engaged `turn_user` and `turn_assistant` nodes for `doc_id` (and its child blocks/spans)
/// for `burst_graph`.
pub(crate) fn load_engaged_prompt_nodes_in(
    conn: &Connection,
    doc_id: Option<&str>,
    focal_ids: &BTreeSet<String>,
) -> Result<Vec<Node>, StoreError> {
    let Some(doc) = doc_id else {
        return Ok(Vec::new());
    };
    let mut target_scope = focal_ids.clone();
    target_scope.insert(doc.to_owned());
    // Include any `span` nodes anchored under `doc` or its child blocks/snapshots.
    {
        let mut stmt = conn.prepare(
            "SELECT id FROM nodes WHERE kind = 'span' AND (parent_id = ?1 OR parent_id IN ( \
               SELECT id FROM nodes WHERE parent_id = ?1 \
             ))",
        )?;
        let rows = stmt.query_map(params![doc], |row| row.get::<_, String>(0))?;
        for row in rows {
            target_scope.insert(row?);
        }
    }

    let mut turn_ids: BTreeSet<String> = BTreeSet::new();
    {
        let mut stmt = conn.prepare(
            "SELECT a.source_id, a.target_id, ns.kind, nt.kind \
             FROM arrows a \
             JOIN nodes ns ON ns.id = a.source_id \
             JOIN nodes nt ON nt.id = a.target_id \
             WHERE a.status <> 'pruned'",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (src, dst, src_kind, dst_kind) = row?;
            let src_is_turn = src_kind == "turn_user" || src_kind == "turn_assistant";
            let dst_is_turn = dst_kind == "turn_user" || dst_kind == "turn_assistant";
            if src_is_turn && target_scope.contains(&dst) {
                turn_ids.insert(src.clone());
            }
            if dst_is_turn && target_scope.contains(&src) {
                turn_ids.insert(dst);
            }
        }
    }

    // Expand each matched `turn_user` to its direct `turn_assistant` child (and vice versa) so a
    // complete prompt+response pair is visible together in the 2D map.
    let seed_turns: Vec<String> = turn_ids.iter().cloned().collect();
    for tid in seed_turns {
        if let Some(parent_id) = conn
            .query_row(
                "SELECT parent_id FROM nodes WHERE id = ?1 AND kind = 'turn_assistant'",
                params![tid],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
        {
            turn_ids.insert(parent_id);
        }
        let mut cstmt =
            conn.prepare("SELECT id FROM nodes WHERE parent_id = ?1 AND kind = 'turn_assistant'")?;
        let rows = cstmt.query_map(params![tid], |row| row.get::<_, String>(0))?;
        for row in rows {
            turn_ids.insert(row?);
        }
    }

    let mut out = Vec::new();
    for tid in turn_ids {
        if let Some(node) = conn
            .query_row(
                &format!("SELECT {NODE_COLUMNS} FROM nodes WHERE id = ?1"),
                params![tid],
                row_to_node,
            )
            .optional()?
        {
            out.push(node);
        }
    }
    out.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}
