//! Native `v8` Author Taste Profile reanalysis (`stet.taste.profile.v1`) and deterministic G1–G4
//! Active Mode session orchestration (`ActiveModeRunner`) backed by `v8` graph/burst/proposal rows.
//!
//! - **Taste tables (`taste_rules`, `taste_evidence`, `taste_snapshots`)** are created lazily on
//!   the first `v8` taste write (or margin-card resolution) so untouched fresh `v8` vaults preserve
//!   `legacy_tables = false` in `get_taste_profile()`, while active vaults gain full deterministic
//!   voice profiling over visible human drafts, settled prose, explicit rules, and `dpo_pairs`.
//! - **Active Mode (`ActiveModeRunner`)** runs single-flight G1–G4 arbitration per document over
//!   `v8_bursts`, `live_projections`, `trace_gloss` / `l2_burst` lineage evidence, and
//!   `margin_card_proposals`, exposing the exact `activePrepare` / `activeAdvanceGate` /
//!   `activeCommitDraft` / `activeAbort` phase contract consumed by the Host orchestrator.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::burst::DiffSnapshot;
use crate::lineage::runner::{RunnerLimits, CARD_BUDGET, CARD_COOLDOWN_MS};
use crate::lineage::taste::{
    analyze_taste, corpus_watermark, TasteDocument, TasteEvidence, TasteProfile as RawTasteProfile,
    TasteRule, TasteSnapshot, TASTE_ALGORITHM_VERSION, TASTE_PROFILE_SCHEMA,
};
use crate::lineage::{
    decide_taste_reanalysis, ActiveClaim, ActiveModeRunner, ActiveProfile, CardDraft, CardKind,
    LineageKind, LineageNode, ReanalysisDecision, ReanalysisPolicy, ReanalysisReason,
    RecipeContext, RunOutcome,
};
use crate::store::StoreError;

use super::mcp_tools::{
    MarginCardAction, MarginCardDecision, MarginCardProposal, McpToolError, NewMarginCardProposal,
    TasteRuleOut, TasteSnapshotOut,
};
use super::{now_ms, root_seed, schema, Vault};

static ACTIVE_TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

fn mint_v8_id(prefix: &str, seed_str: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"stet.v8.active.v1\0");
    hasher.update(prefix.as_bytes());
    hasher.update(b"\0");
    hasher.update(seed_str.as_bytes());
    hasher.update(now_ms().to_le_bytes());
    hasher.update(
        ACTIVE_TOKEN_COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .to_le_bytes(),
    );
    format!("{prefix}_{}", &hex::encode(hasher.finalize())[..20])
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, StoreError> {
    let n: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![name],
        |row| row.get(0),
    )?;
    Ok(n > 0)
}

const V8_TASTE_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS taste_rules (
  rule_id         TEXT PRIMARY KEY CHECK (length(rule_id) > 0),
  author_pubkey   TEXT NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  scope           TEXT NOT NULL CHECK (scope IN ('global','project','document')),
  scope_ref       TEXT NOT NULL,
  polarity        TEXT NOT NULL CHECK (polarity IN ('prefer','avoid')),
  instruction     TEXT NOT NULL CHECK (length(trim(instruction)) > 0),
  active          INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0,1)),
  created_at      INTEGER NOT NULL CHECK (created_at >= 0),
  updated_at      INTEGER NOT NULL CHECK (updated_at >= created_at),
  CHECK ((scope = 'global' AND scope_ref = '') OR
         (scope <> 'global' AND length(trim(scope_ref)) > 0))
) STRICT;
CREATE INDEX IF NOT EXISTS taste_rules_scope ON taste_rules(scope, scope_ref, active);

CREATE TABLE IF NOT EXISTS taste_evidence (
  evidence_id    TEXT PRIMARY KEY CHECK (length(evidence_id) > 0),
  kind           TEXT NOT NULL CHECK (kind IN
                    ('diction','style','revision','rejection','acceptance')),
  polarity       TEXT NOT NULL CHECK (polarity IN ('positive','negative')),
  scope          TEXT NOT NULL CHECK (scope IN ('global','project','document')),
  scope_ref      TEXT NOT NULL,
  subject        TEXT NOT NULL CHECK (length(trim(subject)) > 0),
  detail_json    TEXT NOT NULL CHECK (json_valid(detail_json)),
  post_id        TEXT,
  node_id        TEXT,
  tx_id          INTEGER,
  origin         TEXT NOT NULL CHECK (origin IN
                    ('human','human_adopted','ai','quoted','imported')),
  observed_at    INTEGER NOT NULL CHECK (observed_at >= 0),
  CHECK ((scope = 'global' AND scope_ref = '') OR
         (scope <> 'global' AND length(trim(scope_ref)) > 0)),
  CHECK ((post_id IS NULL AND node_id IS NULL AND tx_id IS NULL) OR
         (post_id IS NOT NULL AND node_id IS NOT NULL AND tx_id IS NOT NULL))
) STRICT;
CREATE INDEX IF NOT EXISTS taste_evidence_kind ON taste_evidence(kind, polarity, scope, scope_ref);

CREATE TABLE IF NOT EXISTS taste_snapshots (
  snapshot_id       TEXT PRIMARY KEY CHECK (length(snapshot_id) > 0),
  scope             TEXT NOT NULL CHECK (scope IN ('global','project','document')),
  scope_ref         TEXT NOT NULL,
  schema            TEXT NOT NULL CHECK (schema = 'stet.taste.profile.v1'),
  algorithm_version TEXT NOT NULL CHECK (length(trim(algorithm_version)) > 0),
  corpus_watermark  TEXT NOT NULL CHECK (length(trim(corpus_watermark)) > 0),
  profile_json      TEXT NOT NULL CHECK (json_valid(profile_json)),
  created_at        INTEGER NOT NULL CHECK (created_at >= 0),
  CHECK ((scope = 'global' AND scope_ref = '') OR
         (scope <> 'global' AND length(trim(scope_ref)) > 0)),
  UNIQUE (scope, scope_ref, corpus_watermark, algorithm_version)
) STRICT;
CREATE INDEX IF NOT EXISTS taste_snapshots_latest
  ON taste_snapshots(scope, scope_ref, created_at, snapshot_id);

CREATE TRIGGER IF NOT EXISTS taste_evidence_no_update
BEFORE UPDATE ON taste_evidence
BEGIN
  SELECT RAISE(ABORT, 'taste_evidence is append-only');
END;
CREATE TRIGGER IF NOT EXISTS taste_evidence_no_delete
BEFORE DELETE ON taste_evidence
BEGIN
  SELECT RAISE(ABORT, 'taste_evidence is append-only');
END;
CREATE TRIGGER IF NOT EXISTS taste_snapshots_no_update
BEFORE UPDATE ON taste_snapshots
BEGIN
  SELECT RAISE(ABORT, 'taste snapshots are immutable');
END;
CREATE TRIGGER IF NOT EXISTS taste_snapshots_no_delete
BEFORE DELETE ON taste_snapshots
BEGIN
  SELECT RAISE(ABORT, 'taste snapshots are immutable');
END;
"#;

/// Lazily ensure `v8`-compatible `taste_rules`, `taste_evidence`, and `taste_snapshots` exist,
/// normalizing legacy v7 `BLOB` / `v7_posts` foreign-key definitions in place when writing to a
/// migrated vault.
pub fn ensure_v8_taste_tables(tx: &Transaction<'_>) -> Result<(), StoreError> {
    if table_exists(tx, "taste_rules")? {
        let col_type: Option<String> = tx
            .query_row(
                "SELECT upper(type) FROM pragma_table_info('taste_rules') WHERE name = 'author_pubkey'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if col_type.as_deref() == Some("BLOB") {
            let (root_pubkey, _) = root_seed(tx)?;
            tx.execute_batch(
                "CREATE TABLE _v8_taste_rules (
                   rule_id       TEXT PRIMARY KEY CHECK (length(rule_id) > 0),
                   author_pubkey TEXT NOT NULL,
                   scope         TEXT NOT NULL CHECK (scope IN ('global','project','document')),
                   scope_ref     TEXT NOT NULL,
                   polarity      TEXT NOT NULL CHECK (polarity IN ('prefer','avoid')),
                   instruction   TEXT NOT NULL CHECK (length(trim(instruction)) > 0),
                   active        INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0,1)),
                   created_at    INTEGER NOT NULL CHECK (created_at >= 0),
                   updated_at    INTEGER NOT NULL CHECK (updated_at >= created_at),
                   CHECK ((scope = 'global' AND scope_ref = '') OR
                          (scope <> 'global' AND length(trim(scope_ref)) > 0))
                 ) STRICT;",
            )?;
            tx.execute(
                "INSERT INTO _v8_taste_rules(rule_id, author_pubkey, scope, scope_ref, polarity, \
                                             instruction, active, created_at, updated_at) \
                 SELECT rule_id, \
                        CASE WHEN typeof(author_pubkey) = 'blob' AND length(author_pubkey) = 32 \
                             THEN lower(hex(author_pubkey)) ELSE ?1 END, \
                        scope, scope_ref, polarity, instruction, active, created_at, updated_at \
                 FROM taste_rules",
                params![root_pubkey],
            )?;
            tx.execute_batch(
                "DROP TABLE taste_rules;
                 ALTER TABLE _v8_taste_rules RENAME TO taste_rules;
                 CREATE INDEX IF NOT EXISTS taste_rules_scope ON taste_rules(scope, scope_ref, active);",
            )?;
        }
    }
    if table_exists(tx, "taste_evidence")? {
        let sql: Option<String> = tx
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'taste_evidence'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if sql
            .as_deref()
            .is_some_and(|s| s.contains("REFERENCES") || s.contains("posts("))
        {
            tx.execute_batch(
                "CREATE TABLE _v8_taste_evidence (
                   evidence_id TEXT PRIMARY KEY CHECK (length(evidence_id) > 0),
                   kind        TEXT NOT NULL CHECK (kind IN
                                 ('diction','style','revision','rejection','acceptance')),
                   polarity    TEXT NOT NULL CHECK (polarity IN ('positive','negative')),
                   scope       TEXT NOT NULL CHECK (scope IN ('global','project','document')),
                   scope_ref   TEXT NOT NULL,
                   subject     TEXT NOT NULL CHECK (length(trim(subject)) > 0),
                   detail_json TEXT NOT NULL CHECK (json_valid(detail_json)),
                   post_id     TEXT,
                   node_id     TEXT,
                   tx_id       INTEGER,
                   origin      TEXT NOT NULL CHECK (origin IN
                                 ('human','human_adopted','ai','quoted','imported')),
                   observed_at INTEGER NOT NULL CHECK (observed_at >= 0),
                   CHECK ((scope = 'global' AND scope_ref = '') OR
                          (scope <> 'global' AND length(trim(scope_ref)) > 0)),
                   CHECK ((post_id IS NULL AND node_id IS NULL AND tx_id IS NULL) OR
                          (post_id IS NOT NULL AND node_id IS NOT NULL AND tx_id IS NOT NULL))
                 ) STRICT;
                 INSERT INTO _v8_taste_evidence
                   SELECT evidence_id, kind, polarity, scope, scope_ref, subject, detail_json,
                          post_id, node_id, tx_id, origin, observed_at
                   FROM taste_evidence;
                 DROP TABLE taste_evidence;
                 ALTER TABLE _v8_taste_evidence RENAME TO taste_evidence;
                 CREATE INDEX IF NOT EXISTS taste_evidence_kind
                   ON taste_evidence(kind, polarity, scope, scope_ref);",
            )?;
        }
    }
    tx.execute_batch(V8_TASTE_DDL)?;
    Ok(())
}

/// Record an editorial margin-card decision (`accept`, `modify`, or `dismiss`) in `taste_evidence`.
pub(crate) fn record_margin_card_taste_evidence_in_tx(
    tx: &Transaction<'_>,
    card: &MarginCardProposal,
    decision: MarginCardDecision,
    modified_text: Option<&str>,
    observed_at: i64,
) -> Result<(), StoreError> {
    ensure_v8_taste_tables(tx)?;
    let (kind, polarity, origin, subject) = match decision {
        MarginCardDecision::Accept => (
            "acceptance",
            "positive",
            "human_adopted",
            format!("accepted {}", card.kind),
        ),
        MarginCardDecision::Modify => (
            "revision",
            "positive",
            "human",
            format!("revised {}", card.kind),
        ),
        MarginCardDecision::Dismiss => (
            "rejection",
            "negative",
            "ai",
            format!("dismissed {}", card.kind),
        ),
    };
    let evidence_id = format!(
        "tev_{}",
        &schema::sha256_hex(format!("card:{}:{kind}", card.card_id).as_bytes())[..24]
    );
    let card_model = super::posture::model_for_actor_in(tx, &card.author_pubkey)?;
    let detail = json!({
        "card_id": card.card_id,
        "action": card.action,
        "author_pubkey": card.author_pubkey,
        "model": card_model,
        "rationale": card.rationale,
        "proposed_body": card.body,
        "modified_text": modified_text,
    })
    .to_string();
    tx.execute(
        "INSERT INTO taste_evidence(evidence_id, kind, polarity, scope, scope_ref, subject, \
                                    detail_json, post_id, node_id, tx_id, origin, observed_at) \
         VALUES (?1, ?2, ?3, 'global', '', ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
         ON CONFLICT(evidence_id) DO NOTHING",
        params![
            evidence_id,
            kind,
            polarity,
            subject,
            detail,
            card.node_id,
            card.target_block_id,
            card.anchor_tx_id,
            origin,
            observed_at
        ],
    )?;
    Ok(())
}

// ---- Taste Profile Request & Outcome DTOs -------------------------------------------------

/// Request to pin an explicit human style rule (`add_taste_rule`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddTasteRuleRequest {
    #[serde(default)]
    pub rule_id: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub scope_ref: Option<String>,
    pub polarity: String,
    pub instruction: String,
}

/// Request to activate or deactivate a pinned taste rule (`set_taste_rule_active`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetTasteRuleActiveRequest {
    pub rule_id: String,
    pub active: bool,
}

/// Request to run a policy-gated or manual Author Taste Profile pass (`reanalyze_taste`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReanalyzeTasteRequest {
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub scope_ref: Option<String>,
    #[serde(default)]
    pub manual: bool,
}

/// Outcome of `reanalyze_taste`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReanalyzeTasteOutcome {
    pub analyzed: bool,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_due_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<TasteSnapshotOut>,
}

fn normalize_taste_scope(
    raw_scope: Option<&str>,
    raw_ref: Option<&str>,
) -> Result<(String, String), StoreError> {
    let scope = raw_scope
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("global")
        .to_ascii_lowercase();
    let scope_ref = raw_ref.map(str::trim).unwrap_or("").to_owned();
    match scope.as_str() {
        "global" => {
            if !scope_ref.is_empty() {
                return Err(StoreError::InvalidInput(
                    "global taste scope requires an empty scope_ref".into(),
                ));
            }
            Ok((scope, String::new()))
        }
        "project" | "document" => {
            if scope_ref.is_empty() {
                return Err(StoreError::InvalidInput(format!(
                    "`{scope}` taste scope requires a non-empty scope_ref"
                )));
            }
            Ok((scope, scope_ref))
        }
        other => Err(StoreError::InvalidInput(format!(
            "unknown taste scope `{other}` (expected global, project, or document)"
        ))),
    }
}

fn read_agent_block_set(local_meta_json: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(local_meta_json) else {
        return out;
    };
    match map.get("agent_blocks") {
        Some(Value::Array(arr)) => {
            for item in arr {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    out.insert(s.to_owned());
                }
            }
        }
        Some(Value::Object(obj)) => {
            for (k, v) in obj {
                if v.as_bool() == Some(true) && !k.trim().is_empty() {
                    out.insert(k.trim().to_owned());
                }
            }
        }
        _ => {}
    }
    out
}

fn doc_board_from_meta(meta_json: &str, local_meta_json: &str) -> String {
    for raw in [local_meta_json, meta_json] {
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) {
            if let Some(board) = map.get("board").and_then(Value::as_str) {
                if !board.trim().is_empty() {
                    return board.trim().to_owned();
                }
            }
            if let Some(board) = map
                .get("legacy")
                .and_then(|l| l.get("board"))
                .and_then(Value::as_str)
            {
                if !board.trim().is_empty() {
                    return board.trim().to_owned();
                }
            }
        }
    }
    String::new()
}

type CollectedV8TasteCorpus = (Vec<TasteDocument>, Vec<TasteRule>, Vec<TasteEvidence>);

fn collect_v8_taste_corpus(
    conn: &Connection,
    scope: &str,
    scope_ref: &str,
) -> Result<CollectedV8TasteCorpus, StoreError> {
    let mut readable_docs: BTreeMap<String, (String, String, String, String, i64)> =
        BTreeMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT n.id, n.kind, n.content, n.meta_json, n.local_meta_json, n.created_at \
             FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE ev.effective_visibility <> 'vault_only' \
               AND n.author_role = 'human' \
               AND n.kind IN ('block', 'turn_user') \
               AND lower(COALESCE(json_extract(n.meta_json, '$.provenance_role'), '')) \
                   NOT IN ('unverified', 'bot', 'external', 'human_accepted_ai') \
               AND lower(COALESCE(json_extract(n.local_meta_json, '$.provenance_role'), '')) \
                   NOT IN ('unverified', 'bot', 'external', 'human_accepted_ai') \
               AND json_extract(n.meta_json, '$.external_source') IS NULL \
               AND COALESCE(json_extract(n.meta_json, '$.settled_from.quoted'), 0) <> 1 \
               AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) <> 1 \
               AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
               AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
               AND NOT EXISTS ( \
                 SELECT 1 FROM arrows pa \
                 WHERE pa.source_id = n.id AND pa.role = 'causal' \
                   AND pa.type = 'replies_to' AND pa.status = 'pruned' \
               ) \
             ORDER BY n.created_at, n.id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?;
        for row in rows {
            let (id, kind, content, meta_json, local_meta_json, created_at) = row?;
            let board = doc_board_from_meta(&meta_json, &local_meta_json);
            if board == "burst" {
                continue;
            }
            if let Ok(meta_val) = serde_json::from_str::<Value>(&meta_json) {
                if meta_val.get("external_source").is_some()
                    || meta_val
                        .get("settled_from")
                        .and_then(|sf| sf.get("quoted"))
                        .and_then(Value::as_bool)
                        == Some(true)
                {
                    continue;
                }
            }
            if scope == "document" && id != scope_ref {
                continue;
            }
            if scope == "project" && board != scope_ref {
                continue;
            }
            readable_docs.insert(id, (kind, content, meta_json, local_meta_json, created_at));
        }
    }

    let mut docs_with_live: BTreeSet<String> = BTreeSet::new();
    let mut documents: Vec<TasteDocument> = Vec::new();

    {
        let mut stmt = conn.prepare(
            "SELECT doc_id, block_id, kind, content, updated_at \
             FROM live_projections ORDER BY doc_id, ordinal, block_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        for row in rows {
            let (doc_id, block_id, kind, content, updated_at) = row?;
            let Some((_, _, _, local_meta_json, _)) = readable_docs.get(&doc_id) else {
                continue;
            };
            docs_with_live.insert(doc_id.clone());
            let agent_blocks = read_agent_block_set(local_meta_json);
            let quoted_blocks =
                super::protocol::read_quoted_blocks_from_local_meta(local_meta_json);
            if agent_blocks.contains(&block_id)
                || quoted_blocks.contains(&block_id)
                || content.trim().is_empty()
            {
                continue;
            }
            let authored_text = super::protocol::strip_markdown_blockquotes(&content);
            if authored_text.trim().is_empty() {
                continue;
            }
            let mapped_kind = if kind == "heading" {
                "heading"
            } else {
                "paragraph"
            };
            documents.push(TasteDocument {
                post_id: doc_id,
                node_id: block_id,
                tx_id: updated_at,
                kind: mapped_kind.to_owned(),
                text: authored_text,
                attribution_json: "[]".to_owned(),
            });
        }
    }

    for (id, (kind, content, meta_json, local_meta_json, created_at)) in &readable_docs {
        if docs_with_live.contains(id) || content.trim().is_empty() {
            continue;
        }
        // Skip child blocks of a parent doc that already contributed live projections.
        if let Ok(val) = serde_json::from_str::<Value>(meta_json) {
            if let Some(parent_doc) = val
                .get("settled_from")
                .and_then(|s| s.get("doc_id"))
                .and_then(Value::as_str)
            {
                if docs_with_live.contains(parent_doc) {
                    continue;
                }
            }
        }
        let board = doc_board_from_meta(meta_json, local_meta_json);
        if scope == "global" && board == "dsh" && kind == "turn_user" && content.len() < 24 {
            continue;
        }
        let authored_text = super::protocol::strip_markdown_blockquotes(content);
        if authored_text.trim().is_empty() {
            continue;
        }
        documents.push(TasteDocument {
            post_id: id.clone(),
            node_id: "root".to_owned(),
            tx_id: *created_at,
            kind: "paragraph".to_owned(),
            text: authored_text,
            attribution_json: "[]".to_owned(),
        });
    }

    let mut rules: Vec<TasteRule> = Vec::new();
    if table_exists(conn, "taste_rules")? {
        let (root_pubkey, _) = root_seed(conn)?;
        let mut stmt = conn.prepare(
            "SELECT rule_id, scope, scope_ref, polarity, instruction, active, created_at, updated_at \
             FROM taste_rules WHERE active = 1 ORDER BY scope, scope_ref, rule_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(TasteRule {
                rule_id: row.get(0)?,
                author_pubkey: root_pubkey.clone(),
                scope: row.get(1)?,
                scope_ref: row.get(2)?,
                polarity: row.get(3)?,
                instruction: row.get(4)?,
                active: row.get::<_, i64>(5)? != 0,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
            })
        })?;
        for row in rows {
            let rule = row?;
            let applies = rule.scope == "global"
                || (rule.scope == scope && rule.scope_ref == scope_ref)
                || (scope == "global"
                    && (rule.scope != "document" || readable_docs.contains_key(&rule.scope_ref)));
            if applies {
                rules.push(rule);
            }
        }
    }

    let all_readable_ids: BTreeSet<String> = {
        let mut stmt = conn.prepare(
            "SELECT node_id FROM node_effective_visibility WHERE effective_visibility <> 'vault_only'",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    let mut evidence: Vec<TasteEvidence> = Vec::new();
    if table_exists(conn, "taste_evidence")? {
        let mut stmt = conn.prepare(
            "SELECT evidence_id, kind, polarity, scope, scope_ref, subject, detail_json, \
                    post_id, node_id, tx_id, origin, observed_at \
             FROM taste_evidence ORDER BY observed_at, evidence_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(TasteEvidence {
                evidence_id: row.get(0)?,
                kind: row.get(1)?,
                polarity: row.get(2)?,
                scope: row.get(3)?,
                scope_ref: row.get(4)?,
                subject: row.get(5)?,
                detail_json: row.get(6)?,
                post_id: row.get(7)?,
                node_id: row.get(8)?,
                tx_id: row.get(9)?,
                origin: row.get(10)?,
                observed_at: row.get(11)?,
            })
        })?;
        for row in rows {
            let ev = row?;
            if let Some(ref pid) = ev.post_id {
                if !all_readable_ids.contains(pid) {
                    continue;
                }
            }
            if ev.scope == "document" && !all_readable_ids.contains(&ev.scope_ref) {
                continue;
            }
            if scope == "document"
                && ev.scope == "document"
                && ev.scope_ref != scope_ref
                && ev.post_id.as_deref() != Some(scope_ref)
            {
                continue;
            }
            evidence.push(ev);
        }
    }

    // Fold readable `dpo_pairs` preference contrasts into the deterministic evidence ledger view.
    if table_exists(conn, "dpo_pairs")? {
        let mut stmt = conn.prepare(
            "SELECT id, meme_or_node_id, prompt_context, signal_source, created_at \
             FROM dpo_pairs ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        for row in rows {
            let (dpo_id, target_id, prompt_context, signal_source, created_at) = row?;
            if !all_readable_ids.contains(&target_id) {
                continue;
            }
            if scope == "document" && target_id != scope_ref {
                continue;
            }
            let (kind, polarity, origin) = match signal_source.as_str() {
                "ai_rejection" => ("rejection", "negative", "ai"),
                "human_edit_of_ai" => ("revision", "positive", "human"),
                "branch_prune" => ("revision", "negative", "human"),
                _ => ("revision", "positive", "human"),
            };
            evidence.push(TasteEvidence {
                evidence_id: format!("dpo:{dpo_id}"),
                kind: kind.to_owned(),
                polarity: polarity.to_owned(),
                scope: "global".to_owned(),
                scope_ref: String::new(),
                subject: signal_source,
                detail_json: json!({ "prompt_context": prompt_context }).to_string(),
                post_id: Some(target_id),
                node_id: Some("root".to_owned()),
                tx_id: Some(created_at.max(1)),
                origin: origin.to_owned(),
                observed_at: created_at,
            });
        }
    }

    Ok((documents, rules, evidence))
}

fn load_latest_taste_snapshot(
    conn: &Connection,
    scope: &str,
    scope_ref: &str,
) -> Result<Option<TasteSnapshot>, StoreError> {
    if !table_exists(conn, "taste_snapshots")? {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            "SELECT snapshot_id, scope, scope_ref, schema, algorithm_version, \
                    corpus_watermark, profile_json, created_at \
             FROM taste_snapshots \
             WHERE scope = ?1 AND scope_ref = ?2 \
             ORDER BY created_at DESC, snapshot_id LIMIT 1",
            params![scope, scope_ref],
            |row| {
                Ok(TasteSnapshot {
                    snapshot_id: row.get(0)?,
                    scope: row.get(1)?,
                    scope_ref: row.get(2)?,
                    schema: row.get(3)?,
                    algorithm_version: row.get(4)?,
                    corpus_watermark: row.get(5)?,
                    profile_json: row.get(6)?,
                    created_at: row.get(7)?,
                })
            },
        )
        .optional()?)
}

fn snapshot_to_out(snapshot: &TasteSnapshot) -> TasteSnapshotOut {
    let profile = serde_json::from_str::<Value>(&snapshot.profile_json)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    TasteSnapshotOut {
        snapshot_id: snapshot.snapshot_id.clone(),
        scope: snapshot.scope.clone(),
        scope_ref: snapshot.scope_ref.clone(),
        schema: snapshot.schema.clone(),
        algorithm_version: snapshot.algorithm_version.clone(),
        corpus_watermark: snapshot.corpus_watermark.clone(),
        created_at: snapshot.created_at,
        profile,
    }
}

fn v8_taste_corpus_watermark(
    documents: &[TasteDocument],
    rules: &[TasteRule],
    evidence: &[TasteEvidence],
) -> String {
    let docs_watermark = corpus_watermark(documents);
    let mut sorted_rules: Vec<(&str, &str, &str, bool, &str, &str)> = rules
        .iter()
        .map(|r| {
            (
                r.rule_id.as_str(),
                r.scope.as_str(),
                r.scope_ref.as_str(),
                r.active,
                r.polarity.as_str(),
                r.instruction.as_str(),
            )
        })
        .collect();
    sorted_rules.sort_unstable();

    let mut sorted_evidence: Vec<(&str, &str, &str, Option<&str>)> = evidence
        .iter()
        .map(|e| {
            (
                e.evidence_id.as_str(),
                e.kind.as_str(),
                e.polarity.as_str(),
                e.post_id.as_deref(),
            )
        })
        .collect();
    sorted_evidence.sort_unstable();

    let payload = json!({
        "docs": docs_watermark,
        "rules": sorted_rules,
        "evidence": sorted_evidence,
    });
    let bytes = serde_json::to_vec(&payload).expect("taste watermark payload is serializable");
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn reason_as_str(reason: ReanalysisReason) -> &'static str {
    match reason {
        ReanalysisReason::NoSnapshot => "no_snapshot",
        ReanalysisReason::Manual => "manual",
        ReanalysisReason::AlgorithmChanged => "algorithm_changed",
        ReanalysisReason::CorpusChanged => "corpus_changed",
        ReanalysisReason::MaxAge => "max_age",
    }
}

// ---- Active Mode Session State ------------------------------------------------------------

#[derive(Clone, Debug)]
struct PendingV8Claim {
    claim: ActiveClaim,
    model: Option<String>,
    comment_only: bool,
}

struct V8ActiveInner {
    runner: ActiveModeRunner,
    pending: BTreeMap<String, PendingV8Claim>,
    hydrated: bool,
}

/// Thread-safe in-memory G1–G4 Active Mode session state attached to a `v8::Vault`.
pub struct V8ActiveSession {
    inner: Mutex<V8ActiveInner>,
}

impl Default for V8ActiveSession {
    fn default() -> Self {
        Self::new()
    }
}

impl V8ActiveSession {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(V8ActiveInner {
                runner: ActiveModeRunner::new(ActiveProfile::Summoned),
                pending: BTreeMap::new(),
                hydrated: false,
            }),
        }
    }
}

fn active_outcome_json(outcome: &RunOutcome) -> Value {
    match outcome {
        RunOutcome::NoCandidate => json!({"outcome": "no_candidate"}),
        RunOutcome::InFlight => json!({"outcome": "in_flight"}),
        RunOutcome::AlreadyClaimed { recipe } => {
            json!({"outcome": "already_claimed", "recipe": recipe.as_str()})
        }
        RunOutcome::Muted => json!({"outcome": "muted"}),
        RunOutcome::OverBudget => json!({"outcome": "over_budget"}),
        RunOutcome::Cooldown => json!({"outcome": "cooldown"}),
        RunOutcome::GateNoOp { recipe, reason } => {
            json!({"outcome": "gate_no_op", "recipe": recipe.as_str(), "reason": reason})
        }
        RunOutcome::GateFailed { recipe, reason } => {
            json!({"outcome": "gate_failed", "recipe": recipe.as_str(), "reason": reason})
        }
        RunOutcome::GateRejected { recipe, reason } => {
            json!({"outcome": "gate_rejected", "recipe": recipe.as_str(), "reason": reason})
        }
        RunOutcome::StaleTx { recipe } => {
            json!({"outcome": "stale_tx", "recipe": recipe.as_str()})
        }
        RunOutcome::DraftNoOp { recipe, reason } => {
            json!({"outcome": "draft_no_op", "recipe": recipe.as_str(), "reason": reason})
        }
        RunOutcome::DraftFailed { recipe, reason } => {
            json!({"outcome": "draft_failed", "recipe": recipe.as_str(), "reason": reason})
        }
        RunOutcome::DraftRejected { recipe, reason } => {
            json!({"outcome": "draft_rejected", "recipe": recipe.as_str(), "reason": reason})
        }
        RunOutcome::Proposed { recipe, card_id } => {
            json!({"outcome": "proposed", "recipe": recipe.as_str(), "card_id": card_id})
        }
    }
}

fn active_claim_json(
    claim: &ActiveClaim,
    model: Option<&str>,
    comment_only: bool,
    dpo_hints: &[super::posture::ModelDpoHint],
) -> Value {
    let allowed_card_kinds = if comment_only {
        vec!["comment"]
    } else {
        vec!["comment", "inline_edit"]
    };
    let mut obj = json!({
        "post_id": claim.post_id,
        "node_id": claim.node_id,
        "burst_id": claim.burst_id,
        "tx_id": claim.tx_id,
        "recipe": claim.recipe.as_str(),
        "profile": claim.profile.as_str(),
        "target_text": claim.target_text,
        "allowed_lineage_ids": claim.allowed_lineage_ids.iter().collect::<Vec<_>>(),
        "allowed_burst_ids": claim.allowed_burst_ids.iter().collect::<Vec<_>>(),
        "allowed_card_kinds": allowed_card_kinds,
        "comment_only": comment_only,
        "dpo_hints": dpo_hints,
    });
    if let (Some(m), Some(map)) = (model, obj.as_object_mut()) {
        map.insert("model".into(), Value::String(m.to_owned()));
    }
    obj
}

fn card_draft_json(draft: &CardDraft) -> Value {
    let diff = draft
        .diff
        .as_ref()
        .map(|diff| json!({"from": diff.from, "to": diff.to}));
    json!({
        "kind": draft.kind.as_str(),
        "target_node_id": draft.target_node_id,
        "body": draft.body,
        "diff": diff,
        "rationale": draft.rationale,
        "evidence": {
            "lineage_ids": draft.lineage_ids,
            "burst_ids": draft.burst_ids,
        }
    })
}

#[derive(Clone, Debug)]
struct StoredV8Burst {
    row_burst_id: i64,
    stable_seq: i64,
    block_id: String,
    snapshot_json: String,
    created_at: i64,
}

fn map_gloss_kind_to_lineage_kind(raw: &str) -> LineageKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tone_shift" => LineageKind::ToneShift,
        "abandoned_branch" | "undo_fork" => LineageKind::AbandonedBranch,
        "ai_rejection" => LineageKind::AiRejection,
        "structural_cut" | "cut" | "big_delete" => LineageKind::StructuralCut,
        _ => LineageKind::Refinement,
    }
}

fn ensure_doc_readable_in_conn(conn: &Connection, doc_id: &str) -> Result<String, StoreError> {
    let row: Option<(String, String, String)> = conn
        .query_row(
            "SELECT ev.effective_visibility, n.meta_json, n.local_meta_json \
             FROM nodes n JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.id = ?1",
            params![doc_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((eff_vis, meta_json, local_meta_json)) = row else {
        return Err(StoreError::PostNotFound(doc_id.to_owned()));
    };
    if eff_vis == "vault_only" {
        return Err(StoreError::PostNotFound(doc_id.to_owned()));
    }
    for raw in [&meta_json, &local_meta_json] {
        if serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|v| v.get("ui_state").and_then(Value::as_str).map(str::to_owned))
            .as_deref()
            == Some("pruned")
        {
            return Err(StoreError::PostNotFound(doc_id.to_owned()));
        }
    }
    Ok(doc_board_from_meta(&meta_json, &local_meta_json))
}

fn load_v8_active_target(
    conn: &Connection,
    doc_id: &str,
    block_id: &str,
) -> Result<(i64, Option<String>), StoreError> {
    ensure_doc_readable_in_conn(conn, doc_id)?;
    let row: Option<(String, i64)> = conn
        .query_row(
            "SELECT content, updated_at FROM live_projections WHERE doc_id = ?1 AND block_id = ?2",
            params![doc_id, block_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match row {
        Some((content, updated_at)) => Ok((updated_at.max(1), Some(content))),
        None => Ok((0, None)),
    }
}

fn build_v8_recipe_context(
    conn: &Connection,
    doc_id: &str,
    requested_burst_id: Option<i64>,
    requested_block_id: Option<&str>,
    now_wall_ms: i64,
) -> Result<RecipeContext, StoreError> {
    let board = ensure_doc_readable_in_conn(conn, doc_id)?;

    let live_blocks: Vec<(String, String, i64)> = {
        let mut stmt = conn.prepare(
            "SELECT block_id, content, updated_at FROM live_projections \
             WHERE doc_id = ?1 ORDER BY ordinal, block_id",
        )?;
        let rows = stmt.query_map(params![doc_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    let bursts: Vec<StoredV8Burst> = {
        let mut stmt = conn.prepare(
            "SELECT burst_id, block_id, snapshot_json, created_at \
             FROM v8_bursts WHERE doc_id = ?1 ORDER BY t_start_hw_us, burst_id",
        )?;
        let rows = stmt.query_map(params![doc_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        let raw_list: Vec<(i64, String, String, i64)> = rows.collect::<rusqlite::Result<_>>()?;
        raw_list
            .into_iter()
            .enumerate()
            .map(
                |(idx, (row_burst_id, block_id, snapshot_json, created_at))| StoredV8Burst {
                    row_burst_id,
                    stable_seq: (idx + 1) as i64,
                    block_id,
                    snapshot_json,
                    created_at,
                },
            )
            .collect()
    };

    let target_burst = if let Some(req_id) = requested_burst_id {
        bursts
            .iter()
            .find(|b| b.stable_seq == req_id)
            .or_else(|| bursts.iter().find(|b| b.row_burst_id == req_id))
            .cloned()
            .ok_or_else(|| {
                StoreError::PostNotFound(format!("burst {req_id} not found on document {doc_id}"))
            })?
    } else if let Some(req_blk) = requested_block_id {
        bursts
            .iter()
            .rev()
            .find(|b| b.block_id == req_blk)
            .or_else(|| bursts.last())
            .cloned()
            .ok_or_else(|| {
                StoreError::PostNotFound(format!("no bursts found on document {doc_id}"))
            })?
    } else {
        bursts.last().cloned().ok_or_else(|| {
            StoreError::PostNotFound(format!("no bursts found on document {doc_id}"))
        })?
    };

    let mut snap_val: Value = serde_json::from_str(&target_burst.snapshot_json)
        .map_err(|err| StoreError::Internal(format!("stored v8 burst snapshot invalid: {err}")))?;
    if let Some(obj) = snap_val.as_object_mut() {
        obj.remove("text");
        obj.insert("burst_id".into(), json!(target_burst.stable_seq));
    }
    let mut snapshot: DiffSnapshot = serde_json::from_value(snap_val)
        .map_err(|err| StoreError::Internal(format!("decode DiffSnapshot: {err}")))?;
    snapshot.burst_id = Some(target_burst.stable_seq);

    let effective_block_id = requested_block_id
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            if !target_burst.block_id.is_empty() {
                Some(target_burst.block_id.clone())
            } else {
                live_blocks.first().map(|(bid, _, _)| bid.clone())
            }
        })
        .unwrap_or_else(|| "b1".to_owned());

    let matched_block = live_blocks
        .iter()
        .find(|(bid, _, _)| bid == &effective_block_id)
        .or_else(|| live_blocks.first());
    let current_text = matched_block.map(|(_, content, _)| content.clone());
    let current_tx_id = matched_block
        .map(|(_, _, updated_at)| (*updated_at).max(1))
        .unwrap_or(1);

    // Build `LineageNode` evidence from `v8` `trace_gloss` nodes and high-friction/cut `l2_burst` nodes.
    let mut lineage: Vec<LineageNode> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT n.id, n.content, n.meta_json, n.created_at \
             FROM nodes n JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.parent_id = ?1 AND n.kind = 'trace_gloss' \
               AND ev.effective_visibility <> 'vault_only' \
             ORDER BY n.created_at, n.id",
        )?;
        let rows = stmt.query_map(params![doc_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (id, summary, meta_json, created_at) = row?;
            let meta: Value = serde_json::from_str(&meta_json).unwrap_or_else(|_| json!({}));
            let gloss_kind = meta
                .get("gloss_kind")
                .and_then(Value::as_str)
                .unwrap_or("refinement");
            let blk = meta
                .get("block_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&effective_block_id)
                .to_owned();
            let bid = meta
                .get("burst_id")
                .and_then(Value::as_i64)
                .unwrap_or(target_burst.stable_seq);
            lineage.push(LineageNode {
                lineage_id: id,
                post_id: doc_id.to_owned(),
                node_id: blk,
                burst_id: bid,
                tx_id: current_tx_id,
                kind: map_gloss_kind_to_lineage_kind(gloss_kind),
                before_text: String::new(),
                after_text: String::new(),
                summary,
                detail_json: meta_json,
                created_at,
            });
        }
    }

    // Synthesize lineage evidence from high-friction/undo/cut `l2_burst` snapshot nodes on this doc.
    {
        let mut stmt = conn.prepare(
            "SELECT n.id, n.content, n.meta_json, n.created_at \
             FROM nodes n JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.parent_id = ?1 AND n.kind = 'snapshot' \
               AND json_extract(n.meta_json, '$.snapshot_role') = 'l2_burst' \
               AND ev.effective_visibility <> 'vault_only' \
             ORDER BY CAST(json_extract(n.meta_json, '$.burst.burst_ord') AS INTEGER), n.created_at, n.id",
        )?;
        let rows = stmt.query_map(params![doc_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (id, content, meta_json, created_at) = row?;
            let meta: Value = serde_json::from_str(&meta_json).unwrap_or_else(|_| json!({}));
            let Some(bobj) = meta.get("burst").and_then(Value::as_object) else {
                continue;
            };
            let high_friction = bobj
                .get("high_friction")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let undo_count = bobj.get("undo_count").and_then(Value::as_u64).unwrap_or(0);
            let posture = bobj.get("posture").and_then(Value::as_str).unwrap_or("");
            if !high_friction && undo_count == 0 && posture != "cut" && posture != "revision" {
                continue;
            }
            let ord = bobj.get("burst_ord").and_then(Value::as_i64).unwrap_or(0);
            let blk = bobj
                .get("block_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&effective_block_id)
                .to_owned();
            let kind = if undo_count > 0 {
                LineageKind::AbandonedBranch
            } else if posture == "cut" {
                LineageKind::StructuralCut
            } else {
                LineageKind::Refinement
            };
            let deleted_text = bobj
                .get("deleted_text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let inserted_text = bobj
                .get("inserted_text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            lineage.push(LineageNode {
                lineage_id: id,
                post_id: doc_id.to_owned(),
                node_id: blk,
                burst_id: ord + 1,
                tx_id: current_tx_id,
                kind,
                before_text: deleted_text,
                after_text: inserted_text,
                summary: content,
                detail_json: meta_json,
                created_at,
            });
        }
    }

    let mut context = RecipeContext::new(doc_id, &effective_block_id, &snapshot);
    context.current_text = current_text;
    context.current_tx_id = current_tx_id;
    context.lineage = lineage;
    context.now_ms = now_wall_ms;
    let elapsed_ms = now_wall_ms.saturating_sub(target_burst.created_at).max(0) as u64;
    context.now_hw_us = snapshot
        .t_end_hw_us
        .saturating_add(elapsed_ms.saturating_mul(1_000));
    context.is_last_burst_on_node = bursts
        .iter()
        .filter(|b| b.block_id == target_burst.block_id)
        .max_by_key(|b| b.stable_seq)
        .is_some_and(|b| b.stable_seq == target_burst.stable_seq);
    context.edited_since_burst = false;
    context.stall_at_end = live_blocks
        .last()
        .is_some_and(|(bid, _, _)| bid == &effective_block_id);
    context.profile_readable = load_latest_taste_snapshot(conn, "global", "")?.is_some()
        || (!board.is_empty() && load_latest_taste_snapshot(conn, "project", &board)?.is_some())
        || load_latest_taste_snapshot(conn, "document", doc_id)?.is_some();

    Ok(context)
}

impl Vault {
    fn hydrate_active_runner_if_needed(&self, inner: &mut V8ActiveInner) -> Result<(), StoreError> {
        if inner.hydrated {
            return Ok(());
        }
        let cards = self.list_margin_cards()?;
        for card in cards {
            let unresolved = card.status == "proposed";
            inner.runner.observe_persistent_card(
                &card.card_id,
                &card.node_id,
                card.created_at,
                unresolved,
            );
        }
        inner.hydrated = true;
        Ok(())
    }

    /// Synchronize a human resolution (`accept`, `modify`, or `dismiss`) of a `margin_card_proposals`
    /// row with the session-local `ActiveModeRunner` (updating per-document budget and post-dismissal mute).
    pub(crate) fn sync_resolved_margin_card_to_runner(&self, card_id: &str, dismissed: bool) {
        if let Ok(mut guard) = self.active.inner.lock() {
            let _ = self.hydrate_active_runner_if_needed(&mut guard);
            guard
                .runner
                .mark_persistent_card_resolved(card_id, dismissed);
        }
    }

    /// Current `v8` Active Mode profile (`summoned`, `drafting`, or `revising`).
    pub fn active_profile(&self) -> ActiveProfile {
        self.active
            .inner
            .lock()
            .map(|g| g.runner.profile())
            .unwrap_or(ActiveProfile::Summoned)
    }

    /// Switch the `v8` Active Mode profile without resetting session mute, claims, or cooldowns.
    pub fn set_active_profile(&self, profile: ActiveProfile) -> ActiveProfile {
        if let Ok(mut guard) = self.active.inner.lock() {
            guard.runner.set_profile(profile);
        }
        profile
    }

    /// Pin an explicit human style rule (`prefer` or `avoid`) in the `v8` taste ledger.
    pub fn add_taste_rule(&self, request: AddTasteRuleRequest) -> Result<TasteRuleOut, StoreError> {
        let (scope, scope_ref) =
            normalize_taste_scope(request.scope.as_deref(), request.scope_ref.as_deref())?;
        let polarity = request.polarity.trim().to_ascii_lowercase();
        if polarity != "prefer" && polarity != "avoid" {
            return Err(StoreError::InvalidInput(
                "polarity must be `prefer` or `avoid`".into(),
            ));
        }
        let instruction = request.instruction.trim().to_owned();
        if instruction.is_empty() || instruction.chars().count() > 512 {
            return Err(StoreError::InvalidInput(
                "instruction must be 1..=512 characters".into(),
            ));
        }
        let rule_id = request
            .rule_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| mint_v8_id("tr", &instruction));

        self.writer.write_value(move |tx| {
            ensure_v8_taste_tables(tx)?;
            let (root_pubkey, _) = root_seed(tx)?;
            let now = now_ms();
            tx.execute(
                "INSERT INTO taste_rules(rule_id, author_pubkey, scope, scope_ref, polarity, \
                                         instruction, active, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?7) \
                 ON CONFLICT(rule_id) DO UPDATE SET \
                   polarity = excluded.polarity, \
                   instruction = excluded.instruction, \
                   active = 1, \
                   updated_at = excluded.updated_at",
                params![
                    rule_id,
                    root_pubkey,
                    scope,
                    scope_ref,
                    polarity,
                    instruction,
                    now
                ],
            )?;
            Ok(TasteRuleOut {
                rule_id,
                scope,
                scope_ref,
                polarity,
                instruction,
                created_at: now,
            })
        })
    }

    /// Enable or disable a stored `taste_rules` row by `rule_id`.
    pub fn set_taste_rule_active(&self, rule_id: &str, active: bool) -> Result<bool, StoreError> {
        let id = rule_id.trim().to_owned();
        if id.is_empty() {
            return Err(StoreError::InvalidInput(
                "rule_id must be a non-empty string".into(),
            ));
        }
        self.writer.write_value(move |tx| {
            if !table_exists(tx, "taste_rules")? {
                return Ok(false);
            }
            ensure_v8_taste_tables(tx)?;
            let now = now_ms();
            let updated = tx.execute(
                "UPDATE taste_rules SET active = ?1, updated_at = max(created_at, ?2) WHERE rule_id = ?3",
                params![active as i64, now, id],
            )?;
            Ok(updated > 0)
        })
    }

    /// Run a policy-gated (or `manual: true`) deterministic Author Taste Profile reanalysis over
    /// visible human `v8` prose, rules, taste evidence, and `dpo_pairs`, also promoting due
    /// `publish_after` staged nodes and recurring `#meme` motifs.
    pub fn reanalyze_taste(
        &self,
        request: ReanalyzeTasteRequest,
    ) -> Result<ReanalyzeTasteOutcome, StoreError> {
        let (scope, scope_ref) =
            normalize_taste_scope(request.scope.as_deref(), request.scope_ref.as_deref())?;
        let manual = request.manual;

        self.writer.write_value(move |tx| {
            let now = now_ms();
            let _ = super::protocol::promote_due_staged_nodes_in_tx(tx, now)?;
            let _ = super::protocol::promote_recurring_motifs_in_tx(tx, now)?;

            let (documents, rules, evidence) = collect_v8_taste_corpus(tx, &scope, &scope_ref)?;
            let latest = load_latest_taste_snapshot(tx, &scope, &scope_ref)?;
            if documents.is_empty() && rules.is_empty() && evidence.is_empty() && !manual {
                return Ok(ReanalyzeTasteOutcome {
                    analyzed: false,
                    reason: "empty_corpus".to_owned(),
                    next_due_ms: None,
                    snapshot: latest.as_ref().map(snapshot_to_out),
                });
            }

            let watermark = v8_taste_corpus_watermark(&documents, &rules, &evidence);
            let decision = decide_taste_reanalysis(
                now,
                latest.as_ref(),
                &watermark,
                &ReanalysisPolicy::default(),
                manual,
            );

            match decision {
                ReanalysisDecision::NotDue { next_due_ms } => Ok(ReanalyzeTasteOutcome {
                    analyzed: false,
                    reason: "not_due".to_owned(),
                    next_due_ms,
                    snapshot: latest.as_ref().map(snapshot_to_out),
                }),
                ReanalysisDecision::Due(reason) => {
                    ensure_v8_taste_tables(tx)?;
                    // Immutable snapshot deduplication: if an identical `(scope, scope_ref, watermark, version)`
                    // row already exists, return it without inserting a duplicate.
                    if let Some(ref existing) = latest {
                        if existing.corpus_watermark == watermark
                            && existing.algorithm_version == TASTE_ALGORITHM_VERSION
                            && existing.schema == TASTE_PROFILE_SCHEMA
                        {
                            return Ok(ReanalyzeTasteOutcome {
                                analyzed: false,
                                reason: reason_as_str(reason).to_owned(),
                                next_due_ms: None,
                                snapshot: Some(snapshot_to_out(existing)),
                            });
                        }
                    }

                    let mut built: RawTasteProfile = analyze_taste(&documents, &rules, &evidence);
                    built.corpus.corpus_watermark = watermark.clone();
                    let profile_json = serde_json::to_string(&built)
                        .map_err(|err| StoreError::Internal(format!("serialize taste: {err}")))?;
                    let snapshot_id = mint_v8_id("ts", &watermark);
                    tx.execute(
                        "INSERT INTO taste_snapshots(snapshot_id, scope, scope_ref, schema, \
                                                     algorithm_version, corpus_watermark, \
                                                     profile_json, created_at) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
                         ON CONFLICT(scope, scope_ref, corpus_watermark, algorithm_version) DO NOTHING",
                        params![
                            snapshot_id,
                            scope,
                            scope_ref,
                            TASTE_PROFILE_SCHEMA,
                            TASTE_ALGORITHM_VERSION,
                            watermark,
                            profile_json,
                            now
                        ],
                    )?;
                    let saved = load_latest_taste_snapshot(tx, &scope, &scope_ref)?
                        .ok_or_else(|| StoreError::Internal("saved taste snapshot vanished".into()))?;
                    Ok(ReanalyzeTasteOutcome {
                        analyzed: true,
                        reason: reason_as_str(reason).to_owned(),
                        next_due_ms: None,
                        snapshot: Some(snapshot_to_out(&saved)),
                    })
                }
            }
        })
    }

    /// Phase 1 (automatic): evaluate G2/G3/G4 Active Mode recipes on `(doc_id, burst_id)` and
    /// return `{ claimed: true, claim_token, claim }` or `{ claimed: false, outcome }`.
    pub fn active_prepare(&self, doc_id: &str, burst_id: i64) -> Result<Value, StoreError> {
        self.active_prepare_for_model(doc_id, burst_id, None)
    }

    /// Phase 1 (automatic) with optional per-model posture policy & model-scoped `dpo_pairs` hints.
    pub fn active_prepare_for_model(
        &self,
        doc_id: &str,
        burst_id: i64,
        model: Option<&str>,
    ) -> Result<Value, StoreError> {
        let doc = doc_id.trim().to_owned();
        if doc.is_empty() {
            return Err(StoreError::InvalidInput(
                "post_id / doc_id must be a non-empty string".into(),
            ));
        }
        let norm_model = super::posture::normalize_optional_model_id(model)?;
        let session_profile = self.active_profile();
        let now = now_ms();
        let doc_for_read = doc.clone();
        let model_for_read = norm_model.clone();
        let (context, eff_policy, model_over_budget, dpo_hints) =
            self.writer.read(move |conn| {
                let ctx = build_v8_recipe_context(conn, &doc_for_read, Some(burst_id), None, now)?;
                let visible = super::mcp_tools::readable_nodes(conn)?;
                let hints = super::posture::load_model_dpo_hints_in(
                    conn,
                    model_for_read.as_deref(),
                    &visible,
                    3,
                )?;
                if let Some(ref m) = model_for_read {
                    let eff = super::posture::resolve_effective_model_policy_in(
                        conn,
                        session_profile,
                        m,
                    )?;
                    let mut over_model_budget = false;
                    if eff.max_open_cards < CARD_BUDGET
                        && table_exists(conn, "margin_card_proposals")?
                    {
                        let active_label = format!("active:{m}");
                        let mcp_label = format!("stet-mcp:{m}");
                        let open_for_model: i64 = conn.query_row(
                            "SELECT count(*) FROM margin_card_proposals mc \
                             JOIN actors a ON a.pubkey = mc.author_pubkey \
                             WHERE mc.node_id = ?1 AND mc.status = 'proposed' \
                               AND (a.display_name = ?2 OR a.display_name = ?3)",
                            params![doc_for_read, active_label, mcp_label],
                            |row| row.get(0),
                        )?;
                        if open_for_model.max(0) as usize >= eff.max_open_cards {
                            over_model_budget = true;
                        }
                    }
                    Ok((ctx, Some(eff), over_model_budget, hints))
                } else {
                    Ok((ctx, None, false, hints))
                }
            })?;

        if model_over_budget {
            return Ok(json!({
                "claimed": false,
                "outcome": active_outcome_json(&RunOutcome::OverBudget),
            }));
        }

        let current = (context.current_tx_id, context.current_text.clone());

        let mut guard = self
            .active
            .inner
            .lock()
            .map_err(|_| StoreError::Internal("active session lock poisoned".into()))?;
        self.hydrate_active_runner_if_needed(&mut guard)?;

        let limits = match eff_policy {
            Some(ref eff) => RunnerLimits {
                profile: ActiveProfile::parse(&eff.effective_profile)
                    .unwrap_or(guard.runner.profile()),
                comment_only: eff.comment_only,
                card_budget: eff.max_open_cards,
                cooldown_ms: eff.cooldown_ms,
            },
            None => RunnerLimits {
                profile: guard.runner.profile(),
                comment_only: false,
                card_budget: CARD_BUDGET,
                cooldown_ms: CARD_COOLDOWN_MS,
            },
        };

        match guard
            .runner
            .prepare_automatic_with_limits(&context, current, limits)
        {
            Ok(claim) => {
                let token = mint_v8_id("ac", &claim.post_id);
                guard.pending.insert(
                    token.clone(),
                    PendingV8Claim {
                        claim: claim.clone(),
                        model: norm_model.clone(),
                        comment_only: limits.comment_only,
                    },
                );
                Ok(json!({
                    "claimed": true,
                    "claim_token": token,
                    "claim": active_claim_json(
                        &claim,
                        norm_model.as_deref(),
                        limits.comment_only,
                        &dpo_hints,
                    ),
                }))
            }
            Err(outcome) => Ok(json!({
                "claimed": false,
                "outcome": active_outcome_json(&outcome),
            })),
        }
    }

    /// Phase 1 (manual summon): evaluate all recipes regardless of profile gating / post mute on
    /// `doc_id` (and optional `block_id` / `burst_id`).
    pub fn active_prepare_manual(
        &self,
        doc_id: &str,
        block_id: Option<&str>,
        burst_id: Option<i64>,
    ) -> Result<Value, StoreError> {
        self.active_prepare_manual_for_model(doc_id, block_id, burst_id, None)
    }

    /// Phase 1 (manual summon) with optional per-model posture policy & model-scoped `dpo_pairs` hints.
    pub fn active_prepare_manual_for_model(
        &self,
        doc_id: &str,
        block_id: Option<&str>,
        burst_id: Option<i64>,
        model: Option<&str>,
    ) -> Result<Value, StoreError> {
        let doc = doc_id.trim().to_owned();
        if doc.is_empty() {
            return Err(StoreError::InvalidInput(
                "post_id / doc_id must be a non-empty string".into(),
            ));
        }
        let norm_model = super::posture::normalize_optional_model_id(model)?;
        let session_profile = self.active_profile();
        let blk = block_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let now = now_ms();
        let doc_for_read = doc.clone();
        let model_for_read = norm_model.clone();
        let (context, eff_policy, dpo_hints) = self.writer.read(move |conn| {
            let ctx = build_v8_recipe_context(conn, &doc_for_read, burst_id, blk.as_deref(), now)?;
            let visible = super::mcp_tools::readable_nodes(conn)?;
            let hints = super::posture::load_model_dpo_hints_in(
                conn,
                model_for_read.as_deref(),
                &visible,
                3,
            )?;
            let eff = match model_for_read.as_deref() {
                Some(m) => Some(super::posture::resolve_effective_model_policy_in(
                    conn,
                    session_profile,
                    m,
                )?),
                None => None,
            };
            Ok((ctx, eff, hints))
        })?;
        let current = (context.current_tx_id, context.current_text.clone());

        let mut guard = self
            .active
            .inner
            .lock()
            .map_err(|_| StoreError::Internal("active session lock poisoned".into()))?;
        self.hydrate_active_runner_if_needed(&mut guard)?;

        let limits = match eff_policy {
            Some(ref eff) => RunnerLimits {
                profile: guard.runner.profile(),
                comment_only: eff.comment_only,
                card_budget: eff.max_open_cards,
                cooldown_ms: eff.cooldown_ms,
            },
            None => RunnerLimits {
                profile: guard.runner.profile(),
                comment_only: false,
                card_budget: CARD_BUDGET,
                cooldown_ms: CARD_COOLDOWN_MS,
            },
        };

        match guard
            .runner
            .prepare_manual_with_limits(&context, current, limits)
        {
            Ok(claim) => {
                let token = mint_v8_id("ac", &claim.post_id);
                guard.pending.insert(
                    token.clone(),
                    PendingV8Claim {
                        claim: claim.clone(),
                        model: norm_model.clone(),
                        comment_only: limits.comment_only,
                    },
                );
                Ok(json!({
                    "claimed": true,
                    "claim_token": token,
                    "claim": active_claim_json(
                        &claim,
                        norm_model.as_deref(),
                        limits.comment_only,
                        &dpo_hints,
                    ),
                }))
            }
            Err(outcome) => Ok(json!({
                "claimed": false,
                "outcome": active_outcome_json(&outcome),
            })),
        }
    }

    /// Phase 2 (G1 gate + G3 freshness check): validate the cheap gate reply before waking the
    /// stronger draft model.
    pub fn active_advance_gate(
        &self,
        claim_token: &str,
        doc_id: &str,
        reply: Result<&str, &str>,
    ) -> Result<Value, StoreError> {
        let token = claim_token.trim();
        let doc = doc_id.trim();
        if token.is_empty() || doc.is_empty() {
            return Err(StoreError::InvalidInput(
                "claim_token and post_id are required".into(),
            ));
        }
        let pending = {
            let guard = self
                .active
                .inner
                .lock()
                .map_err(|_| StoreError::Internal("active session lock poisoned".into()))?;
            match guard.pending.get(token).cloned() {
                Some(c) => c,
                None => {
                    return Ok(json!({
                        "proceed": false,
                        "outcome": {"outcome": "unknown_claim"},
                    }))
                }
            }
        };
        let claim = pending.claim;
        if claim.post_id != doc {
            return Err(StoreError::InvalidInput(
                "claim_token belongs to a different document".into(),
            ));
        }
        let post_id_owned = claim.post_id.clone();
        let node_id_owned = claim.node_id.clone();
        let current = self
            .writer
            .read(move |conn| load_v8_active_target(conn, &post_id_owned, &node_id_owned))?;

        let mut guard = self
            .active
            .inner
            .lock()
            .map_err(|_| StoreError::Internal("active session lock poisoned".into()))?;
        match guard.runner.complete_gate(&claim, reply, current) {
            Ok(card) => {
                if pending.comment_only && card.kind == CardKind::InlineEdit {
                    let _ = guard.runner.abort_claim(&claim);
                    guard.pending.remove(token);
                    return Ok(json!({
                        "proceed": false,
                        "outcome": {
                            "outcome": "gate_rejected",
                            "recipe": claim.recipe.as_str(),
                            "reason": "model policy restricts proposals to comment-only",
                        },
                    }));
                }
                Ok(json!({
                    "proceed": true,
                    "gate_card": card_draft_json(&card),
                }))
            }
            Err(outcome) => {
                if !matches!(outcome, RunOutcome::InFlight) {
                    guard.pending.remove(token);
                }
                Ok(json!({
                    "proceed": false,
                    "outcome": active_outcome_json(&outcome),
                }))
            }
        }
    }

    /// Phase 3 (draft validation + G3 freshness check + `margin_card_proposals` persistence).
    pub fn active_commit_draft(
        &self,
        claim_token: &str,
        doc_id: &str,
        reply: Result<&str, &str>,
    ) -> Result<Value, StoreError> {
        self.active_commit_draft_for_model(claim_token, doc_id, reply, None)
    }

    /// Phase 3 with optional explicit `model` override (defaults to the `model` captured on `active_prepare`).
    pub fn active_commit_draft_for_model(
        &self,
        claim_token: &str,
        doc_id: &str,
        reply: Result<&str, &str>,
        model: Option<&str>,
    ) -> Result<Value, StoreError> {
        let token = claim_token.trim();
        let doc = doc_id.trim();
        if token.is_empty() || doc.is_empty() {
            return Err(StoreError::InvalidInput(
                "claim_token and post_id are required".into(),
            ));
        }
        let override_model = super::posture::normalize_optional_model_id(model)?;
        let pending = {
            let guard = self
                .active
                .inner
                .lock()
                .map_err(|_| StoreError::Internal("active session lock poisoned".into()))?;
            match guard.pending.get(token).cloned() {
                Some(c) => c,
                None => {
                    return Ok(json!({
                        "committed": false,
                        "outcome": {"outcome": "unknown_claim"},
                    }))
                }
            }
        };
        let claim = pending.claim;
        if claim.post_id != doc {
            return Err(StoreError::InvalidInput(
                "claim_token belongs to a different document".into(),
            ));
        }
        let effective_model = override_model.or(pending.model);
        let effective_comment_only = if pending.comment_only {
            true
        } else if let Some(ref m) = effective_model {
            self.effective_model_policy(m)?.comment_only
        } else {
            false
        };

        let post_id_owned = claim.post_id.clone();
        let node_id_owned = claim.node_id.clone();
        let current = self
            .writer
            .read(move |conn| load_v8_active_target(conn, &post_id_owned, &node_id_owned))?;

        let (recipe, runner_card_id, draft) = {
            let mut guard = self
                .active
                .inner
                .lock()
                .map_err(|_| StoreError::Internal("active session lock poisoned".into()))?;
            guard.pending.remove(token);
            let outcome = guard.runner.complete_draft(&claim, reply, current);
            let (recipe, card_id) = match outcome {
                RunOutcome::Proposed { recipe, card_id } => (recipe, card_id),
                other => {
                    return Ok(json!({
                        "committed": false,
                        "outcome": active_outcome_json(&other),
                    }))
                }
            };
            let draft = guard.runner.card_draft(card_id).cloned().ok_or_else(|| {
                StoreError::Internal("runner proposed a card without a readable draft".into())
            })?;
            if effective_comment_only && draft.kind == CardKind::InlineEdit {
                guard.runner.resolve_card(card_id);
                return Ok(json!({
                    "committed": false,
                    "outcome": {
                        "outcome": "draft_rejected",
                        "recipe": recipe.as_str(),
                        "reason": "model policy restricts proposals to comment-only",
                    },
                }));
            }
            (recipe, card_id, draft)
        };

        let (action, proposal_body, rationale) = match draft.kind {
            CardKind::InlineEdit => {
                let replacement = draft
                    .diff
                    .as_ref()
                    .map(|d| d.to.clone())
                    .unwrap_or_else(|| draft.body.clone());
                let combined_rationale = format!(
                    "[{}] {} — {}",
                    recipe.as_str(),
                    draft.body.trim(),
                    draft.rationale.trim()
                );
                (
                    MarginCardAction::InlineEdit,
                    replacement,
                    combined_rationale,
                )
            }
            CardKind::Comment => {
                let combined_rationale =
                    format!("[{}] {}", recipe.as_str(), draft.rationale.trim());
                (
                    MarginCardAction::Comment,
                    draft.body.clone(),
                    combined_rationale,
                )
            }
        };

        let actor_prefix = if effective_model.is_some() {
            "active"
        } else {
            "stet-mcp"
        };
        let proposal_res = self.propose_margin_card_for_model(
            NewMarginCardProposal {
                node_id: claim.post_id.clone(),
                target_block_id: claim.node_id.clone(),
                anchor_tx_id: claim.tx_id,
                action,
                rationale,
                body: proposal_body,
            },
            actor_prefix,
            effective_model.as_deref(),
        );

        match proposal_res {
            Ok(outcome) => {
                if let Ok(mut guard) = self.active.inner.lock() {
                    guard
                        .runner
                        .link_persistent_card(runner_card_id, &outcome.card.card_id);
                }
                Ok(json!({
                    "committed": true,
                    "recipe": recipe.as_str(),
                    "idempotent_replay": outcome.idempotent_replay,
                    "card": outcome.card,
                }))
            }
            Err(McpToolError::StaleAnchor { .. }) => {
                if let Ok(mut guard) = self.active.inner.lock() {
                    guard.runner.resolve_card(runner_card_id);
                }
                Ok(json!({
                    "committed": false,
                    "outcome": {"outcome": "stale_tx", "recipe": recipe.as_str()},
                }))
            }
            Err(McpToolError::OverBudget { .. }) => {
                if let Ok(mut guard) = self.active.inner.lock() {
                    guard.runner.resolve_card(runner_card_id);
                }
                Ok(json!({
                    "committed": false,
                    "outcome": {"outcome": "over_budget"},
                }))
            }
            Err(McpToolError::Store(err)) => Err(err),
            Err(other) => Err(StoreError::Internal(other.to_string())),
        }
    }

    /// Abort an in-flight Active Mode claim idempotently (`activeAbort`).
    pub fn active_abort(&self, claim_token: &str, doc_id: &str) -> Result<Value, StoreError> {
        let token = claim_token.trim();
        let doc = doc_id.trim();
        if token.is_empty() || doc.is_empty() {
            return Err(StoreError::InvalidInput(
                "claim_token and post_id are required".into(),
            ));
        }
        let mut guard = self
            .active
            .inner
            .lock()
            .map_err(|_| StoreError::Internal("active session lock poisoned".into()))?;
        let Some(pending) = guard.pending.get(token).cloned() else {
            return Ok(json!({"aborted": false}));
        };
        if pending.claim.post_id != doc {
            return Err(StoreError::InvalidInput(
                "claim_token belongs to a different document".into(),
            ));
        }
        guard.pending.remove(token);
        Ok(json!({"aborted": guard.runner.abort_claim(&pending.claim)}))
    }
}
