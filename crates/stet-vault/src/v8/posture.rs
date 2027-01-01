//! Per-model `ai_posture` empirical profiling and Active Mode behavioral policy tuning.
//!
//! Bridges Stet's derived child actor provenance (`dsh:<model>`, `active:<model>`,
//! `stet-mcp:<model>`, `stet:composition:<model>`), `margin_card_proposals`, `arrows`, and
//! `dpo_pairs` so that:
//! 1. `get_cognitive_profile` reports witness-cited `ai_posture_by_model` (and optional `model`
//!    filtering) with zero `vault_only` leakage.
//! 2. `ActiveModeRunner` and `propose_margin_card` enforce per-model overrides (`max_profile`,
//!    `comment_only`, `max_open_cards`, `cooldown_ms`) plus optional empirical `auto_adapt`
//!    tightening and model-scoped `dpo_pairs` prompt conditioning.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::lineage::runner::{CARD_BUDGET, CARD_COOLDOWN_MS};
use crate::lineage::ActiveProfile;
use crate::store::StoreError;

use super::mcp_tools::readable_nodes;
use super::model::{
    Arrow, ArrowRole, ArrowStatus, ArrowType, AuthorRole, DpoPair, Node, NodeKind, Visibility,
};
use super::stances::PRED_REFINES;
use super::{now_ms, Vault, ARROW_COLUMNS};

const MAX_MODEL_ID_CHARS: usize = 128;
const MAX_CITED_IDS: usize = 16;
const MAX_DPO_HINT_CHARS: usize = 400;
const AUTO_ADAPT_MIN_SAMPLES: usize = 3;
const SKEPTICAL_THRESHOLD: f64 = 0.25;
const DELEGATOR_THRESHOLD: f64 = -0.25;
const SKEPTICAL_COOLDOWN_MS: i64 = 180_000;
/// Minimum LLM classifier confidence required for a bot-`proposed` conversational stance arrow
/// (`prefers`, `rejects`, `stet:refines`) to participate in posture, friction, tentative brief
/// decisions, or chat-derived negative-space `dpo_pairs` without mutating arrow status to `canon`.
pub(crate) const HIGH_CONF_STANCE_THRESHOLD: f64 = 0.80;

const MODEL_POSTURE_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS model_posture_policies (
  model          TEXT PRIMARY KEY CHECK (length(trim(model)) BETWEEN 1 AND 128),
  max_profile    TEXT CHECK (max_profile IS NULL OR max_profile IN ('summoned','drafting','revising')),
  comment_only   INTEGER NOT NULL DEFAULT 0 CHECK (comment_only IN (0,1)),
  max_open_cards INTEGER CHECK (max_open_cards IS NULL OR (max_open_cards BETWEEN 1 AND 3)),
  cooldown_ms    INTEGER CHECK (cooldown_ms IS NULL OR (cooldown_ms BETWEEN 0 AND 86400000)),
  auto_adapt     INTEGER NOT NULL DEFAULT 1 CHECK (auto_adapt IN (0,1)),
  updated_at     INTEGER NOT NULL CHECK (updated_at >= 0)
) STRICT;
"#;

/// Witness-cited empirical AI posture metrics for a single LLM model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelAiPosture {
    pub model: String,
    pub actor_pubkeys: Vec<String>,
    pub score: f64,
    pub posture: String,
    pub summary: String,
    pub sample_size: usize,
    pub cards_accepted: usize,
    pub cards_modified: usize,
    pub cards_dismissed: usize,
    pub cards_open: usize,
    pub arrows_canon: usize,
    pub arrows_proposed: usize,
    pub arrows_pruned: usize,
    pub dpo_rejections: usize,
    pub dpo_human_edits: usize,
    pub turns_or_blocks: usize,
    #[serde(default)]
    pub stance_endorsed: usize,
    #[serde(default)]
    pub stance_rejected: usize,
    #[serde(default)]
    pub stance_refined: usize,
    #[serde(default)]
    pub proposed_stance_endorsed: usize,
    #[serde(default)]
    pub proposed_stance_rejected: usize,
    #[serde(default)]
    pub proposed_stance_refined: usize,
    pub cited_nodes: Vec<String>,
    pub cited_arrows: Vec<String>,
}

/// Stored per-model behavioral policy override row (`model_posture_policies`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelPosturePolicy {
    pub model: String,
    pub max_profile: Option<String>,
    pub comment_only: bool,
    pub max_open_cards: Option<usize>,
    pub cooldown_ms: Option<i64>,
    pub auto_adapt: bool,
    pub updated_at: i64,
}

/// Request to create or update a per-model Active Mode & margin-proposal policy.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetModelPosturePolicyRequest {
    pub model: String,
    /// Optional Active Mode profile ceiling (`"summoned"`, `"drafting"`, `"revising"`, or `""`/`null` to clear).
    #[serde(default)]
    pub max_profile: Option<String>,
    #[serde(default)]
    pub comment_only: Option<bool>,
    #[serde(default)]
    pub max_open_cards: Option<usize>,
    #[serde(default)]
    pub cooldown_ms: Option<i64>,
    #[serde(default)]
    pub auto_adapt: Option<bool>,
}

/// Resolved effective Active Mode & proposal policy for a model given current session state and
/// empirical `ModelAiPosture`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectiveModelPolicy {
    pub model: String,
    pub session_profile: String,
    pub effective_profile: String,
    pub comment_only: bool,
    pub allowed_card_kinds: Vec<String>,
    pub max_open_cards: usize,
    pub cooldown_ms: i64,
    pub auto_adapt: bool,
    pub auto_adapted: bool,
    pub explicit_policy: Option<ModelPosturePolicy>,
    pub empirical_posture: Option<ModelAiPosture>,
}

/// Bounded model-scoped negative-space contrast pair injected into Active Mode prompts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelDpoHint {
    pub signal_source: String,
    pub prompt_context: String,
    pub rejected_text: String,
    pub preferred_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
}

/// Overview of all configured and empirically observed models (`get_model_posture_policies`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelPostureOverview {
    pub session_profile: String,
    pub policies: Vec<ModelPosturePolicy>,
    pub models: Vec<EffectiveModelPolicy>,
}

use super::util::{round4, table_exists};

fn cite(ids: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for id in ids {
        if seen.insert(id.clone()) {
            out.push(id);
            if out.len() >= MAX_CITED_IDS {
                break;
            }
        }
    }
    out
}

fn bound_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        text.chars().take(max_chars).collect()
    }
}

fn table_columns(conn: &Connection, table: &str) -> Result<BTreeSet<String>, StoreError> {
    let mut stmt = conn.prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<BTreeSet<_>>>()?)
}

/// Normalize a model identifier (`"Anthropic/Claude-Sonnet-5-5"` -> `"anthropic/claude-sonnet-5-5"`).
/// Strips leading/trailing `/` and empty slash segments so `"claude-sonnet-5-5/"` and
/// `"/openrouter//anthropic/claude-sonnet-5-5/"` cannot spoof distinct model identities.
pub fn normalize_model_id(raw: &str) -> Result<String, StoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StoreError::InvalidInput(
            "model must be a non-empty string".into(),
        ));
    }
    if trimmed.chars().count() > MAX_MODEL_ID_CHARS {
        return Err(StoreError::InvalidInput(format!(
            "model must be at most {MAX_MODEL_ID_CHARS} characters"
        )));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(StoreError::InvalidInput(
            "model must not contain whitespace or control characters".into(),
        ));
    }
    let cleaned: Vec<&str> = trimmed.split('/').filter(|seg| !seg.is_empty()).collect();
    if cleaned.is_empty() {
        return Err(StoreError::InvalidInput(
            "model must be a non-empty string".into(),
        ));
    }
    Ok(cleaned.join("/").to_ascii_lowercase())
}

/// Normalize an optional model identifier (`None` stays `None`; `Some` is validated).
pub fn normalize_optional_model_id(raw: Option<&str>) -> Result<Option<String>, StoreError> {
    match raw {
        None => Ok(None),
        Some(value) => normalize_model_id(value).map(Some),
    }
}

/// Build the deterministic derived-actor label for a proposal surface (`"stet-mcp"` or `"stet-mcp:<model>"`).
pub fn derived_bot_label(prefix: &str, model: Option<&str>) -> Result<String, StoreError> {
    match normalize_optional_model_id(model)? {
        Some(norm) => Ok(format!("{prefix}:{norm}")),
        None => Ok(prefix.to_owned()),
    }
}

/// Extract a canonical model ID from a derived child actor label (`dsh:<model>`, `active:<model>`,
/// `stet-mcp:<model>`, `stet-ingest:<model>`, `ingest:<model>`, `mcp:<model>`,
/// `stet:composition:<model>`, `model:<model>`).
///
/// Internal non-model actor labels (`stet-mcp`, `stet:ontology`, `stet-ingest`, `stet:composition`,
/// `dsh:default`) return `None`.
pub fn extract_model_from_actor_label(display_name: &str) -> Option<String> {
    let trimmed = display_name.trim();
    let raw_model = trimmed
        .strip_prefix("stet:composition:")
        .or_else(|| trimmed.strip_prefix("stet-ingest:"))
        .or_else(|| trimmed.strip_prefix("ingest:"))
        .or_else(|| trimmed.strip_prefix("stet-mcp:"))
        .or_else(|| trimmed.strip_prefix("active:"))
        .or_else(|| trimmed.strip_prefix("dsh:"))
        .or_else(|| trimmed.strip_prefix("mcp:"))
        .or_else(|| trimmed.strip_prefix("model:"))?;
    let norm = normalize_model_id(raw_model).ok()?;
    if norm == "default" {
        return None;
    }
    Some(norm)
}

fn bare_model_suffix(model: &str) -> &str {
    let trimmed = model.trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some((_, suffix)) if !suffix.is_empty() => suffix,
        _ => trimmed,
    }
}

/// True when two normalized model IDs match directly or by unambiguous bare `<model>` suffix
/// (e.g. `"anthropic/claude-sonnet-5-5"` matches `"claude-sonnet-5-5"`).
pub fn model_matches(candidate: &str, target: &str) -> bool {
    if candidate == target {
        return true;
    }
    bare_model_suffix(candidate) == bare_model_suffix(target)
}

/// Ensure the lazy `model_posture_policies` table exists.
pub fn ensure_model_posture_tables(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(MODEL_POSTURE_DDL)?;
    Ok(())
}

/// Idempotently upgrade `dpo_pairs` to accept chat-derived signal sources (`chat_rejection`,
/// `chat_refinement`) and carry `card_id`, `proposer_pubkey`, `model_id`, and `stance_arrow_id`
/// columns before recording model- or stance-attributed DPO pairs.
pub fn ensure_dpo_model_columns(conn: &Connection) -> Result<(), StoreError> {
    if !table_exists(conn, "dpo_pairs")? {
        return Ok(());
    }
    let table_sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'dpo_pairs'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let cols = table_columns(conn, "dpo_pairs")?;
    if !table_sql
        .as_deref()
        .is_some_and(|s| s.contains("'chat_rejection'") && s.contains("'chat_refinement'"))
    {
        let card_expr = if cols.contains("card_id") {
            "card_id"
        } else {
            "NULL"
        };
        let prop_expr = if cols.contains("proposer_pubkey") {
            "proposer_pubkey"
        } else {
            "NULL"
        };
        let model_expr = if cols.contains("model_id") {
            "model_id"
        } else {
            "NULL"
        };
        let stance_expr = if cols.contains("stance_arrow_id") {
            "stance_arrow_id"
        } else {
            "NULL"
        };
        conn.execute_batch(&format!(
            "CREATE TABLE _v8_dpo_pairs (
               id              TEXT PRIMARY KEY CHECK (length(id) > 0),
               meme_or_node_id TEXT NOT NULL CHECK (length(meme_or_node_id) > 0),
               prompt_context  TEXT NOT NULL,
               preferred_text  TEXT NOT NULL,
               rejected_text   TEXT NOT NULL,
               signal_source   TEXT NOT NULL CHECK (signal_source IN
                                 ('burst_rewrite','ai_rejection','human_edit_of_ai','branch_prune','chat_rejection','chat_refinement')),
               weight          REAL NOT NULL DEFAULT 1.0,
               created_at      INTEGER NOT NULL CHECK (created_at >= 0),
               card_id         TEXT,
               proposer_pubkey TEXT,
               model_id        TEXT,
               stance_arrow_id TEXT,
               CHECK (preferred_text <> rejected_text)
             ) STRICT;
             INSERT INTO _v8_dpo_pairs(
               id, meme_or_node_id, prompt_context, preferred_text, rejected_text,
               signal_source, weight, created_at, card_id, proposer_pubkey, model_id, stance_arrow_id
             )
             SELECT id, meme_or_node_id, prompt_context, preferred_text, rejected_text,
                    signal_source, weight, created_at, {card_expr}, {prop_expr}, {model_expr}, {stance_expr}
             FROM dpo_pairs;
             DROP TABLE dpo_pairs;
             ALTER TABLE _v8_dpo_pairs RENAME TO dpo_pairs;
             CREATE INDEX IF NOT EXISTS idx_dpo_subject ON dpo_pairs(meme_or_node_id, created_at);"
        ))?;
        return Ok(());
    }
    if !cols.contains("card_id") {
        conn.execute_batch("ALTER TABLE dpo_pairs ADD COLUMN card_id TEXT;")?;
    }
    if !cols.contains("proposer_pubkey") {
        conn.execute_batch("ALTER TABLE dpo_pairs ADD COLUMN proposer_pubkey TEXT;")?;
    }
    if !cols.contains("model_id") {
        conn.execute_batch("ALTER TABLE dpo_pairs ADD COLUMN model_id TEXT;")?;
    }
    if !cols.contains("stance_arrow_id") {
        conn.execute_batch("ALTER TABLE dpo_pairs ADD COLUMN stance_arrow_id TEXT;")?;
    }
    Ok(())
}

/// Read all `dpo_pairs` rows in creation order, transparently handling vaults with or without the
/// lazy model-attribution columns.
pub(crate) fn load_dpo_pairs_in(conn: &Connection) -> Result<Vec<DpoPair>, StoreError> {
    if !table_exists(conn, "dpo_pairs")? {
        return Ok(Vec::new());
    }
    let cols = table_columns(conn, "dpo_pairs")?;
    let has_proposer = cols.contains("proposer_pubkey");
    let has_model = cols.contains("model_id");
    let proposer_expr = if has_proposer {
        "proposer_pubkey"
    } else {
        "NULL"
    };
    let model_expr = if has_model { "model_id" } else { "NULL" };
    let sql = format!(
        "SELECT id, meme_or_node_id, prompt_context, preferred_text, rejected_text, \
                signal_source, weight, created_at, {proposer_expr}, {model_expr} \
         FROM dpo_pairs ORDER BY created_at, id"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |row| {
        Ok(DpoPair {
            id: row.get(0)?,
            meme_or_node_id: row.get(1)?,
            prompt_context: row.get(2)?,
            preferred_text: row.get(3)?,
            rejected_text: row.get(4)?,
            signal_source: row.get(5)?,
            weight: row.get(6)?,
            created_at: row.get(7)?,
            proposer_pubkey: row.get(8)?,
            model_id: row.get(9)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Look up the model ID associated with an actor `pubkey`, if its `display_name` (or `delegations`
/// label) carries a model tag.
pub(crate) fn model_for_actor_in(
    conn: &Connection,
    author_pubkey: &str,
) -> Result<Option<String>, StoreError> {
    let display_name: Option<String> = conn
        .query_row(
            "SELECT display_name FROM actors WHERE pubkey = ?1",
            params![author_pubkey],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(ref name) = display_name {
        if let Some(model) = extract_model_from_actor_label(name) {
            return Ok(Some(model));
        }
    }
    if table_exists(conn, "delegations")? {
        let label: Option<String> = conn
            .query_row(
                "SELECT label FROM delegations WHERE child_pubkey = ?1 ORDER BY created_at DESC LIMIT 1",
                params![author_pubkey],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(ref name) = label {
            if let Some(model) = extract_model_from_actor_label(name) {
                return Ok(Some(model));
            }
        }
    }
    Ok(None)
}

/// Return all derived `stet-mcp*` bot actor pubkeys that count toward `target_model`'s budget,
/// always including `primary_pubkey`:
/// - When `target_model` is `None`: returns ALL `stet-mcp` / `stet-mcp:*` bot actor pubkeys
///   (fail-closed so `Some(model) -> None` cannot bypass a throttled model's cap).
/// - When `target_model` is `Some(target)`: returns ALL `stet-mcp:*` pubkeys matching
///   [`model_matches`] **plus** the unlabelled `stet-mcp` actor pubkey (so `None -> Some(model)`
///   cannot double-spend a throttled model's cap).
pub(crate) fn matching_bot_actor_pubkeys_in(
    conn: &Connection,
    primary_pubkey: &str,
    target_model: Option<&str>,
) -> Result<Vec<String>, StoreError> {
    let mut pubkeys = BTreeSet::new();
    pubkeys.insert(primary_pubkey.to_owned());
    let mut stmt = conn.prepare(
        "SELECT pubkey, display_name FROM actors \
         WHERE author_role = 'bot' \
           AND (display_name = 'stet-mcp' OR display_name LIKE 'stet-mcp:%')",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (pk, display_name) = row?;
        match target_model {
            None => {
                pubkeys.insert(pk);
            }
            Some(target) => {
                if display_name.trim() == "stet-mcp"
                    || model_for_actor_in(conn, &pk)?
                        .as_deref()
                        .is_some_and(|m| model_matches(m, target))
                {
                    pubkeys.insert(pk);
                }
            }
        }
    }
    Ok(pubkeys.into_iter().collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConversationalStanceKind {
    Endorsed,
    Rejected,
    Refined,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedConversationalStance {
    pub arrow_id: String,
    pub assistant_node_id: String,
    pub assistant_author_pubkey: String,
    pub kind: ConversationalStanceKind,
    pub is_proposed: bool,
}

/// True when `arrow` is a conversational stance (`prefers`, `rejects`, or `stet:refines`)
/// connecting a visible human `TurnUser` to a visible `TurnAssistant`.
pub(crate) fn is_conversational_stance_arrow(
    arrow: &Arrow,
    visible: &BTreeMap<String, Node>,
) -> bool {
    let stance_type = matches!(
        (arrow.role, &arrow.arrow_type),
        (
            ArrowRole::Preference,
            ArrowType::Prefers | ArrowType::Rejects
        )
    ) || (arrow.role == ArrowRole::Associative
        && arrow.arrow_type.as_str() == PRED_REFINES);
    if !stance_type {
        return false;
    }
    let Some(src) = visible.get(&arrow.source_id) else {
        return false;
    };
    let Some(dst) = visible.get(&arrow.target_id) else {
        return false;
    };
    src.kind == NodeKind::TurnUser
        && src.author_role == AuthorRole::Human
        && dst.kind == NodeKind::TurnAssistant
}

/// Extract the validated LLM stance classifier confidence from `arrow.meta_json` ONLY when
/// `meta.stance_classifier == "llm"`. Untrusted MCP `propose_arrow` calls do not carry this tag
/// and therefore cannot self-dilute empirical posture.
pub(crate) fn extract_llm_stance_confidence(meta_json: &str) -> Option<f64> {
    let parsed: Value = serde_json::from_str(meta_json).ok()?;
    if parsed.get("stance_classifier").and_then(Value::as_str) != Some("llm") {
        return None;
    }
    let conf = parsed.get("confidence").and_then(Value::as_f64)?;
    if !conf.is_finite() {
        return None;
    }
    Some(conf.clamp(0.0, 1.0))
}

fn conversational_stance_kind_for(arrow: &Arrow) -> Option<ConversationalStanceKind> {
    match (arrow.role, &arrow.arrow_type) {
        (ArrowRole::Preference, ArrowType::Prefers) => Some(ConversationalStanceKind::Endorsed),
        (ArrowRole::Preference, ArrowType::Rejects) => Some(ConversationalStanceKind::Rejected),
        (ArrowRole::Associative, ArrowType::Namespaced(name)) if name == PRED_REFINES => {
            Some(ConversationalStanceKind::Refined)
        }
        _ => None,
    }
}

/// Collect active visible conversational stance arrows (`TurnUser -> TurnAssistant`) deduplicated
/// to at most ONE decision per `(user_node_id, assistant_node_id)` pair:
/// - Human-authored or human-attested `canon` stances always take strict precedence.
/// - Otherwise, LLM-classified `proposed` stances with `confidence >= 0.80` are surfaced
///   transparently (`is_proposed = true`) without ever mutating arrow status to `canon`.
pub(crate) fn collect_conversational_stances_in(
    conn: &Connection,
    all_arrows: &[Arrow],
    visible: &BTreeMap<String, Node>,
    all_node_ids: &BTreeSet<String>,
    arrow_endpoints: &BTreeMap<String, (String, String)>,
    required_user_author: Option<&str>,
    allowed_assistant_authors: Option<&BTreeSet<String>>,
) -> Result<Vec<ResolvedConversationalStance>, StoreError> {
    let human_actors: BTreeSet<String> = {
        let mut stmt = conn.prepare("SELECT pubkey FROM actors WHERE author_role = 'human'")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let human_canon_attested: BTreeSet<String> = if table_exists(conn, "attestations")? {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT att.target_id \
             FROM attestations att \
             JOIN actors act ON act.pubkey = att.author_pubkey \
             WHERE att.standing = 'canon' \
               AND att.valid_until IS NULL \
               AND act.author_role = 'human'",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    } else {
        BTreeSet::new()
    };

    type BestStanceEntry = (bool, i64, i64, String, ResolvedConversationalStance);
    let mut arrow_vis_memo: BTreeMap<&str, bool> = BTreeMap::new();
    // Map `(user_id, asst_id)` -> `(is_canon, conf_bps, created_at, arrow_id, ResolvedConversationalStance)`
    let mut best_by_pair: BTreeMap<(String, String), BestStanceEntry> = BTreeMap::new();

    for arrow in all_arrows {
        if arrow.status == ArrowStatus::Pruned || arrow.valid_until.is_some() {
            continue;
        }
        let Some(kind) = conversational_stance_kind_for(arrow) else {
            continue;
        };
        let Some(src) = visible.get(&arrow.source_id) else {
            continue;
        };
        let Some(dst) = visible.get(&arrow.target_id) else {
            continue;
        };
        if src.kind != NodeKind::TurnUser
            || src.author_role != AuthorRole::Human
            || dst.kind != NodeKind::TurnAssistant
        {
            continue;
        }
        if let Some(req_user) = required_user_author {
            if src.author_pubkey != req_user {
                continue;
            }
        }
        if let Some(allowed_asst) = allowed_assistant_authors {
            if !allowed_asst.contains(&dst.author_pubkey) {
                continue;
            }
        }
        if !super::mcp_tools::arrow_endpoints_visible(
            &arrow.id,
            &arrow.source_id,
            &arrow.target_id,
            visible,
            all_node_ids,
            arrow_endpoints,
            &mut arrow_vis_memo,
        ) {
            continue;
        }

        let is_human_canon = arrow.status == ArrowStatus::Canon
            && (human_actors.contains(&arrow.author_pubkey)
                || human_canon_attested.contains(&arrow.id));
        let (is_proposed, conf_bps) = if is_human_canon {
            (false, 10_000i64)
        } else if arrow.status == ArrowStatus::Proposed {
            let Some(conf) = extract_llm_stance_confidence(&arrow.meta_json) else {
                continue;
            };
            if conf < HIGH_CONF_STANCE_THRESHOLD {
                continue;
            }
            (true, (conf * 10_000.0).round() as i64)
        } else {
            continue;
        };

        let key = (arrow.source_id.clone(), arrow.target_id.clone());
        let cand_rank = (!is_proposed, conf_bps, arrow.created_at);
        let replace = match best_by_pair.get(&key) {
            None => true,
            Some((prev_canon, prev_conf, prev_ts, prev_id, _)) => {
                cand_rank > (*prev_canon, *prev_conf, *prev_ts)
                    || (cand_rank == (*prev_canon, *prev_conf, *prev_ts)
                        && arrow.id.as_str() < prev_id.as_str())
            }
        };
        if replace {
            best_by_pair.insert(
                key,
                (
                    !is_proposed,
                    conf_bps,
                    arrow.created_at,
                    arrow.id.clone(),
                    ResolvedConversationalStance {
                        arrow_id: arrow.id.clone(),
                        assistant_node_id: arrow.target_id.clone(),
                        assistant_author_pubkey: dst.author_pubkey.clone(),
                        kind,
                        is_proposed,
                    },
                ),
            );
        }
    }

    Ok(best_by_pair
        .into_values()
        .map(|(_, _, _, _, st)| st)
        .collect())
}

#[derive(Default)]
struct ModelBucket {
    actor_pubkeys: BTreeSet<String>,
    cards_accepted: usize,
    cards_modified: usize,
    cards_dismissed: usize,
    cards_open: usize,
    arrows_canon: usize,
    arrows_proposed: usize,
    arrows_pruned: usize,
    dpo_rejections: usize,
    dpo_human_edits: usize,
    unlinked_dpo_overrides: usize,
    turns_or_blocks: usize,
    stance_endorsed: usize,
    stance_rejected: usize,
    stance_refined: usize,
    proposed_stance_endorsed: usize,
    proposed_stance_rejected: usize,
    proposed_stance_refined: usize,
    cited_nodes: Vec<String>,
    cited_arrows: Vec<String>,
}

pub(crate) fn extract_node_model(node: &Node) -> Option<String> {
    if let Ok(parsed) = serde_json::from_str::<Value>(&node.meta_json) {
        if let Some(m) = parsed
            .get("dsh")
            .and_then(|d| d.get("model"))
            .and_then(Value::as_str)
        {
            if let Ok(norm) = normalize_model_id(m) {
                if norm != "default" {
                    return Some(norm);
                }
            }
        }
        if let Some(m) = parsed
            .get("settled_from")
            .and_then(|sf| sf.get("model"))
            .and_then(Value::as_str)
        {
            if let Ok(norm) = normalize_model_id(m) {
                if norm != "default" {
                    return Some(norm);
                }
            }
        }
        if let Some(m) = parsed.get("model").and_then(Value::as_str) {
            if let Ok(norm) = normalize_model_id(m) {
                if norm != "default" {
                    return Some(norm);
                }
            }
        }
        if let Some(lbl) = parsed.get("provenance_label").and_then(Value::as_str) {
            if let Some(norm) = extract_model_from_actor_label(lbl) {
                return Some(norm);
            }
        }
    }
    if let Ok(local) = serde_json::from_str::<Value>(&node.local_meta_json) {
        if let Some(m) = local.get("resolved_model").and_then(Value::as_str) {
            if let Ok(norm) = normalize_model_id(m) {
                if norm != "default" {
                    return Some(norm);
                }
            }
        }
    }
    None
}

/// Return `true` when `node` represents a genuine human-adopted AI prose `Block` (such as a
/// DSH-settled `HumanAcceptedAi` composition block) rather than:
/// - unendorsed `TurnAssistant` chat turns (counted only via explicit stances / margin cards),
/// - `ProxySim` unverified bulk markdown/Twitter imports (`provenance_source = "unverified_import"`),
/// - bulk file-import paragraph splits (`provenance_source = "cli_override"`, where a single
///   imported `.md` file explodes into dozens of `Block` nodes), or
/// - unreviewed `stet-mcp` / `Visibility::Staged` bot proposals.
fn is_adopted_ai_block_for_posture(node: &Node) -> bool {
    if node.kind != NodeKind::Block {
        return false;
    }
    if node.author_role == AuthorRole::ProxySim {
        return false;
    }
    let parsed_meta = serde_json::from_str::<Value>(&node.meta_json).ok();
    if let Some(prov_src) = parsed_meta
        .as_ref()
        .and_then(|v| v.get("provenance_source").and_then(Value::as_str))
    {
        if matches!(prov_src, "unverified_import" | "cli_override") {
            return false;
        }
    }
    if node.author_role == AuthorRole::Bot {
        let is_mcp_origin = parsed_meta
            .as_ref()
            .and_then(|v| v.get("origin").and_then(Value::as_str))
            == Some("stet-mcp");
        if is_mcp_origin || node.visibility == Visibility::Staged {
            return false;
        }
    }
    true
}

/// Compute witness-cited empirical `ModelAiPosture` entries for `operator_pubkey` over strictly
/// visible rows (`node_effective_visibility <> 'vault_only'` and non-pruned).
pub(crate) fn compute_ai_posture_by_model_in(
    conn: &Connection,
    operator_pubkey: &str,
    visible: &BTreeMap<String, Node>,
    all_node_ids: &BTreeSet<String>,
    model_filter: Option<&str>,
) -> Result<BTreeMap<String, ModelAiPosture>, StoreError> {
    let normalized_filter = normalize_optional_model_id(model_filter)?;

    // 1. Map derived child actor pubkeys owned by `operator_pubkey` (or `operator_pubkey` itself
    //    if `scope = "peer"` queried a derived child pubkey directly) to their canonical model ID.
    let mut actor_to_model: BTreeMap<String, String> = BTreeMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT pubkey, author_role, display_name FROM actors \
             WHERE operator_key = ?1 OR pubkey = ?1 ORDER BY created_at, pubkey",
        )?;
        let rows = stmt.query_map(params![operator_pubkey], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (pk, role_str, display_name) = row?;
            if role_str == AuthorRole::Human.as_str() {
                continue;
            }
            if let Some(model) = extract_model_from_actor_label(&display_name) {
                actor_to_model.insert(pk, model);
            }
        }
    }
    if table_exists(conn, "delegations")? {
        let mut stmt = conn.prepare(
            "SELECT child_pubkey, label FROM delegations \
             WHERE operator_pubkey = ?1 OR child_pubkey = ?1 ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map(params![operator_pubkey], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (child_pk, label) = row?;
            if let std::collections::btree_map::Entry::Vacant(entry) =
                actor_to_model.entry(child_pk)
            {
                if let Some(model) = extract_model_from_actor_label(&label) {
                    entry.insert(model);
                }
            }
        }
    }

    let mut buckets: BTreeMap<String, ModelBucket> = BTreeMap::new();

    // 2. Visible adopted AI `Block` nodes authored by model-attributed child actors.
    //    Unendorsed `TurnAssistant` chat turns are NOT counted as passive delegation: chat turns
    //    participate only via explicit conversational stances (`prefers` / `rejects` /
    //    `stet:refines`), margin-card resolutions, or DPO contrasts.
    let owned_non_human_actors: BTreeSet<String> = {
        let mut stmt = conn.prepare(
            "SELECT pubkey FROM actors \
             WHERE (operator_key = ?1 OR pubkey = ?1) AND author_role <> 'human'",
        )?;
        let rows = stmt.query_map(params![operator_pubkey], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    for node in visible.values() {
        if !owned_non_human_actors.contains(&node.author_pubkey) {
            continue;
        }
        if !is_adopted_ai_block_for_posture(node) {
            continue;
        }
        let Some(model) = actor_to_model
            .get(&node.author_pubkey)
            .cloned()
            .or_else(|| extract_node_model(node))
        else {
            continue;
        };
        let bucket = buckets.entry(model).or_default();
        bucket.actor_pubkeys.insert(node.author_pubkey.clone());
        bucket.turns_or_blocks += 1;
        bucket.cited_nodes.push(node.id.clone());
    }

    // 3. Identify which `margin_card_proposals` were modified (`human_edit_of_ai` / `taste_evidence`
    //    `revision`) so `status = 'accepted'` splits accurately into `cards_modified` vs
    //    verbatim `cards_accepted`.
    let mut modified_card_ids: BTreeSet<String> = BTreeSet::new();
    let mut card_linked_dpo_ids: BTreeSet<String> = BTreeSet::new();
    if table_exists(conn, "taste_evidence")? {
        let mut stmt = conn.prepare(
            "SELECT json_extract(detail_json, '$.card_id') FROM taste_evidence \
             WHERE kind = 'revision' AND json_extract(detail_json, '$.card_id') IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for row in rows {
            modified_card_ids.insert(row?);
        }
    }
    if table_exists(conn, "dpo_pairs")? {
        let cols = table_columns(conn, "dpo_pairs")?;
        let has_card_id = cols.contains("card_id");
        let has_proposer = cols.contains("proposer_pubkey");
        let has_model = cols.contains("model_id");
        let has_stance_arrow = cols.contains("stance_arrow_id");
        let card_expr = if has_card_id { "card_id" } else { "NULL" };
        let prop_expr = if has_proposer {
            "proposer_pubkey"
        } else {
            "NULL"
        };
        let model_expr = if has_model { "model_id" } else { "NULL" };
        let stance_expr = if has_stance_arrow {
            "stance_arrow_id"
        } else {
            "NULL"
        };
        let sql = format!(
            "SELECT id, meme_or_node_id, signal_source, {card_expr}, {prop_expr}, {model_expr}, {stance_expr} \
             FROM dpo_pairs ORDER BY created_at, id"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
            ))
        })?;
        for row in rows {
            let (dpo_id, node_id, signal_source, card_id, proposer_pk, model_col, stance_arrow_id) =
                row?;
            if let Some(ref cid) = card_id {
                if signal_source == "human_edit_of_ai" {
                    modified_card_ids.insert(cid.clone());
                }
                card_linked_dpo_ids.insert(dpo_id.clone());
            }
            if !visible.contains_key(&node_id) {
                continue;
            }
            if !matches!(
                signal_source.as_str(),
                "ai_rejection" | "human_edit_of_ai" | "chat_rejection" | "chat_refinement"
            ) {
                continue;
            }
            let resolved_model = model_col
                .as_deref()
                .and_then(|m| normalize_model_id(m).ok())
                .or_else(|| {
                    proposer_pk
                        .as_deref()
                        .and_then(|pk| actor_to_model.get(pk).cloned())
                });
            let Some(model) = resolved_model else {
                continue;
            };
            if let Some(ref pk) = proposer_pk {
                if !owned_non_human_actors.contains(pk) {
                    continue;
                }
            }
            let bucket = buckets.entry(model).or_default();
            if let Some(pk) = proposer_pk {
                bucket.actor_pubkeys.insert(pk);
            }
            if matches!(signal_source.as_str(), "ai_rejection" | "chat_rejection") {
                bucket.dpo_rejections += 1;
            } else {
                bucket.dpo_human_edits += 1;
            }
            let stance_linked = stance_arrow_id.is_some()
                || dpo_id.starts_with("dpo_stance_")
                || matches!(signal_source.as_str(), "chat_rejection" | "chat_refinement");
            if !card_linked_dpo_ids.contains(&dpo_id) && !stance_linked {
                bucket.unlinked_dpo_overrides += 1;
            }
            bucket.cited_nodes.push(node_id);
        }
    }

    // 4. `margin_card_proposals` authored by model-attributed child actors on visible documents.
    if table_exists(conn, "margin_card_proposals")? {
        let mut stmt = conn.prepare(
            "SELECT card_id, node_id, author_pubkey, status \
             FROM margin_card_proposals ORDER BY created_at, card_id",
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
            let (card_id, node_id, author_pk, status) = row?;
            if !visible.contains_key(&node_id) {
                continue;
            }
            let Some(model) = actor_to_model.get(&author_pk).cloned() else {
                continue;
            };
            let bucket = buckets.entry(model).or_default();
            bucket.actor_pubkeys.insert(author_pk);
            match status.as_str() {
                "accepted" => {
                    if modified_card_ids.contains(&card_id) {
                        bucket.cards_modified += 1;
                    } else {
                        bucket.cards_accepted += 1;
                    }
                }
                "modified" => {
                    bucket.cards_modified += 1;
                }
                "dismissed" => {
                    bucket.cards_dismissed += 1;
                }
                _ => {
                    bucket.cards_open += 1;
                }
            }
            bucket.cited_nodes.push(node_id);
        }
    }

    // 5. Non-stance `arrows` authored by model-attributed child actors whose transitive endpoints
    //    are visible, PLUS conversational stance arrows (`prefers` / `rejects` / `stet:refines`)
    //    attributed to the target `TurnAssistant`'s model (never counting bot stance classifier
    //    arrows as `arrows_canon` delegation toward the classifier model).
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT {ARROW_COLUMNS} FROM arrows ORDER BY created_at, id"
        ))?;
        let rows = stmt.query_map([], super::row_to_arrow)?;
        let all_arrows: Vec<Arrow> = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let arrow_endpoints: BTreeMap<String, (String, String)> = all_arrows
            .iter()
            .map(|a| (a.id.clone(), (a.source_id.clone(), a.target_id.clone())))
            .collect();
        let mut arrow_vis_memo: BTreeMap<&str, bool> = BTreeMap::new();
        for arrow in &all_arrows {
            if is_conversational_stance_arrow(arrow, visible) {
                continue;
            }
            let Some(model) = actor_to_model.get(&arrow.author_pubkey).cloned() else {
                continue;
            };
            if !super::mcp_tools::arrow_endpoints_visible(
                &arrow.id,
                &arrow.source_id,
                &arrow.target_id,
                visible,
                all_node_ids,
                &arrow_endpoints,
                &mut arrow_vis_memo,
            ) {
                continue;
            }
            let bucket = buckets.entry(model).or_default();
            bucket.actor_pubkeys.insert(arrow.author_pubkey.clone());
            match arrow.status {
                ArrowStatus::Canon => bucket.arrows_canon += 1,
                ArrowStatus::Proposed => bucket.arrows_proposed += 1,
                ArrowStatus::Pruned => bucket.arrows_pruned += 1,
            }
            bucket.cited_arrows.push(arrow.id.clone());
        }

        let conv_stances = collect_conversational_stances_in(
            conn,
            &all_arrows,
            visible,
            all_node_ids,
            &arrow_endpoints,
            None,
            Some(&owned_non_human_actors),
        )?;
        for st in conv_stances {
            let Some(asst_node) = visible.get(&st.assistant_node_id) else {
                continue;
            };
            let Some(model) = actor_to_model
                .get(&st.assistant_author_pubkey)
                .cloned()
                .or_else(|| extract_node_model(asst_node))
            else {
                continue;
            };
            let bucket = buckets.entry(model).or_default();
            bucket
                .actor_pubkeys
                .insert(st.assistant_author_pubkey.clone());
            match st.kind {
                ConversationalStanceKind::Endorsed => {
                    bucket.stance_endorsed += 1;
                    if st.is_proposed {
                        bucket.proposed_stance_endorsed += 1;
                    }
                }
                ConversationalStanceKind::Rejected => {
                    bucket.stance_rejected += 1;
                    if st.is_proposed {
                        bucket.proposed_stance_rejected += 1;
                    }
                }
                ConversationalStanceKind::Refined => {
                    bucket.stance_refined += 1;
                    if st.is_proposed {
                        bucket.proposed_stance_refined += 1;
                    }
                }
            }
            bucket.cited_nodes.push(st.assistant_node_id);
            bucket.cited_arrows.push(st.arrow_id);
        }
    }

    // 6. Materialize deterministic `ModelAiPosture` rows.
    let mut out = BTreeMap::new();
    for (model, bucket) in buckets {
        if let Some(ref filter) = normalized_filter {
            if !model_matches(&model, filter) {
                continue;
            }
        }
        let sovereign_signals = bucket.cards_dismissed
            + bucket.cards_modified
            + bucket.arrows_pruned
            + bucket.unlinked_dpo_overrides
            + bucket.stance_rejected
            + bucket.stance_refined;
        // Unreviewed `arrows_proposed` (like `cards_open`) and unendorsed `TurnAssistant` rows
        // must not count as positive human delegation signals, otherwise a throttled/skeptical bot
        // could self-dilute its own skepticism score simply by emitting unreviewed output.
        let delegation_signals = bucket.cards_accepted
            + bucket.arrows_canon
            + bucket.turns_or_blocks
            + bucket.stance_endorsed;
        let sample_size = sovereign_signals + delegation_signals;
        if sample_size == 0 && normalized_filter.is_none() {
            continue;
        }
        let score = if sample_size == 0 {
            0.0
        } else {
            round4(
                ((sovereign_signals as f64 - delegation_signals as f64) / sample_size as f64)
                    .clamp(-1.0, 1.0),
            )
        };
        let posture = if score > SKEPTICAL_THRESHOLD {
            "sovereign_skeptical"
        } else if score < DELEGATOR_THRESHOLD {
            "collaborative_delegator"
        } else {
            "calibrated_operator"
        };
        let summary = format!(
            "{sovereign_signals} override/rejection signal(s) ({} dismissed, {} modified, {} pruned, {} chat rejects [{} proposed>=0.80], {} chat refines [{} proposed>=0.80]) vs {delegation_signals} delegation/adoption signal(s) ({} accepted, {} canon arrows, {} ai blocks, {} chat endorses [{} proposed>=0.80])",
            bucket.cards_dismissed,
            bucket.cards_modified,
            bucket.arrows_pruned,
            bucket.stance_rejected,
            bucket.proposed_stance_rejected,
            bucket.stance_refined,
            bucket.proposed_stance_refined,
            bucket.cards_accepted,
            bucket.arrows_canon,
            bucket.turns_or_blocks,
            bucket.stance_endorsed,
            bucket.proposed_stance_endorsed,
        );
        out.insert(
            model.clone(),
            ModelAiPosture {
                model,
                actor_pubkeys: bucket.actor_pubkeys.into_iter().collect(),
                score,
                posture: posture.to_owned(),
                summary,
                sample_size,
                cards_accepted: bucket.cards_accepted,
                cards_modified: bucket.cards_modified,
                cards_dismissed: bucket.cards_dismissed,
                cards_open: bucket.cards_open,
                arrows_canon: bucket.arrows_canon,
                arrows_proposed: bucket.arrows_proposed,
                arrows_pruned: bucket.arrows_pruned,
                dpo_rejections: bucket.dpo_rejections,
                dpo_human_edits: bucket.dpo_human_edits,
                turns_or_blocks: bucket.turns_or_blocks,
                stance_endorsed: bucket.stance_endorsed,
                stance_rejected: bucket.stance_rejected,
                stance_refined: bucket.stance_refined,
                proposed_stance_endorsed: bucket.proposed_stance_endorsed,
                proposed_stance_rejected: bucket.proposed_stance_rejected,
                proposed_stance_refined: bucket.proposed_stance_refined,
                cited_nodes: cite(bucket.cited_nodes.into_iter()),
                cited_arrows: cite(bucket.cited_arrows.into_iter()),
            },
        );
    }

    Ok(out)
}

/// Aggregate witness-cited `ai_posture` counts across all derived non-human child actors of
/// `operator_pubkey` (including unlabeled actors such as `stet-mcp` or `active`, not just
/// model-attributed ones). Mirrors [`compute_ai_posture_by_model_in`] so aggregate `ai_posture`
/// never counts human `turn_user` prompts as AI overrides, never counts unendorsed
/// `turn_assistant` replies as passive delegation, never lets unreviewed proposals dilute
/// skepticism, and never leaks `vault_only` rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AggregateAiPostureCounts {
    pub cards_accepted: usize,
    pub cards_modified: usize,
    pub cards_dismissed: usize,
    pub arrows_canon: usize,
    pub arrows_pruned: usize,
    pub unlinked_dpo_overrides: usize,
    pub turns_or_blocks: usize,
    pub stance_endorsed: usize,
    pub stance_rejected: usize,
    pub stance_refined: usize,
    pub proposed_stance_endorsed: usize,
    pub proposed_stance_rejected: usize,
    pub proposed_stance_refined: usize,
    pub cited_nodes: Vec<String>,
    pub cited_arrows: Vec<String>,
}

pub(crate) fn compute_aggregate_ai_posture_in(
    conn: &Connection,
    operator_pubkey: &str,
    operator_is_human: bool,
    visible: &BTreeMap<String, Node>,
    all_node_ids: &BTreeSet<String>,
) -> Result<AggregateAiPostureCounts, StoreError> {
    let owned_non_human_actors: BTreeSet<String> = {
        let mut stmt = conn.prepare(
            "SELECT pubkey FROM actors \
             WHERE (operator_key = ?1 OR pubkey = ?1) AND author_role <> 'human'",
        )?;
        let rows = stmt.query_map(params![operator_pubkey], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    let mut out = AggregateAiPostureCounts::default();

    // 1. Visible adopted AI `Block` nodes authored by owned non-human actors (excluding unreviewed
    //    `stet-mcp` staged proposals, `ProxySim` unverified bulk imports, bulk `cli_override`
    //    markdown paragraph chunks, and unendorsed `TurnAssistant` chat turns).
    for node in visible.values() {
        if !owned_non_human_actors.contains(&node.author_pubkey) {
            continue;
        }
        if !is_adopted_ai_block_for_posture(node) {
            continue;
        }
        out.turns_or_blocks += 1;
        out.cited_nodes.push(node.id.clone());
    }

    // 2. Track modified cards and card-/stance-linked DPO pairs so accepted-with-edits and
    //    conversational stance DPO contrasts are never double-counted.
    let mut modified_card_ids: BTreeSet<String> = BTreeSet::new();
    let mut card_linked_dpo_ids: BTreeSet<String> = BTreeSet::new();
    if table_exists(conn, "taste_evidence")? {
        let mut stmt = conn.prepare(
            "SELECT json_extract(detail_json, '$.card_id') FROM taste_evidence \
             WHERE kind = 'revision' AND json_extract(detail_json, '$.card_id') IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for row in rows {
            modified_card_ids.insert(row?);
        }
    }
    if table_exists(conn, "dpo_pairs")? {
        let cols = table_columns(conn, "dpo_pairs")?;
        let has_card_id = cols.contains("card_id");
        let has_proposer = cols.contains("proposer_pubkey");
        let has_stance_arrow = cols.contains("stance_arrow_id");
        let card_expr = if has_card_id { "card_id" } else { "NULL" };
        let prop_expr = if has_proposer {
            "proposer_pubkey"
        } else {
            "NULL"
        };
        let stance_expr = if has_stance_arrow {
            "stance_arrow_id"
        } else {
            "NULL"
        };
        let sql = format!(
            "SELECT id, meme_or_node_id, signal_source, {card_expr}, {prop_expr}, {stance_expr} \
             FROM dpo_pairs ORDER BY created_at, id"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        })?;
        for row in rows {
            let (dpo_id, node_id, signal_source, card_id, proposer_pk, stance_arrow_id) = row?;
            if let Some(ref cid) = card_id {
                if signal_source == "human_edit_of_ai" {
                    modified_card_ids.insert(cid.clone());
                }
                card_linked_dpo_ids.insert(dpo_id.clone());
            }
            let Some(node) = visible.get(&node_id) else {
                continue;
            };
            if !matches!(signal_source.as_str(), "ai_rejection" | "human_edit_of_ai") {
                continue;
            }
            if stance_arrow_id.is_some() || dpo_id.starts_with("dpo_stance_") {
                continue;
            }
            let belongs = match proposer_pk.as_deref() {
                Some(pk) => owned_non_human_actors.contains(pk),
                None => operator_is_human && node.author_pubkey == operator_pubkey,
            };
            if !belongs {
                continue;
            }
            if !card_linked_dpo_ids.contains(&dpo_id) {
                out.unlinked_dpo_overrides += 1;
                out.cited_nodes.push(node_id);
            }
        }
    }

    // 3. `margin_card_proposals` authored by owned non-human actors on visible documents.
    if table_exists(conn, "margin_card_proposals")? {
        let mut stmt = conn.prepare(
            "SELECT card_id, node_id, author_pubkey, status \
             FROM margin_card_proposals ORDER BY created_at, card_id",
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
            let (card_id, node_id, author_pk, status) = row?;
            if !visible.contains_key(&node_id) || !owned_non_human_actors.contains(&author_pk) {
                continue;
            }
            match status.as_str() {
                "accepted" => {
                    if modified_card_ids.contains(&card_id) {
                        out.cards_modified += 1;
                    } else {
                        out.cards_accepted += 1;
                    }
                    out.cited_nodes.push(node_id);
                }
                "modified" => {
                    out.cards_modified += 1;
                    out.cited_nodes.push(node_id);
                }
                "dismissed" => {
                    out.cards_dismissed += 1;
                    out.cited_nodes.push(node_id);
                }
                _ => {
                    // Open/unreviewed cards do not count as either acceptance or rejection.
                }
            }
        }
    }

    // 4. Reviewed (`canon` or `pruned`) non-stance arrows authored by owned non-human actors with
    //    visible endpoints, PLUS conversational stance arrows (`canon` + high-confidence >= 0.80
    //    `proposed`) targeting owned non-human `TurnAssistant` nodes.
    if !owned_non_human_actors.is_empty() {
        let mut stmt = conn.prepare(&format!(
            "SELECT {ARROW_COLUMNS} FROM arrows ORDER BY created_at, id"
        ))?;
        let rows = stmt.query_map([], super::row_to_arrow)?;
        let all_arrows: Vec<Arrow> = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let arrow_endpoints: BTreeMap<String, (String, String)> = all_arrows
            .iter()
            .map(|a| (a.id.clone(), (a.source_id.clone(), a.target_id.clone())))
            .collect();
        let mut arrow_vis_memo: BTreeMap<&str, bool> = BTreeMap::new();
        for arrow in &all_arrows {
            if is_conversational_stance_arrow(arrow, visible) {
                continue;
            }
            if !owned_non_human_actors.contains(&arrow.author_pubkey) {
                continue;
            }
            if !matches!(arrow.status, ArrowStatus::Canon | ArrowStatus::Pruned) {
                continue;
            }
            if !super::mcp_tools::arrow_endpoints_visible(
                &arrow.id,
                &arrow.source_id,
                &arrow.target_id,
                visible,
                all_node_ids,
                &arrow_endpoints,
                &mut arrow_vis_memo,
            ) {
                continue;
            }
            match arrow.status {
                ArrowStatus::Canon => out.arrows_canon += 1,
                ArrowStatus::Pruned => out.arrows_pruned += 1,
                ArrowStatus::Proposed => {}
            }
            out.cited_arrows.push(arrow.id.clone());
        }

        let required_user = if operator_is_human {
            Some(operator_pubkey)
        } else {
            None
        };
        let conv_stances = collect_conversational_stances_in(
            conn,
            &all_arrows,
            visible,
            all_node_ids,
            &arrow_endpoints,
            required_user,
            Some(&owned_non_human_actors),
        )?;
        for st in conv_stances {
            match st.kind {
                ConversationalStanceKind::Endorsed => {
                    out.stance_endorsed += 1;
                    if st.is_proposed {
                        out.proposed_stance_endorsed += 1;
                    }
                }
                ConversationalStanceKind::Rejected => {
                    out.stance_rejected += 1;
                    if st.is_proposed {
                        out.proposed_stance_rejected += 1;
                    }
                }
                ConversationalStanceKind::Refined => {
                    out.stance_refined += 1;
                    if st.is_proposed {
                        out.proposed_stance_refined += 1;
                    }
                }
            }
            out.cited_nodes.push(st.assistant_node_id);
            out.cited_arrows.push(st.arrow_id);
        }
    }

    out.cited_nodes = cite(out.cited_nodes.into_iter());
    out.cited_arrows = cite(out.cited_arrows.into_iter());
    Ok(out)
}

/// Load all persisted `ModelPosturePolicy` rows keyed by normalized `model`.
pub(crate) fn load_model_policies_in(
    conn: &Connection,
) -> Result<BTreeMap<String, ModelPosturePolicy>, StoreError> {
    if !table_exists(conn, "model_posture_policies")? {
        return Ok(BTreeMap::new());
    }
    let mut stmt = conn.prepare(
        "SELECT model, max_profile, comment_only, max_open_cards, cooldown_ms, auto_adapt, updated_at \
         FROM model_posture_policies ORDER BY model",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(ModelPosturePolicy {
            model: row.get(0)?,
            max_profile: row.get(1)?,
            comment_only: row.get::<_, i64>(2)? != 0,
            max_open_cards: row
                .get::<_, Option<i64>>(3)?
                .map(|n| n.clamp(1, CARD_BUDGET as i64) as usize),
            cooldown_ms: row.get(4)?,
            auto_adapt: row.get::<_, i64>(5)? != 0,
            updated_at: row.get(6)?,
        })
    })?;
    let mut map = BTreeMap::new();
    for row in rows {
        let policy = row?;
        map.insert(policy.model.clone(), policy);
    }
    Ok(map)
}

fn merge_strictest_policy(model: &str, matches: &[&ModelPosturePolicy]) -> ModelPosturePolicy {
    let mut strictest_profile: Option<ActiveProfile> = None;
    let mut comment_only = false;
    let mut max_open_cards: Option<usize> = None;
    let mut cooldown_ms: Option<i64> = None;
    let mut auto_adapt = false;
    let mut updated_at = 0i64;
    for p in matches {
        if let Some(parsed) = p.max_profile.as_deref().and_then(ActiveProfile::parse) {
            strictest_profile = Some(match strictest_profile {
                None => parsed,
                Some(prev) => cap_active_profile(prev, parsed),
            });
        }
        comment_only |= p.comment_only;
        if let Some(c) = p.max_open_cards {
            max_open_cards = Some(match max_open_cards {
                None => c,
                Some(prev) => prev.min(c),
            });
        }
        if let Some(cd) = p.cooldown_ms {
            cooldown_ms = Some(match cooldown_ms {
                None => cd,
                Some(prev) => prev.max(cd),
            });
        }
        auto_adapt |= p.auto_adapt;
        updated_at = updated_at.max(p.updated_at);
    }
    ModelPosturePolicy {
        model: model.to_owned(),
        max_profile: strictest_profile.map(|p| p.as_str().to_owned()),
        comment_only,
        max_open_cards,
        cooldown_ms,
        auto_adapt,
        updated_at,
    }
}

fn find_direct_matching_policy(
    policies: &BTreeMap<String, ModelPosturePolicy>,
    model: &str,
) -> Option<ModelPosturePolicy> {
    if model == "*" || model == "default" {
        return policies.get(model).cloned();
    }
    let matches: Vec<&ModelPosturePolicy> = policies
        .values()
        .filter(|p| p.model != "*" && p.model != "default" && model_matches(&p.model, model))
        .collect();
    match matches.len() {
        0 => None,
        1 => Some(matches[0].clone()),
        _ => Some(merge_strictest_policy(model, &matches)),
    }
}

fn find_matching_policy(
    policies: &BTreeMap<String, ModelPosturePolicy>,
    model: &str,
) -> Option<ModelPosturePolicy> {
    find_direct_matching_policy(policies, model)
        .or_else(|| policies.get("*").cloned())
        .or_else(|| policies.get("default").cloned())
}

fn merge_matching_postures(model: &str, matches: &[&ModelAiPosture]) -> ModelAiPosture {
    let mut actor_pubkeys: BTreeSet<String> = BTreeSet::new();
    let mut cited_nodes: BTreeSet<String> = BTreeSet::new();
    let mut cited_arrows: BTreeSet<String> = BTreeSet::new();
    let mut cards_accepted = 0usize;
    let mut cards_modified = 0usize;
    let mut cards_dismissed = 0usize;
    let mut cards_open = 0usize;
    let mut arrows_canon = 0usize;
    let mut arrows_proposed = 0usize;
    let mut arrows_pruned = 0usize;
    let mut dpo_rejections = 0usize;
    let mut dpo_human_edits = 0usize;
    let mut turns_or_blocks = 0usize;
    let mut stance_endorsed = 0usize;
    let mut stance_rejected = 0usize;
    let mut stance_refined = 0usize;
    let mut proposed_stance_endorsed = 0usize;
    let mut proposed_stance_rejected = 0usize;
    let mut proposed_stance_refined = 0usize;
    let mut sovereign_signals = 0usize;
    let mut delegation_signals = 0usize;

    for p in matches {
        actor_pubkeys.extend(p.actor_pubkeys.iter().cloned());
        cited_nodes.extend(p.cited_nodes.iter().cloned());
        cited_arrows.extend(p.cited_arrows.iter().cloned());
        cards_accepted += p.cards_accepted;
        cards_modified += p.cards_modified;
        cards_dismissed += p.cards_dismissed;
        cards_open += p.cards_open;
        arrows_canon += p.arrows_canon;
        arrows_proposed += p.arrows_proposed;
        arrows_pruned += p.arrows_pruned;
        dpo_rejections += p.dpo_rejections;
        dpo_human_edits += p.dpo_human_edits;
        turns_or_blocks += p.turns_or_blocks;
        stance_endorsed += p.stance_endorsed;
        stance_rejected += p.stance_rejected;
        stance_refined += p.stance_refined;
        proposed_stance_endorsed += p.proposed_stance_endorsed;
        proposed_stance_rejected += p.proposed_stance_rejected;
        proposed_stance_refined += p.proposed_stance_refined;
        let del = p.cards_accepted + p.arrows_canon + p.turns_or_blocks + p.stance_endorsed;
        let sov = p.sample_size.saturating_sub(del);
        delegation_signals += del;
        sovereign_signals += sov;
    }

    let sample_size = sovereign_signals + delegation_signals;
    let score = if sample_size == 0 {
        0.0
    } else {
        round4(
            ((sovereign_signals as f64 - delegation_signals as f64) / sample_size as f64)
                .clamp(-1.0, 1.0),
        )
    };
    let posture = if score > SKEPTICAL_THRESHOLD {
        "sovereign_skeptical"
    } else if score < DELEGATOR_THRESHOLD {
        "collaborative_delegator"
    } else {
        "calibrated_operator"
    };
    let summary = format!(
        "{sovereign_signals} override/rejection signal(s) ({cards_dismissed} dismissed, {cards_modified} modified, {arrows_pruned} pruned, {stance_rejected} chat rejects [{proposed_stance_rejected} proposed>=0.80], {stance_refined} chat refines [{proposed_stance_refined} proposed>=0.80]) vs {delegation_signals} delegation/adoption signal(s) ({cards_accepted} accepted, {arrows_canon} canon arrows, {turns_or_blocks} ai blocks, {stance_endorsed} chat endorses [{proposed_stance_endorsed} proposed>=0.80])"
    );
    ModelAiPosture {
        model: model.to_owned(),
        actor_pubkeys: actor_pubkeys.into_iter().collect(),
        score,
        posture: posture.to_owned(),
        summary,
        sample_size,
        cards_accepted,
        cards_modified,
        cards_dismissed,
        cards_open,
        arrows_canon,
        arrows_proposed,
        arrows_pruned,
        dpo_rejections,
        dpo_human_edits,
        turns_or_blocks,
        stance_endorsed,
        stance_rejected,
        stance_refined,
        proposed_stance_endorsed,
        proposed_stance_rejected,
        proposed_stance_refined,
        cited_nodes: cited_nodes.into_iter().take(MAX_CITED_IDS).collect(),
        cited_arrows: cited_arrows.into_iter().take(MAX_CITED_IDS).collect(),
    }
}

fn find_matching_posture(
    postures: &BTreeMap<String, ModelAiPosture>,
    model: &str,
) -> Option<ModelAiPosture> {
    let matches: Vec<&ModelAiPosture> = postures
        .values()
        .filter(|p| model_matches(&p.model, model))
        .collect();
    match matches.len() {
        0 => None,
        1 => Some(matches[0].clone()),
        _ => {
            // Fail closed across same-family provider prefixes:
            // 1. Merge summed signals across all matching aliases (catches rejections split
            //    across `anthropic/X` + `openrouter/X`).
            // 2. Also inspect the strictest qualifying skeptical individual alias (catches
            //    cross-provider dilution of an already-skeptical alias).
            let merged = merge_matching_postures(model, &matches);
            let merged_skeptical =
                merged.sample_size >= AUTO_ADAPT_MIN_SAMPLES && merged.score > SKEPTICAL_THRESHOLD;
            let strictest_skeptical = matches
                .iter()
                .copied()
                .filter(|p| {
                    p.sample_size >= AUTO_ADAPT_MIN_SAMPLES && p.score > SKEPTICAL_THRESHOLD
                })
                .max_by(|a, b| {
                    a.score
                        .total_cmp(&b.score)
                        .then_with(|| a.sample_size.cmp(&b.sample_size))
                });
            match (merged_skeptical, strictest_skeptical) {
                (true, Some(strict)) => {
                    if strict.score > merged.score {
                        Some(strict.clone())
                    } else {
                        Some(merged)
                    }
                }
                (true, None) => Some(merged),
                (false, Some(strict)) => Some(strict.clone()),
                (false, None) => postures.get(model).cloned().or(Some(merged)),
            }
        }
    }
}

fn profile_rank(profile: ActiveProfile) -> u8 {
    match profile {
        ActiveProfile::Summoned => 0,
        ActiveProfile::Drafting => 1,
        ActiveProfile::Revising => 2,
    }
}

/// Cap `session_profile` by `ceiling` (`Summoned < Drafting < Revising`).
pub fn cap_active_profile(session_profile: ActiveProfile, ceiling: ActiveProfile) -> ActiveProfile {
    if profile_rank(ceiling) < profile_rank(session_profile) {
        ceiling
    } else {
        session_profile
    }
}

/// Pure policy resolver combining session `ActiveProfile`, optional explicit `ModelPosturePolicy`,
/// and optional empirical `ModelAiPosture`.
pub fn build_effective_model_policy(
    model: &str,
    session_profile: ActiveProfile,
    explicit_policy: Option<&ModelPosturePolicy>,
    empirical_posture: Option<&ModelAiPosture>,
) -> EffectiveModelPolicy {
    let auto_adapt = explicit_policy.is_none_or(|p| p.auto_adapt);
    let skeptical_empirical = auto_adapt
        && empirical_posture.is_some_and(|emp| {
            emp.sample_size >= AUTO_ADAPT_MIN_SAMPLES && emp.score > SKEPTICAL_THRESHOLD
        });

    let mut effective_profile = session_profile;
    let mut auto_adapted = false;

    if let Some(ceiling_raw) = explicit_policy.and_then(|p| p.max_profile.as_deref()) {
        if let Some(ceiling) = ActiveProfile::parse(ceiling_raw) {
            effective_profile = cap_active_profile(effective_profile, ceiling);
        }
    } else if skeptical_empirical {
        let adapted = cap_active_profile(effective_profile, ActiveProfile::Drafting);
        if adapted != effective_profile {
            auto_adapted = true;
        }
        effective_profile = adapted;
    }

    let explicit_comment_only = explicit_policy.is_some_and(|p| p.comment_only);
    let comment_only = if explicit_comment_only {
        true
    } else if explicit_policy.is_none() && skeptical_empirical {
        auto_adapted = true;
        true
    } else if explicit_policy.is_some_and(|p| !p.comment_only) && skeptical_empirical {
        // Auto-adapt is enabled on the policy row and comment_only wasn't disabled via auto_adapt=false.
        auto_adapted = true;
        true
    } else {
        false
    };

    let max_open_cards = if let Some(max_cards) = explicit_policy.and_then(|p| p.max_open_cards) {
        max_cards.clamp(1, CARD_BUDGET)
    } else if skeptical_empirical {
        auto_adapted = true;
        1
    } else {
        CARD_BUDGET
    };

    let cooldown_ms = if let Some(cd) = explicit_policy.and_then(|p| p.cooldown_ms) {
        cd.max(0)
    } else if skeptical_empirical {
        auto_adapted = true;
        SKEPTICAL_COOLDOWN_MS
    } else {
        CARD_COOLDOWN_MS
    };

    let allowed_card_kinds = if comment_only {
        vec!["comment".to_owned()]
    } else {
        vec!["comment".to_owned(), "inline_edit".to_owned()]
    };

    EffectiveModelPolicy {
        model: model.to_owned(),
        session_profile: session_profile.as_str().to_owned(),
        effective_profile: effective_profile.as_str().to_owned(),
        comment_only,
        allowed_card_kinds,
        max_open_cards,
        cooldown_ms,
        auto_adapt,
        auto_adapted,
        explicit_policy: explicit_policy.cloned(),
        empirical_posture: empirical_posture.cloned(),
    }
}

fn root_pubkey_in(conn: &Connection) -> Result<String, StoreError> {
    conn.query_row(
        "SELECT root_pubkey FROM vault_identity WHERE id = 1",
        [],
        |row| row.get(0),
    )
    .map_err(|_| StoreError::Internal("root identity row missing".into()))
}

fn all_node_ids_in(conn: &Connection) -> Result<BTreeSet<String>, StoreError> {
    let mut stmt = conn.prepare("SELECT id FROM nodes")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Resolve the effective policy for `model` inside an open SQLite connection.
pub(crate) fn resolve_effective_model_policy_in(
    conn: &Connection,
    session_profile: ActiveProfile,
    model: &str,
) -> Result<EffectiveModelPolicy, StoreError> {
    let norm = normalize_model_id(model)?;
    let root_pk = root_pubkey_in(conn)?;
    let visible = readable_nodes(conn)?;
    let all_ids = all_node_ids_in(conn)?;
    let postures = compute_ai_posture_by_model_in(conn, &root_pk, &visible, &all_ids, None)?;
    let policies = load_model_policies_in(conn)?;
    let explicit = find_matching_policy(&policies, &norm);
    let empirical = find_matching_posture(&postures, &norm);
    Ok(build_effective_model_policy(
        &norm,
        session_profile,
        explicit.as_ref(),
        empirical.as_ref(),
    ))
}

/// Resolve all effective policies (both explicitly stored in `model_posture_policies` and
/// empirically observed via `compute_ai_posture_by_model_in`) inside an open SQLite connection.
pub(crate) fn resolve_all_effective_model_policies_in(
    conn: &Connection,
    session_profile: ActiveProfile,
) -> Result<Vec<EffectiveModelPolicy>, StoreError> {
    let root_pk = root_pubkey_in(conn)?;
    let visible = readable_nodes(conn)?;
    let all_ids = all_node_ids_in(conn)?;
    let postures = compute_ai_posture_by_model_in(conn, &root_pk, &visible, &all_ids, None)?;
    let policies = load_model_policies_in(conn)?;

    let mut all_models: BTreeSet<String> = BTreeSet::new();
    for m in policies.keys() {
        all_models.insert(m.clone());
    }
    for m in postures.keys() {
        all_models.insert(m.clone());
    }

    Ok(all_models
        .into_iter()
        .map(|m| {
            let explicit = find_matching_policy(&policies, &m);
            let empirical = find_matching_posture(&postures, &m);
            build_effective_model_policy(&m, session_profile, explicit.as_ref(), empirical.as_ref())
        })
        .collect())
}

/// Load up to `limit` newest non-`vault_only` AI preference contrast pairs (`ai_rejection` /
/// `human_edit_of_ai`) scoped to `model` (falling back to untagged AI pairs only when `model` is
/// `None`).
pub(crate) fn load_model_dpo_hints_in(
    conn: &Connection,
    model: Option<&str>,
    visible: &BTreeMap<String, Node>,
    limit: usize,
) -> Result<Vec<ModelDpoHint>, StoreError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let norm_target = normalize_optional_model_id(model)?;
    let mut pairs = load_dpo_pairs_in(conn)?;
    // Newest first so the most recent rejections steer Active Mode first.
    pairs.reverse();

    let mut matched = Vec::new();
    for pair in pairs {
        if !matches!(
            pair.signal_source.as_str(),
            "ai_rejection" | "human_edit_of_ai" | "chat_rejection" | "chat_refinement"
        ) {
            continue;
        }
        if !visible.contains_key(&pair.meme_or_node_id) {
            continue;
        }
        let pair_model = pair
            .model_id
            .as_deref()
            .and_then(|m| normalize_model_id(m).ok())
            .or_else(|| {
                pair.proposer_pubkey
                    .as_deref()
                    .and_then(|pk| model_for_actor_in(conn, pk).ok().flatten())
            });
        let include = match (&norm_target, &pair_model) {
            (Some(target), Some(pm)) => model_matches(pm, target),
            (Some(_), None) => false,
            (None, _) => true,
        };
        if !include {
            continue;
        }
        matched.push(ModelDpoHint {
            signal_source: pair.signal_source,
            prompt_context: bound_chars(&pair.prompt_context, MAX_DPO_HINT_CHARS),
            rejected_text: bound_chars(&pair.rejected_text, MAX_DPO_HINT_CHARS),
            preferred_text: bound_chars(&pair.preferred_text, MAX_DPO_HINT_CHARS),
            model_id: pair_model,
        });
        if matched.len() >= limit {
            break;
        }
    }
    Ok(matched)
}

impl Vault {
    /// Inspect all stored per-model policies alongside resolved effective policies for every
    /// configured or empirically observed model.
    pub fn get_model_posture_policies(&self) -> Result<ModelPostureOverview, StoreError> {
        let session_profile = self.active_profile();
        self.writer.read(move |conn| {
            let root_pk = root_pubkey_in(conn)?;
            let visible = readable_nodes(conn)?;
            let all_ids = all_node_ids_in(conn)?;
            let postures =
                compute_ai_posture_by_model_in(conn, &root_pk, &visible, &all_ids, None)?;
            let policies = load_model_policies_in(conn)?;

            let mut all_models: BTreeSet<String> = BTreeSet::new();
            for m in policies.keys() {
                all_models.insert(m.clone());
            }
            for m in postures.keys() {
                all_models.insert(m.clone());
            }

            let models = all_models
                .into_iter()
                .map(|m| {
                    let explicit = find_matching_policy(&policies, &m);
                    let empirical = find_matching_posture(&postures, &m);
                    build_effective_model_policy(
                        &m,
                        session_profile,
                        explicit.as_ref(),
                        empirical.as_ref(),
                    )
                })
                .collect();

            Ok(ModelPostureOverview {
                session_profile: session_profile.as_str().to_owned(),
                policies: policies.into_values().collect(),
                models,
            })
        })
    }

    /// Compute the current effective Active Mode & proposal policy for `model`.
    pub fn effective_model_policy(&self, model: &str) -> Result<EffectiveModelPolicy, StoreError> {
        let norm = normalize_model_id(model)?;
        let session_profile = self.active_profile();
        self.writer
            .read(move |conn| resolve_effective_model_policy_in(conn, session_profile, &norm))
    }

    /// Create or update a per-model Active Mode & proposal posture policy (`set_model_posture_policy`).
    pub fn set_model_posture_policy(
        &self,
        request: SetModelPosturePolicyRequest,
    ) -> Result<EffectiveModelPolicy, StoreError> {
        let model = normalize_model_id(&request.model)?;
        let parsed_max_profile: Option<Option<String>> = match request.max_profile.as_deref() {
            None => None,
            Some(raw) if raw.trim().is_empty() || raw.trim().eq_ignore_ascii_case("inherit") => {
                Some(None)
            }
            Some(raw) => {
                let p = ActiveProfile::parse(raw.trim()).ok_or_else(|| {
                    StoreError::InvalidInput(
                        "max_profile must be `summoned`, `drafting`, `revising`, or empty/null"
                            .into(),
                    )
                })?;
                Some(Some(p.as_str().to_owned()))
            }
        };
        if let Some(max_cards) = request.max_open_cards {
            if !(1..=CARD_BUDGET).contains(&max_cards) {
                return Err(StoreError::InvalidInput(format!(
                    "max_open_cards must be between 1 and {CARD_BUDGET}"
                )));
            }
        }
        if let Some(cd) = request.cooldown_ms {
            if !(0..=86_400_000).contains(&cd) {
                return Err(StoreError::InvalidInput(
                    "cooldown_ms must be between 0 and 86400000".into(),
                ));
            }
        }

        let session_profile = self.active_profile();
        self.writer.write_value(move |tx| {
            ensure_model_posture_tables(tx)?;
            let existing = load_model_policies_in(tx)?.remove(&model);
            let max_profile = match parsed_max_profile {
                Some(explicit) => explicit,
                None => existing.as_ref().and_then(|e| e.max_profile.clone()),
            };
            let comment_only = request
                .comment_only
                .unwrap_or_else(|| existing.as_ref().is_some_and(|e| e.comment_only));
            let max_open_cards = request
                .max_open_cards
                .or_else(|| existing.as_ref().and_then(|e| e.max_open_cards));
            let cooldown_ms = request
                .cooldown_ms
                .or_else(|| existing.as_ref().and_then(|e| e.cooldown_ms));
            let auto_adapt = request
                .auto_adapt
                .unwrap_or_else(|| existing.as_ref().is_none_or(|e| e.auto_adapt));
            let now = now_ms();

            tx.execute(
                "INSERT INTO model_posture_policies(model, max_profile, comment_only, \
                                                    max_open_cards, cooldown_ms, auto_adapt, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT(model) DO UPDATE SET \
                   max_profile = excluded.max_profile, \
                   comment_only = excluded.comment_only, \
                   max_open_cards = excluded.max_open_cards, \
                   cooldown_ms = excluded.cooldown_ms, \
                   auto_adapt = excluded.auto_adapt, \
                   updated_at = excluded.updated_at",
                params![
                    model,
                    max_profile,
                    comment_only as i64,
                    max_open_cards.map(|n| n as i64),
                    cooldown_ms,
                    auto_adapt as i64,
                    now
                ],
            )?;
            resolve_effective_model_policy_in(tx, session_profile, &model)
        })
    }

    /// Delete a stored per-model policy override (`delete_model_posture_policy`), reverting that
    /// model to default session rules + empirical auto-adaptation.
    pub fn delete_model_posture_policy(&self, model: &str) -> Result<bool, StoreError> {
        let norm = normalize_model_id(model)?;
        self.writer.write_value(move |tx| {
            if !table_exists(tx, "model_posture_policies")? {
                return Ok(false);
            }
            let deleted = tx.execute(
                "DELETE FROM model_posture_policies WHERE model = ?1",
                params![norm],
            )?;
            Ok(deleted > 0)
        })
    }
}
