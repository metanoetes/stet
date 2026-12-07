//! Taste profile persistence (`0004_taste.sql`): the SQL half of `core::taste`.
//!
//! Plain SQL over a `Connection` / `Transaction`, like `store::lineage`. Reads run on `query_only` readers; every
//! write is one short transaction on the writer thread. There is **no `DELETE` anywhere in this file** (a test
//! reads the source and holds it to that): a reset is an upserted timestamp, a mute is a `state`, a retired rule is
//! a `retired_ms`, a scope change is an `UPDATE` of `docs.taste_scope`.
//!
//! Nothing here reads or writes `l1_events`, `l2_bursts`, `l3_lineage`, `am_changes` or `nodes`.

use std::collections::BTreeSet;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::Serialize;

use super::{changes, Result, StoreError};
use crate::core::taste::{
    self, DocScope, EffectiveProfile, Evidence, NewRule, ResetPlan, RetirePlan, Rule, Scope, StatePlan, TasteSettings,
    Trait, TraitState,
};

fn unknown(what: &'static str, value: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, format!("{what} {value:?} is not a known value").into())
}

// ------------------------------------------------------------------------------------------------
// reads

/// A document's scope and the two watermarks. A document with no row (nothing written for it yet) reads as
/// `global`, never reset: exactly what the `DEFAULT` would have given it.
pub fn load_settings(conn: &Connection, doc_id: &str) -> Result<TasteSettings> {
    let scope: Option<String> =
        conn.query_row("SELECT taste_scope FROM docs WHERE doc_id = ?1", [doc_id], |r| r.get(0)).optional()?;
    let doc_scope = match scope {
        None => DocScope::Global,
        Some(s) => DocScope::from_sql(&s).ok_or_else(|| unknown("docs.taste_scope", &s))?,
    };
    let global: Option<i64> = conn
        .query_row("SELECT reset_at_ms FROM taste_settings WHERE scope = 'global'", [], |r| r.get(0))
        .optional()?
        .flatten();
    let doc: Option<i64> = conn
        .query_row("SELECT reset_at_ms FROM taste_settings WHERE scope = 'document' AND doc_id = ?1", [doc_id], |r| r.get(0))
        .optional()?
        .flatten();
    Ok(TasteSettings { doc_id: Some(doc_id.to_owned()), doc_scope, global_reset_at_ms: global, doc_reset_at_ms: doc })
}

const TRAIT_COLUMNS: &str =
    "trait_id, scope, doc_id, statement, evidence_json, observed_from_tx, observed_ms, weight, state, state_ms, model_id";

fn row_to_trait(r: &rusqlite::Row<'_>) -> rusqlite::Result<Trait> {
    let scope: String = r.get(1)?;
    let state: String = r.get(8)?;
    Ok(Trait {
        trait_id: r.get(0)?,
        scope: Scope::from_sql(&scope).ok_or_else(|| unknown("taste_traits.scope", &scope))?,
        doc_id: r.get(2)?,
        statement: r.get(3)?,
        evidence_json: r.get(4)?,
        observed_from_tx: r.get(5)?,
        observed_ms: r.get(6)?,
        weight: r.get(7)?,
        state: TraitState::from_sql(&state).ok_or_else(|| unknown("taste_traits.state", &state))?,
        state_ms: r.get(9)?,
        model_id: r.get(10)?,
    })
}

/// Every global trait plus this document's, in every state and on either side of any watermark. Which of them are
/// in force is `core::taste::synthesize`'s call, not SQL's.
pub fn load_traits(conn: &Connection, doc_id: &str) -> Result<Vec<Trait>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {TRAIT_COLUMNS} FROM taste_traits WHERE scope = 'global' OR doc_id = ?1 ORDER BY trait_id"
    ))?;
    let rows = stmt.query_map([doc_id], row_to_trait)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// One trait by id, wherever it belongs. Used so a request naming another document's trait is refused as
/// "different scope" (what it is) rather than "no such trait" (what `load_traits` would make it look like).
pub fn load_trait(conn: &Connection, trait_id: i64) -> Result<Option<Trait>> {
    Ok(conn
        .query_row(&format!("SELECT {TRAIT_COLUMNS} FROM taste_traits WHERE trait_id = ?1"), [trait_id], row_to_trait)
        .optional()?)
}

const RULE_COLUMNS: &str = "rule_id, scope, doc_id, rule_text, priority, created_ms, retired_ms";

fn row_to_rule(r: &rusqlite::Row<'_>) -> rusqlite::Result<Rule> {
    let scope: String = r.get(1)?;
    Ok(Rule {
        rule_id: r.get(0)?,
        scope: Scope::from_sql(&scope).ok_or_else(|| unknown("author_rules.scope", &scope))?,
        doc_id: r.get(2)?,
        rule_text: r.get(3)?,
        priority: r.get(4)?,
        created_ms: r.get(5)?,
        retired_ms: r.get(6)?,
    })
}

/// Every global rule plus this document's, retired ones included.
pub fn load_rules(conn: &Connection, doc_id: &str) -> Result<Vec<Rule>> {
    let mut stmt = conn
        .prepare(&format!("SELECT {RULE_COLUMNS} FROM author_rules WHERE scope = 'global' OR doc_id = ?1 ORDER BY rule_id"))?;
    let rows = stmt.query_map([doc_id], row_to_rule)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn load_rule(conn: &Connection, rule_id: i64) -> Result<Option<Rule>> {
    Ok(conn
        .query_row(&format!("SELECT {RULE_COLUMNS} FROM author_rules WHERE rule_id = ?1"), [rule_id], row_to_rule)
        .optional()?)
}

/// The statements Layer 3 must not re-derive for `doc_id` (`taste-profile.md` §2: muted traits are "sent to Layer 3
/// as a negative constraint"). A mute is a standing refusal: it is reported whatever any watermark says.
pub fn muted_statements(conn: &Connection, doc_id: &str) -> Result<Vec<String>> {
    let s = load_settings(conn, doc_id)?;
    let traits = load_traits(conn, doc_id)?;
    Ok(taste::synthesize(&s, &traits, &[], 0).negative.into_iter().map(|n| n.statement).collect())
}

// ------------------------------------------------------------------------------------------------
// writes (each takes the transaction of one writer job)

/// Apply a state transition. Exactly one row must change.
pub fn apply_state(tx: &Transaction<'_>, plan: &StatePlan) -> Result<()> {
    let n = tx.execute(
        "UPDATE taste_traits SET state = ?2, state_ms = ?3 WHERE trait_id = ?1",
        params![plan.trait_id, plan.state.as_str(), plan.state_ms],
    )?;
    if n != 1 {
        return Err(StoreError::Integrity(format!("taste_traits state update touched {n} rows")));
    }
    Ok(())
}

pub fn insert_rule(tx: &Transaction<'_>, rule: &NewRule) -> Result<i64> {
    Ok(tx.query_row(
        "INSERT INTO author_rules (scope, doc_id, rule_text, priority, created_ms) VALUES (?1, ?2, ?3, ?4, ?5) RETURNING rule_id",
        params![rule.scope.as_str(), rule.doc_id, rule.text, rule.priority, rule.created_ms],
        |r| r.get(0),
    )?)
}

/// Soft retire. The row stays; only the first retirement time is ever written.
pub fn apply_retire(tx: &Transaction<'_>, plan: &RetirePlan) -> Result<()> {
    tx.execute("UPDATE author_rules SET retired_ms = ?2 WHERE rule_id = ?1 AND retired_ms IS NULL", params![plan.rule_id, plan.retired_ms])?;
    Ok(())
}

/// Write a reset's watermark. `max` against whatever is there: a clock that stepped backwards must not quietly
/// un-reset the profile. A document reset also creates the `docs` row if the document has not been written yet
/// (`taste_settings.doc_id` is a foreign key) and mirrors the instant into `docs.taste_reset_at`.
pub fn apply_reset(tx: &Transaction<'_>, plan: &ResetPlan, now_ms: i64) -> Result<()> {    if let Some(doc) = &plan.mirror_to_docs {
        changes::ensure_doc(tx, doc, now_ms)?;
        tx.execute(
            "UPDATE docs SET taste_reset_at = MAX(COALESCE(taste_reset_at, ?1), ?1) WHERE doc_id = ?2",
            params![plan.reset_at_ms, doc],
        )?;
    }
    let changed = tx.execute(
        "UPDATE taste_settings SET reset_at_ms = MAX(COALESCE(reset_at_ms, ?1), ?1), updated_ms = ?2
          WHERE scope = ?3 AND doc_id IS ?4",
        params![plan.reset_at_ms, now_ms, plan.settings_scope.as_str(), plan.settings_doc_id],
    )?;
    if changed == 0 {
        tx.execute(
            "INSERT INTO taste_settings (scope, doc_id, reset_at_ms, updated_ms) VALUES (?1, ?2, ?3, ?4)",
            params![plan.settings_scope.as_str(), plan.settings_doc_id, plan.reset_at_ms, now_ms],
        )?;
    }
    Ok(())
}

/// Set `docs.taste_scope`, creating the `docs` row first if the document has no change yet ("settable before the
/// first keystroke", §4). `ensure_doc` is `INSERT OR IGNORE`, so the first real change later keeps the scope.
pub fn set_doc_scope(tx: &Transaction<'_>, doc_id: &str, scope: DocScope, now_ms: i64) -> Result<()> {
    changes::ensure_doc(tx, doc_id, now_ms)?;
    tx.execute("UPDATE docs SET taste_scope = ?2 WHERE doc_id = ?1", params![doc_id, scope.as_str()])?;
    Ok(())
}

// ------------------------------------------------------------------------------------------------
// the wire shapes (what `taste_profile` answers). Nothing secret is representable here.

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceOut {
    pub lineage_ids: Vec<String>,
    pub tx_ranges: Vec<[i64; 2]>,
}

/// Why a listed trait is, or is not, in the assembled context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TraitStatus {
    InContext,
    /// In force, but the 40-trait cap dropped it (always an `active` trait, never a pinned one).
    Omitted,
    /// Observed at or before its scope's reset watermark. Still here, still has its evidence.
    SetAside,
    Muted,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TraitOut {
    pub trait_id: i64,
    pub scope: &'static str,
    pub doc_id: Option<String>,
    pub statement: String,
    /// Pointers into history (`l3_lineage` ids and `tx` ranges). For Ghost View (slice C); never rendered as links yet.
    pub evidence: EvidenceOut,
    pub evidence_count: usize,
    pub observed_ms: i64,
    pub weight: f64,
    pub state: &'static str,
    pub state_ms: Option<i64>,
    pub model_id: String,
    pub status: TraitStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleOut {
    pub rule_id: i64,
    pub scope: &'static str,
    pub doc_id: Option<String>,
    pub text: String,
    pub priority: i64,
    pub created_ms: i64,
    pub retired_ms: Option<i64>,
    /// False once `retired_ms` has passed. The row is listed either way.
    pub live: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsOut {
    pub doc_id: String,
    pub doc_scope: &'static str,
    pub global_reset_at_ms: Option<i64>,
    pub doc_reset_at_ms: Option<i64>,
    /// `docs.vault_only` (0007): the author's promise that nothing in this document leaves the app. Read here because
    /// it is a column on the same row and shown in the same panel — not because it is part of the taste profile.
    pub vault_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveTraitOut {
    pub trait_id: i64,
    pub statement: String,
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveRuleOut {
    pub rule_id: i64,
    pub text: String,
    pub priority: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NegativeOut {
    pub trait_id: i64,
    pub statement: String,
}

/// `core::taste::EffectiveProfile` on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveOut {
    pub traits: Vec<EffectiveTraitOut>,
    pub rules: Vec<EffectiveRuleOut>,
    pub negative: Vec<NegativeOut>,
    pub omitted: usize,
    pub omitted_ids: Vec<i64>,
}

impl From<&EffectiveProfile> for EffectiveOut {
    fn from(p: &EffectiveProfile) -> Self {
        EffectiveOut {
            traits: p.traits.iter().map(|t| EffectiveTraitOut { trait_id: t.trait_id, statement: t.statement.clone(), pinned: t.pinned }).collect(),
            rules: p.rules.iter().map(|r| EffectiveRuleOut { rule_id: r.rule_id, text: r.text.clone(), priority: r.priority }).collect(),
            negative: p.negative.iter().map(|n| NegativeOut { trait_id: n.trait_id, statement: n.statement.clone() }).collect(),
            omitted: p.omitted,
            omitted_ids: p.omitted_ids.clone(),
        }
    }
}

/// `taste_profile`'s whole answer. `traits` and `rules` are the ones in this document's view (§4): under
/// `document_only` only its own, under `excluded` none.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TasteProfileOut {
    pub traits: Vec<TraitOut>,
    pub rules: Vec<RuleOut>,
    pub settings: SettingsOut,
    pub effective: EffectiveOut,
}

/// What a taste write command answers. `changed: false` means nothing was written (an idempotent call), so there
/// is no commit and no sequence number: the caller is never told a write happened that did not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TasteWriteOut {
    pub changed: bool,
    pub commit_seq: Option<u64>,
}

/// Read everything the panel and Ghost View need for `doc_id` on one connection (one snapshot).
pub fn build_profile(conn: &Connection, doc_id: &str, now_ms: i64) -> Result<TasteProfileOut> {
    // One read transaction: settings, traits and rules are one snapshot even if the writer commits in between.
    let snapshot = conn.unchecked_transaction()?;
    let conn: &Connection = &snapshot;
    let settings = load_settings(conn, doc_id)?;
    let all_traits = load_traits(conn, doc_id)?;
    let all_rules = load_rules(conn, doc_id)?;
    let effective = taste::synthesize(&settings, &all_traits, &all_rules, now_ms);

    let in_context: BTreeSet<i64> = effective.traits.iter().map(|t| t.trait_id).collect();
    let omitted: BTreeSet<i64> = effective.omitted_ids.iter().copied().collect();

    let traits = all_traits
        .iter()
        .filter(|t| settings.in_view(t.scope, t.doc_id.as_deref()))
        .map(|t| {
            let ev = Evidence::parse(&t.evidence_json);
            let status = if t.state == TraitState::Muted {
                TraitStatus::Muted
            } else if in_context.contains(&t.trait_id) {
                TraitStatus::InContext
            } else if omitted.contains(&t.trait_id) {
                TraitStatus::Omitted
            } else {
                TraitStatus::SetAside
            };
            TraitOut {
                trait_id: t.trait_id,
                scope: t.scope.as_str(),
                doc_id: t.doc_id.clone(),
                statement: t.statement.clone(),
                evidence_count: ev.count(),
                evidence: EvidenceOut { lineage_ids: ev.lineage_ids, tx_ranges: ev.tx_ranges },
                observed_ms: t.observed_ms,
                weight: t.weight,
                state: t.state.as_str(),
                state_ms: t.state_ms,
                model_id: t.model_id.clone(),
                status,
            }
        })
        .collect();
    let rules = all_rules
        .iter()
        .filter(|r| settings.in_view(r.scope, r.doc_id.as_deref()))
        .map(|r| RuleOut {
            rule_id: r.rule_id,
            scope: r.scope.as_str(),
            doc_id: r.doc_id.clone(),
            text: r.rule_text.clone(),
            priority: r.priority,
            created_ms: r.created_ms,
            retired_ms: r.retired_ms,
            live: r.retired_ms.map_or(true, |t| t > now_ms),
        })
        .collect();

    Ok(TasteProfileOut {
        traits,
        rules,
        settings: SettingsOut {
            doc_id: doc_id.to_owned(),
            doc_scope: settings.doc_scope.as_str(),
            global_reset_at_ms: settings.global_reset_at_ms,
            doc_reset_at_ms: settings.doc_reset_at_ms,
            vault_only: super::policy::vault_only(conn, doc_id)?,
        },
        effective: EffectiveOut::from(&effective),
    })
}

#[cfg(test)]
include!("taste_tests.rs");
