//! The margin agent's persistence (Phase 4 slice B; `0005_agent.sql`): the rows the trigger predicates read, and the one
//! transaction that records what a model turn came to.
//!
//! Everything a predicate sees comes from here as plain values (`core::recipes::Facts`), so the decision itself stays
//! pure and testable without a store. Reads run on a `query_only` reader; the single write ([`record_turn`]) is one
//! writer-queue job, so a card and the turn that produced it commit together or not at all.
//!
//! Cooldowns are **derived from these rows**, not held in memory: a dismissal is a resolved proposal with a trigger, a
//! nudge is a proposal with a trigger, a question already asked is an `agent_turns` row. A reload cannot reset them and
//! nothing can drift from the table the author sees. (Only the *session* boundary — "silenced for the session" — is
//! the caller's clock: `Facts::session_start_ms`.)

use rusqlite::{params, Connection, Transaction};

use super::bursts::query_bursts;
use super::proposals::{insert_card, NewCard};
use super::taste as taste_store;
use super::Result;
use crate::core::recipes::{BurstRow, CardRecord, LineageRow, NodeRow, Recipe, TraitKind, TraitRow, TurnRecord, Trigger};
use crate::core::taste::{synthesize, DocScope, EffectiveProfile};

/// Everything `Facts` borrows, owned. `profile` is the author's effective taste profile for the document.
pub struct LoadedFacts {
    pub bursts: Vec<BurstRow>,
    pub lineage: Vec<LineageRow>,
    pub nodes: Vec<NodeRow>,
    pub cards: Vec<CardRecord>,
    pub turns: Vec<TurnRecord>,
    pub traits: Vec<TraitRow>,
    pub profile: EffectiveProfile,
    /// `false` when the profile cannot be read (a store error, or the document is `excluded` from the taste profile):
    /// `voice_drift` then stays silent rather than guessing at a voice it has no right to know.
    pub profile_readable: bool,
    /// The last time the author changed anything, **including an edit whose burst is still open**. `None` = never.
    pub last_edit_ms: Option<i64>,
}

fn bursts(conn: &Connection, doc_id: &str) -> Result<Vec<BurstRow>> {
    Ok(query_bursts(conn, doc_id, None, None)?
        .into_iter()
        .map(|b| BurstRow {
            burst_id: b.burst_id,
            node_id: b.node_id,
            tx_first: b.tx_first,
            tx_last: b.tx_last,
            t_start_ms: b.t_start_ms,
            t_end_ms: b.t_end_ms,
            close_reason: b.close_reason,
            chars_ins: b.chars_ins,
            chars_del: b.chars_del,
            rewrite_count: b.rewrite_count,
            stall_ms: b.stall_ms,
            high_friction: b.high_friction,
        })
        .collect())
}

fn lineage(conn: &Connection, doc_id: &str) -> Result<Vec<LineageRow>> {
    let mut stmt = conn.prepare(
        "SELECT lineage_id, node_id, tx_first, tx_last, classification, before_state, after_state, inferred_intent, ai_involvement
           FROM l3_lineage WHERE doc_id = ?1 ORDER BY tx_last ASC, tx_first ASC, lineage_id ASC",
    )?;
    let rows = stmt.query_map([doc_id], |r| {
        Ok(LineageRow {
            lineage_id: r.get(0)?,
            node_id: r.get(1)?,
            tx_first: r.get(2)?,
            tx_last: r.get(3)?,
            classification: r.get(4)?,
            before_state: r.get(5)?,
            after_state: r.get(6)?,
            inferred_intent: r.get(7)?,
            ai_involvement: r.get(8)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn nodes(conn: &Connection, doc_id: &str) -> Result<Vec<NodeRow>> {
    let mut stmt = conn.prepare("SELECT node_id, born_kind, born_tx, parent_id, end_kind FROM nodes WHERE doc_id = ?1 ORDER BY born_tx, node_id")?;
    let rows = stmt.query_map([doc_id], |r| {
        Ok(NodeRow { node_id: r.get(0)?, born_kind: r.get(1)?, born_tx: r.get(2)?, parent_id: r.get(3)?, end_kind: r.get(4)? })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Agent-initiated cards only (`trigger_json IS NOT NULL`): a proposal the author asked for is not a nudge, and
/// dismissing one is not "stop nagging me".
fn cards(conn: &Connection, doc_id: &str) -> Result<Vec<CardRecord>> {
    let mut stmt = conn.prepare(
        "SELECT node_id, trigger_json, created_ms, resolution, resolved_ms FROM proposals
          WHERE doc_id = ?1 AND trigger_json IS NOT NULL ORDER BY created_ms ASC, rowid ASC",
    )?;
    let raw = stmt
        .query_map([doc_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<i64>>(4)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::with_capacity(raw.len());
    for (node_id, trigger_json, created_ms, resolution, resolved_ms) in raw {
        // A row whose trigger this build cannot read is skipped, never guessed at: it cannot be attributed to a recipe.
        let Ok(t) = serde_json::from_str::<Trigger>(&trigger_json) else { continue };
        out.push(CardRecord { node_id, recipe: t.recipe, created_ms, resolution, resolved_ms });
    }
    Ok(out)
}

fn turns(conn: &Connection, doc_id: &str) -> Result<Vec<TurnRecord>> {
    let mut stmt = conn.prepare("SELECT node_id, recipe, trigger_key, created_ms FROM agent_turns WHERE doc_id = ?1 ORDER BY turn_id")?;
    let raw = stmt
        .query_map([doc_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(raw
        .into_iter()
        .filter_map(|(node_id, recipe, trigger_key, created_ms)| Some(TurnRecord { node_id, recipe: Recipe::from_str(&recipe)?, trigger_key, created_ms }))
        .collect())
}

/// The newest time the author changed this document: Layer 1 `change` events, which exist before Layer 2 closes the
/// burst they belong to.
fn last_edit_ms(conn: &Connection, doc_id: &str) -> Result<Option<i64>> {
    Ok(conn.query_row("SELECT MAX(t_ms) FROM l1_events WHERE doc_id = ?1 AND kind = 'change'", [doc_id], |r| r.get(0))?)
}

/// Read the profile; any failure is "cannot be read" (and an empty profile), not an error for the pass.
fn profile(conn: &Connection, doc_id: &str, now_ms: i64) -> (EffectiveProfile, Vec<TraitRow>, bool) {
    let read = || -> Result<(EffectiveProfile, bool)> {
        let settings = taste_store::load_settings(conn, doc_id)?;
        let readable = settings.doc_scope != DocScope::Excluded;
        let t = taste_store::load_traits(conn, doc_id)?;
        let r = taste_store::load_rules(conn, doc_id)?;
        Ok((synthesize(&settings, &t, &r, now_ms), readable))
    };
    match read() {
        Ok((p, readable)) => {
            // Pinned and active traits as they are in force; muted ones as refusals (a drift *toward* one is evidence).
            let mut traits: Vec<TraitRow> = p
                .traits
                .iter()
                .map(|t| TraitRow { statement: t.statement.clone(), kind: if t.pinned { TraitKind::Pinned } else { TraitKind::Active } })
                .collect();
            traits.extend(p.negative.iter().map(|n| TraitRow { statement: n.statement.clone(), kind: TraitKind::Muted }));
            (p, traits, readable)
        }
        Err(_) => (EffectiveProfile::default(), Vec::new(), false),
    }
}

/// Read every row the predicates need for `doc_id`, at `now_ms`. One consistent reader; nothing written.
pub fn load_facts(conn: &Connection, doc_id: &str, now_ms: i64) -> Result<LoadedFacts> {
    let (profile, traits, profile_readable) = profile(conn, doc_id, now_ms);
    Ok(LoadedFacts {
        bursts: bursts(conn, doc_id)?,
        lineage: lineage(conn, doc_id)?,
        nodes: nodes(conn, doc_id)?,
        cards: cards(conn, doc_id)?,
        turns: turns(conn, doc_id)?,
        traits,
        profile,
        profile_readable,
        last_edit_ms: last_edit_ms(conn, doc_id)?,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnState {
    Card,
    NoOp,
    Failed,
}

impl TurnState {
    fn as_sql(self) -> &'static str {
        match self {
            TurnState::Card => "card",
            TurnState::NoOp => "no_op",
            TurnState::Failed => "failed",
        }
    }
}

/// One model turn, as `agent_turns` keeps it. `trigger_key` is `burst:12` / `lineage:lin_…`.
pub struct NewTurn {
    pub doc_id: String,
    pub node_id: String,
    pub recipe: Recipe,
    pub trigger_key: String,
    /// `active` | `whole_work`.
    pub origin: &'static str,
    pub state: TurnState,
    /// The NO_OP reason, or why the validator refused. Empty for a card.
    pub reason: String,
    /// 1, or 2 when the first reply was refused and the retry ran.
    pub attempts: i64,
    pub created_ms: i64,
}

/// Record a turn — and, for a card, the proposal row it produced — in the **one** transaction of the caller's writer job.
/// `card` must be `Some` exactly when `turn.state` is `Card` (the table's own CHECK says the same).
pub fn record_turn(tx: &Transaction<'_>, turn: &NewTurn, card: Option<&NewCard>) -> Result<()> {
    if (turn.state == TurnState::Card) != card.is_some() {
        return Err(crate::core::proposals::ProposalError::Invalid("a card turn names exactly one card, and no other turn does").into());
    }
    if let Some(c) = card {
        insert_card(tx, c)?;
    }
    tx.execute(
        "INSERT INTO agent_turns (doc_id, node_id, recipe, trigger_key, origin, state, reason, proposal_id, attempts, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            turn.doc_id,
            turn.node_id,
            turn.recipe.as_str(),
            turn.trigger_key,
            turn.origin,
            turn.state.as_sql(),
            turn.reason,
            card.map(|c| c.proposal_id.as_str()),
            turn.attempts,
            turn.created_ms
        ],
    )?;
    Ok(())
}
