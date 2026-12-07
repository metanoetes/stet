//! The IPC contract between the webview and the store, with no Tauri in it.
//!
//! Everything the four commands accept or return is defined and validated HERE, so `cargo test` (no webview)
//! covers the contract; `commands/` only moves bytes between the IPC layer and these types.
//!
//! - Request DTOs are snake_case (they mirror the SQL columns); responses are camelCase (`{ commitSeq }`).
//! - Every request DTO is `deny_unknown_fields`: a drifting TypeScript type fails loudly instead of being ignored.
//! - Hex is lowercase only. Automerge normalises authors to lowercase (S3), so an upper-case value here is a bug
//!   upstream and is rejected rather than silently folded.
//! - Binary payloads never go through JSON: change bytes arrive as a raw IPC body, and `load_doc` answers with the
//!   length-prefixed frame below (`contract/fixtures/doc_frame_v1.hex` is the golden vector for both languages).

use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use super::bursts::StoredBurst;
use super::changes::NewChange;
use super::model_configs::ModelConfigRecord;
use super::vault::VaultError;
use super::StoreError;
use crate::core::identity::IdentityError;
use crate::core::models::{validate_base_url, ConfigId, ModelConfig, ModelError, ProviderKind};
use crate::core::taste::{DocScope, ResetTarget, Scope as TasteScope, TraitState};
use crate::keychain::ModelKeyError;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {field}: {why}")]
pub struct WireError {
    pub field: &'static str,
    pub why: String,
}

fn bad(field: &'static str, why: impl Into<String>) -> WireError {
    WireError { field, why: why.into() }
}

type Res<T> = std::result::Result<T, WireError>;

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

/// Lowercase hex only; even length; non-empty.
pub fn hex_decode(field: &'static str, s: &str) -> Res<Vec<u8>> {
    if s.is_empty() || s.len() % 2 != 0 {
        return Err(bad(field, "expected non-empty, even-length lowercase hex"));
    }
    let nib = |c: u8| match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        _ => Err(bad(field, "expected lowercase hex")),
    };
    s.as_bytes().chunks(2).map(|p| Ok(nib(p[0])? << 4 | nib(p[1])?)).collect()
}

fn hex32(field: &'static str, s: &str) -> Res<[u8; 32]> {
    hex_decode(field, s)?.try_into().map_err(|_| bad(field, "expected 32 bytes (64 hex characters)"))
}

pub fn validate_doc_id(s: &str) -> Res<()> {
    if s.len() == 32 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(())
    } else {
        Err(bad("doc_id", "expected 32 lowercase hex characters"))
    }
}

/// `nodes.node_id`: `n_` + 12 lowercase base-36 characters (`0001_init.sql` checks `GLOB 'n_[0-9a-z]*'`, length 14).
pub fn validate_node_id(s: &str) -> Res<()> {
    let ok = s.len() == 14 && s.starts_with("n_") && s[2..].bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'z'));
    if ok {
        Ok(())
    } else {
        Err(bad("node_id", "expected 'n_' followed by 12 lowercase letters or digits"))
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// append_change

/// The `x-stet-meta` header of `append_change`; the change bytes are the raw body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeMetaIn {
    pub doc_id: String,
    /// Automerge change hash, 64 lowercase hex. Rust never parses the CRDT, so it cannot recompute this.
    pub hash: String,
    /// Automerge actor id, lowercase hex (random per session).
    pub actor: String,
    pub seq: i64,
    /// x-only pubkey, 64 lowercase hex, or null for a change nobody signed (never the case for a Phase 1 human edit).
    pub author: Option<String>,
    pub am_time_s: i64,
    pub deps: Vec<String>,
    pub ingested_ms: i64,
    /// The frontier the webview saw AFTER this change (64-hex hashes). With `texts`, this is the projection's stamp.
    #[serde(default)]
    pub heads: Vec<String>,
    /// The paragraphs this change touched, with the text each holds now (D1: `0008_node_text`). Written in the same
    /// transaction as the change, so no reader can see the change without the text it produced.
    #[serde(default)]
    pub texts: Vec<ProjectedTextIn>,
}

/// One paragraph as the webview projected it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectedTextIn {
    pub node_id: String,
    pub text: String,
    /// Who typed which characters, from the document's `ai` / `ai_modified` marks (`0009`). Absent = not counted.
    #[serde(default)]
    pub attribution: Option<AttributionIn>,
}

/// The mark counts for one paragraph. Characters, not percentages: a reader can add them up and check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct AttributionIn {
    pub human_chars: i64,
    pub ai_chars: i64,
    pub modified_chars: i64,
}

impl ChangeMetaIn {
    /// The change, plus the projection it carries. Everything that can be refused is refused here, before the writer is
    /// asked to commit anything.
    pub fn into_parts(self, bytes: Vec<u8>) -> Res<(NewChange, Vec<String>, Vec<super::text::Projection>)> {
        let change = self.clone().into_new_change(bytes)?;
        let mut heads = Vec::with_capacity(self.heads.len());
        for h in &self.heads {
            let raw = hex32("heads", h)?;
            heads.push(super::wire::hex_encode(&raw));
        }
        if heads.len() > 64 {
            return Err(bad("heads", "at most 64 heads"));
        }
        let mut seen = std::collections::HashSet::new();
        let mut total = 0usize;
        let mut texts = Vec::with_capacity(self.texts.len());
        for t in &self.texts {
            validate_node_id(&t.node_id)?;
            if let Some(a) = &t.attribution {
                if a.human_chars < 0 || a.ai_chars < 0 || a.modified_chars < 0 {
                    return Err(bad("attribution", "character counts are not negative"));
                }
                // The three counts describe the text beside them. More attributed characters than the paragraph has is a
                // disagreement the store cannot resolve, so it is refused rather than averaged.
                if a.human_chars + a.ai_chars + a.modified_chars > t.text.chars().count() as i64 {
                    return Err(bad("attribution", "the counts exceed the paragraph's own length"));
                }
            }
            if !seen.insert(t.node_id.as_str()) {
                return Err(bad("texts", "a paragraph appears twice"));
            }
            let chars = t.text.chars().count();
            if chars > super::text::MAX_PARAGRAPH_CHARS {
                return Err(bad("texts", format!("a paragraph is over {} characters", super::text::MAX_PARAGRAPH_CHARS)));
            }
            total += chars;
            texts.push(super::text::Projection {
                node_id: t.node_id.clone(),
                text: t.text.clone(),
                attribution: t.attribution.map(|a| super::text::Attribution {
                    human_chars: a.human_chars,
                    ai_chars: a.ai_chars,
                    modified_chars: a.modified_chars,
                }),
            });
        }
        if total > super::text::MAX_PROJECTED_CHARS {
            return Err(bad("texts", format!("the projection is over {} characters (the meta header's bound)", super::text::MAX_PROJECTED_CHARS)));
        }
        Ok((change, heads, texts))
    }

    pub fn into_new_change(self, bytes: Vec<u8>) -> Res<NewChange> {
        validate_doc_id(&self.doc_id)?;
        if bytes.is_empty() {
            return Err(bad("body", "an empty change"));
        }
        if self.seq < 1 {
            return Err(bad("seq", "must be >= 1"));
        }
        Ok(NewChange {
            hash: hex32("hash", &self.hash)?,
            actor: hex_decode("actor", &self.actor)?,
            author: self.author.as_deref().map(|a| hex32("author", a)).transpose()?,
            deps: self.deps.iter().map(|d| hex32("deps", d)).collect::<Res<_>>()?,
            doc_id: self.doc_id,
            seq: self.seq,
            am_time_s: self.am_time_s,
            bytes,
            ingested_ms: self.ingested_ms,
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// append_events

/// op_types the Phase 1 deriver may produce. `focus` is a non-change kind and `accept`/`modify`/`dismiss` belong to
/// Phase 4: the schema allows them, this boundary does not (yet).
pub const PHASE1_OP_TYPES: [&str; 7] = ["insert", "delete", "replace", "paste", "cut", "split", "merge"];

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct L1RowIn {
    pub kind: String,
    pub change_hash: String,
    pub ord: i64,
    pub t_ms: i64,
    pub actor_pubkey: String,
    pub node_id: String,
    pub op_type: String,
    pub chars_ins: i64,
    pub chars_del: i64,
    pub inserted: String,
    pub deleted: String,
}

/// A node first seen in this change. `born_row` indexes `rows`; null means the change had no text edit (a
/// reconcile/repair change), and the node is stamped with the latest tx_id instead.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeBirthIn {
    pub node_id: String,
    pub born_kind: String,
    pub parent_id: Option<String>,
    pub born_row: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeEndIn {
    pub node_id: String,
    pub end_kind: String,
    pub merged_into: Option<String>,
    pub end_row: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsBatchIn {
    pub doc_id: String,
    pub rows: Vec<L1RowIn>,
    pub births: Vec<NodeBirthIn>,
    pub ends: Vec<NodeEndIn>,
}

pub struct ValidRow {
    pub change_hash: [u8; 32],
    pub ord: i64,
    pub t_ms: i64,
    pub actor_pubkey: [u8; 32],
    pub node_id: String,
    pub op_type: String,
    pub chars_ins: i64,
    pub chars_del: i64,
    pub inserted: String,
    pub deleted: String,
}

pub struct ValidBatch {
    pub doc_id: String,
    pub rows: Vec<ValidRow>,
    pub births: Vec<NodeBirthIn>,
    pub ends: Vec<NodeEndIn>,
}

impl EventsBatchIn {
    pub fn validate(self) -> Res<ValidBatch> {
        validate_doc_id(&self.doc_id)?;
        let mut rows = Vec::with_capacity(self.rows.len());
        for r in self.rows {
            if r.kind != "change" {
                return Err(bad("kind", format!("{:?}: only 'change' rows are accepted in Phase 1", r.kind)));
            }
            if !PHASE1_OP_TYPES.contains(&r.op_type.as_str()) {
                return Err(bad("op_type", format!("{:?} is not producible in Phase 1", r.op_type)));
            }
            if r.ord < 0 || r.chars_ins < 0 || r.chars_del < 0 {
                return Err(bad("row", "ord, chars_ins and chars_del must be >= 0"));
            }
            rows.push(ValidRow {
                change_hash: hex32("change_hash", &r.change_hash)?,
                actor_pubkey: hex32("actor_pubkey", &r.actor_pubkey)?,
                ord: r.ord,
                t_ms: r.t_ms,
                node_id: r.node_id,
                op_type: r.op_type,
                chars_ins: r.chars_ins,
                chars_del: r.chars_del,
                inserted: r.inserted,
                deleted: r.deleted,
            });
        }
        let n = rows.len();
        if self.births.iter().any(|b| b.born_row.is_some_and(|i| i >= n)) {
            return Err(bad("born_row", "index past the end of rows"));
        }
        if self.ends.iter().any(|e| e.end_row.is_some_and(|i| i >= n)) {
            return Err(bad("end_row", "index past the end of rows"));
        }
        for e in &self.ends {
            match (e.end_kind.as_str(), &e.merged_into) {
                ("merged", Some(_)) | ("deleted", None) => {}
                _ => return Err(bad("end_kind", "'merged' needs merged_into and 'deleted' must not have one")),
            }
        }
        Ok(ValidBatch { doc_id: self.doc_id, rows, births: self.births, ends: self.ends })
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// l2_bursts

pub fn validate_burst_range(doc_id: &str, from_tx: Option<i64>, to_tx: Option<i64>) -> Res<()> {
    validate_doc_id(doc_id)?;
    if from_tx.is_some_and(|v| v < 0) {
        return Err(bad("from_tx", "must be >= 0"));
    }
    if to_tx.is_some_and(|v| v < 0) {
        return Err(bad("to_tx", "must be >= 0"));
    }
    if let (Some(f), Some(t)) = (from_tx, to_tx) {
        if f > t {
            return Err(bad("to_tx", "must be >= from_tx"));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BurstDto {
    pub burst_id: i64,
    pub doc_id: String,
    pub node_id: String,
    pub tx_first: i64,
    pub tx_last: i64,
    pub t_start_ms: i64,
    pub t_end_ms: i64,
    pub close_reason: String,
    pub chars_ins: i64,
    pub chars_del: i64,
    pub del_ins_ratio: Option<f64>,
    pub rewrite_count: i64,
    pub stall_ms: i64,
    pub high_friction: bool,
    pub config_json: String,
}

impl From<StoredBurst> for BurstDto {
    fn from(b: StoredBurst) -> Self {
        Self {
            burst_id: b.burst_id,
            doc_id: b.doc_id,
            node_id: b.node_id,
            tx_first: b.tx_first,
            tx_last: b.tx_last,
            t_start_ms: b.t_start_ms,
            t_end_ms: b.t_end_ms,
            close_reason: b.close_reason,
            chars_ins: b.chars_ins,
            chars_del: b.chars_del,
            del_ins_ratio: b.del_ins_ratio,
            rewrite_count: b.rewrite_count,
            stall_ms: b.stall_ms,
            high_friction: b.high_friction,
            config_json: b.config_json,
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// model configs and keys (Phase 3 slice A)

/// The two slots, nothing else.
pub fn validate_config_id(s: &str) -> Res<()> {
    if ConfigId::from_sql(s).is_some() {
        Ok(())
    } else {
        Err(bad("config_id", "expected 'background' or 'agent'"))
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// the taste profile (Phase 3 slice B2). Arguments arrive as plain strings/ints (like `config_id`) and are parsed here
// so a typo is an `invalid` answer, never a silent default.

pub fn parse_trait_state(s: &str) -> Res<TraitState> {
    TraitState::from_sql(s).ok_or_else(|| bad("state", "expected 'active', 'pinned' or 'muted'"))
}

pub fn parse_doc_scope(s: &str) -> Res<DocScope> {
    DocScope::from_sql(s).ok_or_else(|| bad("scope", "expected 'global', 'document_only' or 'excluded'"))
}

pub fn parse_rule_scope(s: &str) -> Res<TasteScope> {
    TasteScope::from_sql(s).ok_or_else(|| bad("scope", "expected 'global' or 'document'"))
}

// ---------------------------------------------------------------------------------------------------------------------
// the margin (Phase 4 slice A): proposals and threads

/// `<prefix>` + 12 lowercase base-32 characters (`a-z2-7`): the shape of the ids Rust mints (`p_`, `t_`, `m_`) and of the
/// `ai` mark value the webview writes (`p_` + the same alphabet). Request ids are minted here, never accepted from the
/// webview, but a command that *names* an existing one validates it first.
fn validate_prefixed_id(field: &'static str, prefix: &str, s: &str) -> Res<()> {
    let ok = s.len() == prefix.len() + 12
        && s.starts_with(prefix)
        && s[prefix.len()..].bytes().all(|c| matches!(c, b'a'..=b'z' | b'2'..=b'7'));
    if ok {
        Ok(())
    } else {
        Err(bad(field, format!("expected '{prefix}' followed by 12 characters of a-z and 2-7")))
    }
}

pub fn validate_proposal_id(s: &str) -> Res<()> {
    validate_prefixed_id("proposal_id", "p_", s)
}

pub fn validate_thread_id(s: &str) -> Res<()> {
    validate_prefixed_id("thread_id", "t_", s)
}

pub fn validate_msg_id(s: &str) -> Res<()> {
    validate_prefixed_id("msg_id", "m_", s)
}

/// Heads on the wire: 1..=64 lowercase 64-hex change hashes.
pub fn validate_heads(heads: &[String]) -> Res<()> {
    if heads.is_empty() || heads.len() > 64 {
        return Err(bad("base_heads", "expected between 1 and 64 heads"));
    }
    for h in heads {
        hex32("base_heads", h)?;
    }
    Ok(())
}

/// `proposal_create` (what 4B's tool call uses): a proposal the caller already has text for. No model is involved.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewProposalIn {
    pub doc_id: String,
    pub node_id: String,
    pub thread_id: Option<String>,
    pub base_heads: Vec<String>,
    pub before_text: String,
    pub proposed_text: String,
}

impl NewProposalIn {
    pub fn validate(&self) -> Res<()> {
        validate_doc_id(&self.doc_id)?;
        validate_node_id(&self.node_id)?;
        if let Some(t) = &self.thread_id {
            validate_thread_id(t)?;
        }
        validate_heads(&self.base_heads)
    }
}

/// `proposal_request`: ask the Main Writing Agent about a paragraph. `thread_id` absent = a new thread is opened
/// whose first message is `instruction` (the margin comment that got an answer).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalRequestIn {
    pub doc_id: String,
    pub node_id: String,
    pub thread_id: Option<String>,
    pub instruction: String,
    pub base_heads: Vec<String>,
    pub before_text: String,
    pub context: Option<String>,
}

impl ProposalRequestIn {
    pub fn validate(&self) -> Res<()> {
        validate_doc_id(&self.doc_id)?;
        validate_node_id(&self.node_id)?;
        if let Some(t) = &self.thread_id {
            validate_thread_id(t)?;
        }
        validate_heads(&self.base_heads)
    }
}

/// One paragraph as the webview reads it now. Rust cannot parse the Automerge document (D1 in `docs/DECISIONS.md`), so
/// this is the only way the margin agent learns what the document says.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentParagraphIn {
    pub node_id: String,
    pub text: String,
    /// `human` | `accepted_ai` | `mixed`: the attribution marker the prompt carries.
    pub origin: String,
}

/// `agent_pass` / `agent_whole_work`: the document as it is *now* and the heads it was read at (which a card's staleness
/// is later measured against). `replaying` = the editor is showing history: the agent produces nothing.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSnapshotIn {
    pub doc_id: String,
    pub paragraphs: Vec<AgentParagraphIn>,
    pub base_heads: Vec<String>,
    pub replaying: bool,
}

/// A document the agent will read: bounded, so a request cannot make the runner build a prompt from a megabyte of IPC.
pub const MAX_AGENT_PARAGRAPHS: usize = 5_000;
pub const MAX_AGENT_TOTAL_CHARS: usize = 2_000_000;

impl AgentSnapshotIn {
    /// Everything that can be refused is refused here, **before** a model call is paid for: a card built on malformed heads
    /// would only fail at the store, after the tokens were spent.
    pub fn validate(&self) -> Res<()> {
        validate_doc_id(&self.doc_id)?;
        validate_heads(&self.base_heads)?;
        if self.paragraphs.len() > MAX_AGENT_PARAGRAPHS {
            return Err(bad("paragraphs", format!("at most {MAX_AGENT_PARAGRAPHS} paragraphs")));
        }
        let mut total = 0usize;
        let mut seen = std::collections::HashSet::new();
        for p in &self.paragraphs {
            validate_node_id(&p.node_id)?;
            if !seen.insert(p.node_id.as_str()) {
                return Err(bad("paragraphs", "a node appears twice"));
            }
            if !matches!(p.origin.as_str(), "human" | "accepted_ai" | "mixed") {
                return Err(bad("origin", "expected 'human', 'accepted_ai' or 'mixed'"));
            }
            total += p.text.chars().count();
        }
        if total > MAX_AGENT_TOTAL_CHARS {
            return Err(bad("paragraphs", "the document is too large to send"));
        }
        Ok(())
    }
}

/// `proposal_recompute`: a fresh proposal for the paragraph as it is now.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecomputeIn {
    pub proposal_id: String,
    pub node_id: String,
    pub base_heads: Vec<String>,
    pub before_text: String,
    pub context: Option<String>,
}

impl RecomputeIn {
    pub fn validate(&self) -> Res<()> {
        validate_proposal_id(&self.proposal_id)?;
        validate_node_id(&self.node_id)?;
        validate_heads(&self.base_heads)
    }
}

/// `proposal_resolve`: Accept / Modify / Dismiss. For Accept and Modify the webview has ALREADY applied the change
/// (inside one Automerge change callback) and persisted it; this names it, and attests the paragraph it read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveProposalIn {
    pub proposal_id: String,
    /// `accepted` | `modified` | `dismissed`.
    pub resolution: String,
    pub final_text: Option<String>,
    /// 64 lowercase hex: the human's change that carries the text. Absent for a dismissal.
    pub change_hash: Option<String>,
    pub observed_node_text: Option<String>,
}

pub struct ValidResolve {
    pub proposal_id: String,
    pub resolution: crate::core::proposals::Resolution,
    pub final_text: Option<String>,
    pub change_hash: Option<[u8; 32]>,
    pub observed_node_text: Option<String>,
}

impl ResolveProposalIn {
    pub fn validate(self) -> Res<ValidResolve> {
        validate_proposal_id(&self.proposal_id)?;
        let resolution = crate::core::proposals::Resolution::from_sql(&self.resolution)
            .ok_or_else(|| bad("resolution", "expected 'accepted', 'modified' or 'dismissed'"))?;
        let change_hash = self.change_hash.as_deref().map(|h| hex32("change_hash", h)).transpose()?;
        Ok(ValidResolve {
            proposal_id: self.proposal_id,
            resolution,
            final_text: self.final_text,
            change_hash,
            observed_node_text: self.observed_node_text,
        })
    }
}

pub fn validate_row_id(field: &'static str, id: i64) -> Res<()> {
    if id >= 1 {
        Ok(())
    } else {
        Err(bad(field, "expected a positive integer"))
    }
}

/// `taste_reset(scope, doc_id?)`: `global` takes no document (so a stray id cannot make a global reset look scoped), and
/// `document` requires a valid one.
pub fn parse_reset_target(scope: &str, doc_id: Option<&str>) -> Res<ResetTarget> {
    match (scope, doc_id) {
        ("global", None) => Ok(ResetTarget::Global),
        ("global", Some(_)) => Err(bad("doc_id", "a global reset takes no doc_id")),
        ("document", Some(d)) => {
            validate_doc_id(d)?;
            Ok(ResetTarget::Document(d.to_owned()))
        }
        ("document", None) => Err(bad("doc_id", "a document reset needs a doc_id")),
        _ => Err(bad("scope", "expected 'global' or 'document'")),
    }
}

/// `model_set_config`'s argument: snake_case like the row, strict. No key field, ever.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfigIn {
    pub config_id: String,
    pub kind: String,
    pub base_url: Option<String>,
    pub model_id: String,
    pub enabled: bool,
    pub updated_ms: i64,
}

impl ModelConfigIn {
    /// Validate and normalise into what the store keeps. A blank `base_url` means "the provider default"
    /// (stored as NULL); `model_id` is trimmed; everything else is `ModelConfig::validate`.
    pub fn into_record(self) -> Res<ModelConfigRecord> {
        let config_id = ConfigId::from_sql(&self.config_id).ok_or_else(|| bad("config_id", "expected 'background' or 'agent'"))?;
        let kind = ProviderKind::from_sql(&self.kind)
            .ok_or_else(|| bad("kind", format!("{:?} is not one of ollama, openai-compatible, anthropic, gemini", self.kind)))?;
        if self.updated_ms < 0 {
            return Err(bad("updated_ms", "must be >= 0"));
        }
        // Stored in the normalised form the builder joins against (trimmed, no trailing slash); blank = default.
        let base_url = match self.base_url {
            Some(b) if b.trim().is_empty() => None,
            Some(b) => Some(validate_base_url(&b).map_err(|e| bad("base_url", e.to_string()))?),
            None => None,
        };
        let config = ModelConfig { config_id, kind, base_url, model_id: self.model_id.trim().to_string(), enabled: self.enabled };
        config.validate().map_err(|e| bad("config", e.to_string()))?;
        Ok(ModelConfigRecord { config, updated_ms: self.updated_ms })
    }
}

/// What `model_configs` returns: the row plus `keyPresent`, which is ASKED OF THE KEYCHAIN at call time and never
/// stored. No field can hold a key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelConfigDto {
    pub config_id: String,
    pub kind: String,
    pub base_url: Option<String>,
    pub model_id: String,
    pub enabled: bool,
    pub updated_ms: i64,
    pub key_present: bool,
}

impl From<(ModelConfigRecord, bool)> for ModelConfigDto {
    fn from((rec, key_present): (ModelConfigRecord, bool)) -> Self {
        ModelConfigDto {
            config_id: rec.config.config_id.as_str().to_string(),
            kind: rec.config.kind.as_str().to_string(),
            base_url: rec.config.base_url,
            model_id: rec.config.model_id,
            enabled: rec.config.enabled,
            updated_ms: rec.updated_ms,
            key_present,
        }
    }
}

/// `model_set_key`'s argument. `Debug` prints the key as `<redacted>` and `Drop` wipes it.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelKeyIn {
    pub config_id: String,
    pub key: String,
}

impl std::fmt::Debug for ModelKeyIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelKeyIn").field("config_id", &self.config_id).field("key", &"<redacted>").finish()
    }
}

impl Drop for ModelKeyIn {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

/// `model_key_status`'s answer. A bool, and there is deliberately no other field it could carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeyStatusOut {
    pub present: bool,
}

/// `model_test_connection`'s answer: whether a round trip to the configured endpoint succeeded, the provider's
/// or transport's (redacted) words when it did not, and at most a short preview of the reply when it did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestConnectionOut {
    pub ok: bool,
    pub message: String,
    pub reply_preview: Option<String>,
}

// ---------------------------------------------------------------------------------------------------------------------
// responses

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AckOut {
    pub commit_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityOut {
    pub human_pubkey: String,
    pub agent_pubkey: String,
    /// The document to open at launch: the most recently created one, or a fresh id that is not stored until its
    /// first change is appended.
    pub default_doc_id: String,
}

/// What the webview sees when a command fails. `code` is the only thing the UI branches on.
///
/// | code | StorageState | meaning |
/// |---|---|---|
/// | `undecryptable` | `undecryptable` | the key does not open the database (or the keychain item is gone) |
/// | `quarantined` | `quarantined` | the store could not be opened safely; nothing will be written |
/// | `write_failed` | `quarantined` | a write rolled back; later writes must not skip it |
/// | `invalid` | `quarantined` | the webview sent something the contract rejects (a bug, not a user error) |
/// | `model` | *(unchanged)* | a Settings/model-access failure (keychain write, transport, provider answer). Not a storage state: the badge never moves. The message never carries a key |
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiError {
    pub code: &'static str,
    pub message: String,
}

impl ApiError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        ApiError { code, message: message.into() }
    }

    /// A model-access failure: Settings shows the message; the storage badge is not involved.
    pub fn from_model(e: &ModelError) -> Self {
        ApiError::new("model", e.to_string())
    }

    pub fn from_model_key(e: &ModelKeyError) -> Self {
        ApiError::new("model", e.to_string())
    }

    /// A failure while OPENING the vault: anything but a wrong/missing key means the file is not safe to write to.
    pub fn from_open(e: &StoreError) -> Self {
        match e {
            StoreError::BadKey => ApiError::new("undecryptable", e.to_string()),
            _ => ApiError::new("quarantined", e.to_string()),
        }
    }

    pub fn from_vault_open(e: &VaultError) -> Self {
        match e {
            VaultError::Store(s) => Self::from_open(s),
            VaultError::Identity(
                IdentityError::KekMissing(_) | IdentityError::KekMalformed | IdentityError::Seal(_),
            ) => ApiError::new("undecryptable", e.to_string()),
            VaultError::Identity(_) => ApiError::new("quarantined", e.to_string()),
        }
    }

    /// A failure on a write that was accepted at the boundary.
    pub fn from_write(e: &StoreError) -> Self {
        match e {
            StoreError::BadKey => ApiError::new("undecryptable", e.to_string()),
            // The profile's own refusal is a bad request, not a failing disk: it must not read as lost writes.
            StoreError::Taste(_) => ApiError::new("invalid", e.to_string()),
            // A refused margin request (stale, already resolved, not human-authored) is an answer, not a failing disk:
            // the card says why. It has its own code so it can never move the storage badge.
            StoreError::Proposal(_) => ApiError::new("refused", e.to_string()),
            _ => ApiError::new("write_failed", e.to_string()),
        }
    }
}

impl From<WireError> for ApiError {
    fn from(e: WireError) -> Self {
        ApiError::new("invalid", e.to_string())
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// the load_doc frame
//
//   u8  version = 1
//   u8  has_snapshot (0|1)
//   [has_snapshot] u32le len, len bytes
//   u32le n
//   n x ( u32le len, len bytes )          -- changes, in ingest order
//
// Length-prefixed because the answer is several byte strings and a JSON number array per change is exactly what the
// raw-IPC design exists to avoid.

pub const FRAME_VERSION: u8 = 1;

pub fn encode_doc_frame(snapshot: Option<&[u8]>, changes: &[Vec<u8>]) -> Vec<u8> {
    let size = 2 + snapshot.map_or(0, |s| 4 + s.len()) + 4 + changes.iter().map(|c| 4 + c.len()).sum::<usize>();
    let mut out = Vec::with_capacity(size);
    out.push(FRAME_VERSION);
    match snapshot {
        Some(s) => {
            out.push(1);
            out.extend_from_slice(&(s.len() as u32).to_le_bytes());
            out.extend_from_slice(s);
        }
        None => out.push(0),
    }
    out.extend_from_slice(&(changes.len() as u32).to_le_bytes());
    for c in changes {
        out.extend_from_slice(&(c.len() as u32).to_le_bytes());
        out.extend_from_slice(c);
    }
    out
}
