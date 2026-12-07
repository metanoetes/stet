//! The margin agent's runner (Phase 4 slice B; `docs/active-mode.md`, binding): Active Mode, and the manual Whole-Work
//! Upgrade. Not a background thread: the webview asks for one **pass** when the author is idle, and the pass is one
//! bounded, synchronous decision.
//!
//! The decision is `core::recipes` (pure); this module is what reads the rows, spends the one model call and writes the
//! one result. Gate, in this order — every step before the model call is a read, and a "no" at any step is a **verified
//! no-op** that names its reason and leaves no row:
//!
//! 1. replaying history → nothing (the margin is read-only there);
//! 2. the document's mode, from this session's memory: **a profile is a table row** (`allowed_recipes`), looked up by
//!    name. A recipe the profile does not list is never evaluated, so no prompt can reach it. Summoned lists none;
//! 3. `vault_only` → nothing leaves the app (same promise, same door as `proposal_request`);
//! 4. the **agent** slot (`config_id = 'agent'`, never the background one): off, invalid, or no key → nothing, and the
//!    key closure is not even called while it is off;
//! 5. document-wide holds (two dismissals this session, six cards this hour), then the trigger predicates, then
//!    per-fire holds (muted recipe, paragraph silenced / quiet, already asked);
//! 6. **at most one fire** survives: one card per pass, one per paragraph.
//!
//! The model call: the shared system prompt with the winning recipe injected, the whole document with attribution
//! markers, the positive taste profile (a muted trait is a refusal and never an instruction), the target block, its
//! lineage and friction events. The reply goes through `validate_card`; a refusal is retried **once** with the validator's
//! words appended, then recorded as a `failed` turn. No card is ever coerced into validity.
//!
//! Whose fault a failure is (the same rule as `workers::l3`): a refused reply or a timeout is the *turn's* — recorded, and
//! the same trigger is not asked again. A provider that is unreachable, refuses the key, is overloaded or misconfigured
//! says nothing about the turn: nothing is recorded, and the pass says why it stopped.
//!
//! The agent holds no Automerge actor and cannot name one. A card is a **row** (`store::agent::record_turn`, one
//! transaction); a human click is the only thing that turns it into text, and `store::proposals::resolve` refuses to
//! apply a comment at all. The document's paragraphs arrive from the webview with the request (Rust has no Automerge,
//! D1 in `docs/DECISIONS.md`): `diff.from` is checked against *that* text, and the card's `base_heads` are the heads the
//! webview named, so staleness is measured against exactly what the model read.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use zeroize::Zeroizing;

use crate::core::burst::BurstConfig;
use crate::core::models::{ConfigId, GenOptions, ModelConfig, ModelError, Prompt, TransportFailure};
use crate::core::recipes::{
    allowed_recipes, build_prompt, doc_hold, evaluate, hold, in_document_order, shown_evidence, taste_lines, validate_card, with_card_feedback, Card,
    CardKind, Cooldowns, Facts, Fire, Hold, Mode, Origin, Para, PromptInput, PromptPara, Recipe, Thresholds, Trigger, TriggerCtx, Verdict,
};
use crate::net::{complete, Transport};
use crate::store::agent::{load_facts, record_turn, LoadedFacts, NewTurn, TurnState};
use crate::store::model_configs;
use crate::store::policy;
use crate::store::proposals::NewCard;
use crate::store::vault::StoreAccess;
use crate::store::wire::{AgentSnapshotIn, WireError};
use crate::store::{open_reader, StoreError};
use crate::workers::l2::ClockFn;

/// The key for a slot, fetched fresh per pass and dropped (zeroized) after. Same shape as `workers::l3::KeyFn`.
pub type KeyFn = Arc<dyn Fn(ConfigId) -> Option<Zeroizing<String>> + Send + Sync + 'static>;

/// Mints a `p_` proposal id (the alphabet of `store::wire::validate_proposal_id`). `commands/` owns the randomness.
pub type MintFn = Arc<dyn Fn() -> String + Send + Sync + 'static>;

// ---------------------------------------------------------------------------------------------------------------------
// session state: in memory, per document, never in the CRDT

/// What the author chose this session. Cooldowns are NOT here — they are derived from rows — so this holds only the two
/// things that are genuinely about the session: which mode a document is in, and which recipes the author muted.
#[derive(Default)]
struct Inner {
    modes: HashMap<String, Mode>,
    muted: HashMap<String, BTreeSet<Recipe>>,
    busy: HashMap<String, Arc<AtomicBool>>,
}

pub struct Session {
    /// When this app session began: a dismissal silences "for the session", so only dismissals from this instant on count.
    pub start_ms: i64,
    inner: Mutex<Inner>,
}

/// A document's mode and mutes, as the margin shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionView {
    pub mode: Mode,
    pub muted_recipes: Vec<Recipe>,
    /// A pass or a sweep is running for this document.
    pub busy: bool,
    pub session_start_ms: i64,
}

impl Session {
    pub fn new(start_ms: i64) -> Arc<Self> {
        Arc::new(Session { start_ms, inner: Mutex::new(Inner::default()) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Summoned until the author says otherwise. Takes effect on the next evaluation, never retroactively.
    pub fn mode(&self, doc_id: &str) -> Mode {
        self.lock().modes.get(doc_id).copied().unwrap_or(Mode::Summoned)
    }

    pub fn set_mode(&self, doc_id: &str, mode: Mode) {
        self.lock().modes.insert(doc_id.to_owned(), mode);
    }

    pub fn muted(&self, doc_id: &str) -> BTreeSet<Recipe> {
        self.lock().muted.get(doc_id).cloned().unwrap_or_default()
    }

    /// Mute (or unmute) one recipe for one document, for this session. Independent of the mode: a profile switch does not
    /// bring a muted recipe back.
    pub fn set_muted(&self, doc_id: &str, recipe: Recipe, muted: bool) {
        let mut g = self.lock();
        let set = g.muted.entry(doc_id.to_owned()).or_default();
        if muted {
            set.insert(recipe);
        } else {
            set.remove(&recipe);
        }
    }

    pub fn view(&self, doc_id: &str) -> SessionView {
        let g = self.lock();
        SessionView {
            mode: g.modes.get(doc_id).copied().unwrap_or(Mode::Summoned),
            muted_recipes: g.muted.get(doc_id).map(|s| s.iter().copied().collect()).unwrap_or_default(),
            busy: g.busy.contains_key(doc_id),
            session_start_ms: self.start_ms,
        }
    }

    /// Claim the document for one pass or sweep. `None` when one is already running: two passes at once could each make
    /// a card, and "one card per pass" is a promise about the margin, not about a thread.
    fn begin(self: &Arc<Self>, doc_id: &str) -> Option<Busy> {
        let mut g = self.lock();
        if g.busy.contains_key(doc_id) {
            return None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        g.busy.insert(doc_id.to_owned(), cancel.clone());
        Some(Busy { session: self.clone(), doc_id: doc_id.to_owned(), cancel })
    }

    /// Ask a running Whole-Work sweep to stop after the turn in flight. Cards already made stay. `false` = none running.
    pub fn cancel(&self, doc_id: &str) -> bool {
        match self.lock().busy.get(doc_id) {
            Some(flag) => {
                flag.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }
}

struct Busy {
    session: Arc<Session>,
    doc_id: String,
    cancel: Arc<AtomicBool>,
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.session.lock().busy.remove(&self.doc_id);
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// environment

#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// The hard limit handed to `complete` for each model call.
    pub timeout: Duration,
    pub gen: GenOptions,
    /// The Layer 2 thresholds the bursts were chunked with: the predicates compare against these numbers.
    pub burst: BurstConfig,
    pub cooldowns: Cooldowns,
    /// `docs/active-mode.md` §4: a Whole-Work Upgrade never makes more than this many cards.
    pub whole_work_cap: usize,
    /// A sweep over a long document in which every turn answers NO_OP would otherwise ask the model about every
    /// triggered paragraph. Not in the spec: a cost guard, three questions per card the cap allows.
    pub whole_work_max_turns: usize,
}

impl Default for AgentConfig {
    fn default() -> Self {
        AgentConfig {
            timeout: Duration::from_secs(60),
            // Low but not zero: a card is a suggestion worth varying, a validator refusal is retried once anyway.
            gen: GenOptions { temperature: Some(0.4), max_tokens: Some(1_024) },
            burst: BurstConfig::default(),
            cooldowns: Cooldowns::default(),
            whole_work_cap: 5,
            whole_work_max_turns: 15,
        }
    }
}

pub struct AgentEnv {
    pub access: StoreAccess,
    pub transport: Arc<dyn Transport>,
    pub keys: KeyFn,
    pub agent_pubkey: [u8; 32],
    pub clock: ClockFn,
    pub mint_id: MintFn,
    pub session: Arc<Session>,
    pub config: AgentConfig,
}

// ---------------------------------------------------------------------------------------------------------------------
// what a pass says

/// Why a pass did nothing at all. None of these writes a row; the first four do not touch the key closure or the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skip {
    Replaying,
    /// The document is in Summoned mode: the agent never initiates.
    Summoned,
    /// A manual sweep needs Summoned (it never runs beside Active Mode) and a profile that lists recipes.
    NotSummoned,
    NoRecipes,
    /// A pass or sweep is already running for this document.
    Busy,
    VaultOnly,
    /// The agent slot is off (the first-launch default) or has no row.
    Disabled,
    InvalidConfig(String),
    MissingKey,
}

impl Skip {
    pub fn code(&self) -> &'static str {
        match self {
            Skip::Replaying => "replaying",
            Skip::Summoned => "summoned",
            Skip::NotSummoned => "not_summoned",
            Skip::NoRecipes => "no_recipes",
            Skip::Busy => "busy",
            Skip::VaultOnly => "vault_only",
            Skip::Disabled => "disabled",
            Skip::InvalidConfig(_) => "invalid_config",
            Skip::MissingKey => "missing_key",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Skip::Replaying => "Replaying history: the margin agent is paused.".into(),
            Skip::Summoned => "Summoned mode: the agent only acts when you ask.".into(),
            Skip::NotSummoned => "Whole-Work Upgrade is a Summoned-mode action. Switch the mode to Summoned first.".into(),
            Skip::NoRecipes => "That profile lists no recipes to sweep with.".into(),
            Skip::Busy => "The agent is already working on this document.".into(),
            Skip::VaultOnly => "This document is vault-only: nothing in it is sent to a model or an agent.".into(),
            Skip::Disabled => "AI is off: the Main Writing Agent is not enabled in Settings.".into(),
            Skip::InvalidConfig(e) => format!("The Main Writing Agent's settings are not usable: {e}"),
            Skip::MissingKey => "The Main Writing Agent's provider needs an API key and none is stored.".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnResult {
    Card { proposal_id: String },
    NoOp { reason: String },
    Failed { reason: String },
}

/// One model turn, for the report and (as `agent_turns`) the record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnReport {
    pub recipe: Recipe,
    pub node_id: String,
    pub trigger_key: String,
    pub result: TurnResult,
    pub attempts: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassReport {
    pub skipped: Option<Skip>,
    /// Fires that were held back, and why (document-wide holds first). A held fire spent no model call.
    pub held: Vec<Hold>,
    /// How many fires survived the gate and the holds (a pass takes the first).
    pub fired: usize,
    pub turn: Option<TurnReport>,
    /// The provider failed in a way that is not the turn's fault; nothing was recorded.
    pub stopped: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub skipped: Option<Skip>,
    pub turns: Vec<TurnReport>,
    /// Cards made by this sweep (≤ `whole_work_cap`).
    pub cards: usize,
    pub cancelled: bool,
    /// The cap was reached and fires remained.
    pub capped: bool,
    pub held: Vec<Hold>,
    pub stopped: Option<String>,
}

// ---------------------------------------------------------------------------------------------------------------------
// requests

/// The document as the webview reads it *now*: its paragraphs (with who wrote them) and its heads. Rust cannot read a
/// paragraph (D1), so this is trusted input — which is why `diff.from` is compared to it and not to anything stored.
#[derive(Debug, Clone)]
pub struct DocSnapshot {
    pub doc_id: String,
    pub paragraphs: Vec<PromptPara>,
    pub base_heads: Vec<String>,
    /// The editor is replaying history: nothing is produced.
    pub replaying: bool,
}

impl DocSnapshot {
    fn paras(&self) -> Vec<Para> {
        self.paragraphs.iter().map(|p| Para { node_id: p.node_id.clone(), text: p.text.clone() }).collect()
    }

    /// From the IPC request, validated first (`AgentSnapshotIn::validate`): nothing malformed reaches a prompt.
    pub fn from_wire(w: AgentSnapshotIn) -> Result<Self, WireError> {
        w.validate()?;
        let paragraphs = w
            .paragraphs
            .into_iter()
            .map(|p| PromptPara {
                origin: match p.origin.as_str() {
                    "accepted_ai" => Origin::AcceptedAi,
                    "mixed" => Origin::Mixed,
                    _ => Origin::Human,
                },
                node_id: p.node_id,
                text: p.text,
            })
            .collect();
        Ok(DocSnapshot { doc_id: w.doc_id, paragraphs, base_heads: w.base_heads, replaying: w.replaying })
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// what the webview is told (camelCase, like every response)

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkipOut {
    pub code: &'static str,
    pub message: String,
}

impl From<&Skip> for SkipOut {
    fn from(s: &Skip) -> Self {
        SkipOut { code: s.code(), message: s.message() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnOut {
    pub recipe: Recipe,
    pub node_id: String,
    pub trigger_key: String,
    /// `card` | `no_op` | `failed`.
    pub outcome: &'static str,
    pub proposal_id: Option<String>,
    pub reason: Option<String>,
    pub attempts: i64,
}

impl From<&TurnReport> for TurnOut {
    fn from(t: &TurnReport) -> Self {
        let (outcome, proposal_id, reason) = match &t.result {
            TurnResult::Card { proposal_id } => ("card", Some(proposal_id.clone()), None),
            TurnResult::NoOp { reason } => ("no_op", None, Some(reason.clone())),
            TurnResult::Failed { reason } => ("failed", None, Some(reason.clone())),
        };
        TurnOut { recipe: t.recipe, node_id: t.node_id.clone(), trigger_key: t.trigger_key.clone(), outcome, proposal_id, reason, attempts: t.attempts }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PassOut {
    pub skipped: Option<SkipOut>,
    pub held: Vec<&'static str>,
    pub fired: usize,
    pub turn: Option<TurnOut>,
    pub stopped: Option<String>,
}

impl From<&PassReport> for PassOut {
    fn from(r: &PassReport) -> Self {
        PassOut {
            skipped: r.skipped.as_ref().map(SkipOut::from),
            held: r.held.iter().map(|h| h.as_str()).collect(),
            fired: r.fired,
            turn: r.turn.as_ref().map(TurnOut::from),
            stopped: r.stopped.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SweepOut {
    pub skipped: Option<SkipOut>,
    pub turns: Vec<TurnOut>,
    pub cards: usize,
    pub cancelled: bool,
    pub capped: bool,
    pub held: Vec<&'static str>,
    pub stopped: Option<String>,
}

impl From<&SweepReport> for SweepOut {
    fn from(r: &SweepReport) -> Self {
        SweepOut {
            skipped: r.skipped.as_ref().map(SkipOut::from),
            turns: r.turns.iter().map(TurnOut::from).collect(),
            cards: r.cards,
            cancelled: r.cancelled,
            capped: r.capped,
            held: r.held.iter().map(|h| h.as_str()).collect(),
            stopped: r.stopped.clone(),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// the gate shared by a pass and a sweep

type Ready = (ModelConfig, Option<Zeroizing<String>>);

/// Steps 3 and 4 of the gate: the document's promise, then the agent slot. Reads only.
fn gate(env: &AgentEnv, doc_id: &str) -> Result<Result<Ready, Skip>, StoreError> {
    let reader = open_reader(&env.access.path, &env.access.key)?;
    if policy::vault_only(&reader, doc_id)? {
        return Ok(Err(Skip::VaultOnly));
    }
    let Some(rec) = model_configs::load(&reader, ConfigId::Agent)?.filter(|r| r.config.enabled) else {
        return Ok(Err(Skip::Disabled));
    };
    if let Err(e) = rec.config.validate() {
        return Ok(Err(Skip::InvalidConfig(e.to_string())));
    }
    // Only now — enabled and valid — is the key closure called.
    let key = (env.keys)(ConfigId::Agent);
    if rec.config.kind.needs_key() && key.is_none() {
        return Ok(Err(Skip::MissingKey));
    }
    Ok(Ok((rec.config, key)))
}

fn facts_of<'a>(l: &'a LoadedFacts, doc: &'a [Para], env: &AgentEnv, now_ms: i64) -> Facts<'a> {
    Facts {
        now_ms,
        session_start_ms: env.session.start_ms,
        doc,
        bursts: &l.bursts,
        lineage: &l.lineage,
        nodes: &l.nodes,
        cards: &l.cards,
        turns: &l.turns,
        traits: &l.traits,
        profile_readable: l.profile_readable,
        big_delete_chars: env.config.burst.big_delete_chars,
        last_edit_ms: l.last_edit_ms,
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Active Mode: one pass

/// One pass at the document's current mode. See the module docs for the gate; the return value says what happened.
pub fn run_pass(env: &AgentEnv, snap: &DocSnapshot) -> Result<PassReport, StoreError> {
    let mut report = PassReport::default();
    if snap.replaying {
        report.skipped = Some(Skip::Replaying);
        return Ok(report);
    }
    // THE GATE. The mode is read once, here; a switch made while the model is thinking applies to the next pass.
    let mode = env.session.mode(&snap.doc_id);
    let allowed = allowed_recipes(mode);
    if allowed.is_empty() {
        report.skipped = Some(Skip::Summoned);
        return Ok(report);
    }
    let Some(_busy) = env.session.begin(&snap.doc_id) else {
        report.skipped = Some(Skip::Busy);
        return Ok(report);
    };
    let (cfg, key) = match gate(env, &snap.doc_id)? {
        Ok(ready) => ready,
        Err(why) => {
            report.skipped = Some(why);
            return Ok(report);
        }
    };

    let now = (env.clock)();
    let reader = open_reader(&env.access.path, &env.access.key)?;
    let loaded = load_facts(&reader, &snap.doc_id, now)?;
    drop(reader);
    let doc = snap.paras();
    let facts = facts_of(&loaded, &doc, env, now);
    let cd = &env.config.cooldowns;

    if let Some(h) = doc_hold(&facts, cd) {
        report.held.push(h);
        return Ok(report);
    }
    let th = Thresholds::for_mode(mode, &env.config.burst);
    let muted = env.session.muted(&snap.doc_id);
    let would = evaluate(allowed, &facts, &th, &|_| true);
    report.held = would.iter().filter_map(|f| hold(f, &facts, &muted, cd)).collect();
    let eligible = evaluate(allowed, &facts, &th, &|f| hold(f, &facts, &muted, cd).is_none());
    report.fired = eligible.len();
    // At most one card per pass, and the winner is the highest-precedence fire.
    let Some(fire) = eligible.first() else { return Ok(report) };

    match take_turn(env, &cfg, key.as_ref().map(|k| k.as_str()), snap, &loaded, fire, "active")? {
        Turn::Done(t) => report.turn = Some(t),
        Turn::ProviderDown(why) => report.stopped = Some(why),
    }
    Ok(report)
}

// ---------------------------------------------------------------------------------------------------------------------
// Whole-Work Upgrade

pub struct SweepRequest {
    pub snapshot: DocSnapshot,
    /// Whose recipe list the sweep uses: `ActiveRevising` (all five) or `ActiveDrafting` (two). Summoned lists none.
    pub profile: Mode,
}

/// Walk the document's paragraphs in order with the recipes `profile` allows, one agent turn per triggered paragraph.
/// Caps: one card per paragraph (by `evaluate`), `whole_work_cap` overall. Cancellable between turns (the card already
/// made stays). Counts against the hourly budget like any other card, because it makes the same rows.
pub fn run_whole_work(env: &AgentEnv, req: &SweepRequest) -> Result<SweepReport, StoreError> {
    let snap = &req.snapshot;
    let mut report = SweepReport::default();
    if snap.replaying {
        report.skipped = Some(Skip::Replaying);
        return Ok(report);
    }
    // "Summoned only": a sweep never runs beside Active Mode.
    if env.session.mode(&snap.doc_id) != Mode::Summoned {
        report.skipped = Some(Skip::NotSummoned);
        return Ok(report);
    }
    let allowed = allowed_recipes(req.profile);
    if allowed.is_empty() {
        report.skipped = Some(Skip::NoRecipes);
        return Ok(report);
    }
    let Some(busy) = env.session.begin(&snap.doc_id) else {
        report.skipped = Some(Skip::Busy);
        return Ok(report);
    };
    let (cfg, key) = match gate(env, &snap.doc_id)? {
        Ok(ready) => ready,
        Err(why) => {
            report.skipped = Some(why);
            return Ok(report);
        }
    };

    let doc = snap.paras();
    let th = Thresholds::sweep(req.profile, &env.config.burst);
    let cd = &env.config.cooldowns;
    let muted = env.session.muted(&snap.doc_id);

    // The plan: which paragraphs fire, in document order. Holds that exist now are applied now.
    let plan: Vec<Fire> = {
        let now = (env.clock)();
        let reader = open_reader(&env.access.path, &env.access.key)?;
        let loaded = load_facts(&reader, &snap.doc_id, now)?;
        let facts = facts_of(&loaded, &doc, env, now);
        if let Some(h) = doc_hold(&facts, cd) {
            report.held.push(h);
            return Ok(report);
        }
        let all = evaluate(allowed, &facts, &th, &|_| true);
        report.held = all.iter().filter_map(|f| hold(f, &facts, &muted, cd)).collect();
        let ok = evaluate(allowed, &facts, &th, &|f| hold(f, &facts, &muted, cd).is_none());
        in_document_order(ok, &doc)
    };

    for fire in &plan {
        if busy.cancel.load(Ordering::SeqCst) {
            report.cancelled = true;
            break;
        }
        if report.cards >= env.config.whole_work_cap {
            report.capped = true;
            break;
        }
        if report.turns.len() >= env.config.whole_work_max_turns {
            report.stopped = Some(format!("stopped after {} questions to the model", report.turns.len()));
            break;
        }
        // What the last turn changed (a card spends budget and quiets its paragraph) is read afresh each time.
        let now = (env.clock)();
        let reader = open_reader(&env.access.path, &env.access.key)?;
        let loaded = load_facts(&reader, &snap.doc_id, now)?;
        drop(reader);
        let facts = facts_of(&loaded, &doc, env, now);
        if let Some(h) = doc_hold(&facts, cd) {
            report.held.push(h);
            break;
        }
        if let Some(h) = hold(fire, &facts, &muted, cd) {
            report.held.push(h);
            continue;
        }
        match take_turn(env, &cfg, key.as_ref().map(|k| k.as_str()), snap, &loaded, fire, "whole_work")? {
            Turn::Done(t) => {
                report.cards += usize::from(matches!(t.result, TurnResult::Card { .. }));
                report.turns.push(t);
            }
            Turn::ProviderDown(why) => {
                report.stopped = Some(why);
                break;
            }
        }
    }
    Ok(report)
}

// ---------------------------------------------------------------------------------------------------------------------
// one turn: prompt → model → validator (→ one retry) → one recorded row

enum Turn {
    Done(TurnReport),
    ProviderDown(String),
}

/// What asking the model came to, before anything is written.
enum Asked {
    Verdict { verdict: Verdict, attempts: i64 },
    /// The turn's own failure, recorded: a reply the validator refused twice, a timeout, a provider answer about this
    /// request.
    Failed { reason: String, attempts: i64 },
    /// Not the turn's fault: nothing is recorded.
    ProviderDown(String),
}

fn take_turn(
    env: &AgentEnv,
    cfg: &ModelConfig,
    key: Option<&str>,
    snap: &DocSnapshot,
    loaded: &LoadedFacts,
    fire: &Fire,
    origin: &'static str,
) -> Result<Turn, StoreError> {
    let doc = snap.paras();
    let asked = ask(env, cfg, key, snap, &doc, loaded, fire);
    let (state, reason, attempts, card) = match asked {
        Asked::ProviderDown(why) => return Ok(Turn::ProviderDown(why)),
        Asked::Failed { reason, attempts } => (TurnState::Failed, reason, attempts, None),
        Asked::Verdict { verdict: Verdict::NoOp { reason }, attempts } => (TurnState::NoOp, reason, attempts, None),
        Asked::Verdict { verdict: Verdict::Card(card), attempts } => {
            let target = doc.iter().find(|p| p.node_id == card.target_node_id);
            let new = new_card(env, snap, fire, origin, &card, target.map(|p| p.text.as_str()).unwrap_or_default());
            (TurnState::Card, String::new(), attempts, Some(new))
        }
    };

    let now = (env.clock)();
    let turn = NewTurn {
        doc_id: snap.doc_id.clone(),
        node_id: fire.node_id.clone(),
        recipe: fire.recipe,
        trigger_key: fire.key(),
        origin,
        state,
        reason: reason.clone(),
        attempts,
        created_ms: now,
    };
    let proposal_id = card.as_ref().map(|c| c.proposal_id.clone());
    let report = |result: TurnResult| TurnReport { recipe: fire.recipe, node_id: fire.node_id.clone(), trigger_key: fire.key(), result, attempts };

    let first = write_turn(env, turn, card);
    match first {
        Ok(()) => Ok(Turn::Done(report(match (state, proposal_id) {
            (TurnState::Card, Some(proposal_id)) => TurnResult::Card { proposal_id },
            (TurnState::NoOp, _) => TurnResult::NoOp { reason },
            _ => TurnResult::Failed { reason },
        }))),
        // The store refused a card the validator had passed (for example a paragraph with no `nodes` row). That is a
        // failed turn with the store's words, never a card and never a crash. The whole transaction rolled back.
        Err(StoreError::Proposal(e)) if state == TurnState::Card => {
            let why = format!("the card could not be stored: {e}");
            let failed = NewTurn {
                doc_id: snap.doc_id.clone(),
                node_id: fire.node_id.clone(),
                recipe: fire.recipe,
                trigger_key: fire.key(),
                origin,
                state: TurnState::Failed,
                reason: why.clone(),
                attempts,
                created_ms: now,
            };
            write_turn(env, failed, None)?;
            Ok(Turn::Done(report(TurnResult::Failed { reason: why })))
        }
        Err(e) => Err(e),
    }
}

fn write_turn(env: &AgentEnv, turn: NewTurn, card: Option<NewCard>) -> Result<(), StoreError> {
    match env.access.writer.enqueue(Box::new(move |tx| record_turn(tx, &turn, card.as_ref()))).blocking_recv() {
        Ok(Ok(_ack)) => Ok(()),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(StoreError::QueueClosed),
    }
}

fn new_card(env: &AgentEnv, snap: &DocSnapshot, fire: &Fire, origin: &str, card: &Card, current_text: &str) -> NewCard {
    NewCard {
        proposal_id: (env.mint_id)(),
        doc_id: snap.doc_id.clone(),
        node_id: card.target_node_id.clone(),
        agent_pubkey: env.agent_pubkey,
        base_heads: snap.base_heads.clone(),
        before_text: current_text.to_owned(),
        kind: card.kind,
        text: match (&card.kind, &card.diff) {
            (CardKind::InlineEdit, Some(d)) => d.to.clone(),
            _ => card.body.clone(),
        },
        rationale: card.rationale.clone(),
        evidence: card.evidence.clone(),
        trigger: Trigger::of(fire, origin),
        created_ms: (env.clock)(),
    }
}

/// Build the prompt, call the model, validate; on a refused reply call once more with the validator's words appended.
fn ask(env: &AgentEnv, cfg: &ModelConfig, key: Option<&str>, snap: &DocSnapshot, doc: &[Para], loaded: &LoadedFacts, fire: &Fire) -> Asked {
    let taste = taste_lines(&loaded.profile);
    let prompt = build_prompt(&PromptInput { fire, doc: &snap.paragraphs, taste: &taste, lineage: &loaded.lineage, bursts: &loaded.bursts });
    let (shown_lineage_ids, shown_burst_ids) = shown_evidence(fire, &loaded.lineage, &loaded.bursts);
    let ctx = TriggerCtx {
        recipe: fire.recipe,
        node_id: fire.node_id.clone(),
        burst_id: fire.burst_id,
        lineage_id: fire.lineage_id.clone(),
        shown_lineage_ids,
        shown_burst_ids,
    };

    let call = |p: &Prompt| complete(cfg, key, p, &env.config.gen, env.transport.as_ref(), env.config.timeout);
    let first = match call(&prompt) {
        Ok(r) => r,
        Err(e) => return fault(e, 1),
    };
    let problem = match validate_card(&first.text, &ctx, doc) {
        Ok(verdict) => return Asked::Verdict { verdict, attempts: 1 },
        Err(e) => e.to_string(),
    };
    let second = match call(&with_card_feedback(&prompt, &problem)) {
        Ok(r) => r,
        Err(e) => return fault(e, 2),
    };
    match validate_card(&second.text, &ctx, doc) {
        Ok(verdict) => Asked::Verdict { verdict, attempts: 2 },
        // Recorded with the validator's own words; nothing is coerced into validity.
        Err(e) => Asked::Failed { reason: format!("rejected twice: {e}"), attempts: 2 },
    }
}

/// Is this model error the turn's, or the provider's? Same split as `workers::l3::classify`.
fn fault(e: ModelError, attempts: i64) -> Asked {
    let reason = e.to_string();
    match e {
        ModelError::Timeout { .. } | ModelError::Protocol { .. } | ModelError::Transport { failure: TransportFailure::Io, .. } => Asked::Failed { reason, attempts },
        ModelError::Http { status, .. } if matches!(status, 400 | 413 | 422 | 500) => Asked::Failed { reason, attempts },
        // Unreachable, key refused or missing, overloaded, a configuration error, or an error object in a 200: none of it
        // is about this trigger, so it stays askable.
        _ => Asked::ProviderDown(reason),
    }
}

#[cfg(test)]
include!("agent_tests.rs");
