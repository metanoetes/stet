//! The Author Taste Profile, the pure half (`docs/taste-profile.md`, binding).
//!
//! Pure logic: no Tauri, no SQLite, no network, no wall clock, no RNG. Time arrives as `now_ms`.
//!
//! - [`synthesize`] is the effective-profile function of §3: a trait is in force iff it is in the document's view,
//!   `observed_ms > reset_at(scope(trait))` **and** `state != 'muted'`. Muted statements are not dropped: they land in
//!   `negative`, the only list the Layer 3 extractor ever sees.
//! - [`reset_watermark`] returns the write plan for a reset and nothing else. The caller writes it. Nothing in this
//!   module (or anywhere in a reset) deletes a row: a reset is a timestamp, a mute is a state, a retired rule is a
//!   `retired_ms`.
//! - [`pin`] / [`unpin`] / [`mute`] / [`unmute`] / [`add_rule`] / [`retire_rule`] each return a *plan* (or `None` when
//!   the call would change nothing, so an idempotent call costs no write).
//!
//! Decisions the spec leaves open, stated once so the TypeScript composer (`src/core/taste/compose.ts`) can mirror
//! them and the shared fixtures (`contract/fixtures/taste/`) can prove it does:
//!
//! - **Order of the assembled context** is §6 literally: pinned, then active by weight, then rules by priority. The
//!   prose in §2 says rules "outrank" traits; the §6 interface comment is the only place an order is written down.
//! - **Rules are not subject to a reset watermark.** They are author-written and never inferred; a reset forgets what
//!   was inferred. (§3 gives `retired_ms > reset_at`, which would keep a *retired* rule alive and contradicts the
//!   acceptance test `rule_retire_is_soft`; the only reading consistent with both is `retired_ms > now`, which is
//!   what `now_ms` is for: a rule retired in the past is out, one scheduled to retire in the future is still in.)
//! - **`negative` ignores the watermark.** A reset forgets what was *inferred*; it must not forget what the author
//!   *refused*, or the extractor would re-derive it on the next pass. So every muted statement in view is reported.
//! - **Pinned traits and rules are never dropped by the cap.** Overflow drops the oldest `active` first. If pinned
//!   traits alone exceed 40 (or rules exceed 40) the context is larger than the cap rather than silently losing one;
//!   [`pin`] and [`add_rule`] refuse to take the set past the cap, so the app cannot get there by itself.
//! - **Mute wins over pin on the same trait** (a trait has one state; the author's latest act is the state).

use std::cmp::Ordering;

/// At most this many inferred traits (pinned + active) in the assembled context.
pub const MAX_TRAITS: usize = 40;
/// At most this many live rules in the assembled context.
pub const MAX_RULES: usize = 40;
/// `statement` / `rule_text` bound, in characters (`length()` in the schema's CHECK counts characters).
pub const MAX_TEXT_CHARS: usize = 280;
/// `priority` is bounded so it survives a round trip through a JavaScript number.
pub const MAX_PRIORITY: i64 = 1_000_000;

// ------------------------------------------------------------------------------------------------
// vocabularies (each is a `CHECK` list in `0004_taste.sql`)

/// `taste_traits.scope` / `author_rules.scope`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Global,
    Document,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Global => "global",
            Scope::Document => "document",
        }
    }

    pub fn from_sql(s: &str) -> Option<Self> {
        match s {
            "global" => Some(Scope::Global),
            "document" => Some(Scope::Document),
            _ => None,
        }
    }
}

/// `docs.taste_scope` (§4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocScope {
    Global,
    DocumentOnly,
    Excluded,
}

impl DocScope {
    pub const ALL: [DocScope; 3] = [DocScope::Global, DocScope::DocumentOnly, DocScope::Excluded];

    pub fn as_str(self) -> &'static str {
        match self {
            DocScope::Global => "global",
            DocScope::DocumentOnly => "document_only",
            DocScope::Excluded => "excluded",
        }
    }

    pub fn from_sql(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|d| d.as_str() == s)
    }
}

/// `taste_traits.state` (§2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraitState {
    Active,
    Pinned,
    Muted,
}

impl TraitState {
    pub fn as_str(self) -> &'static str {
        match self {
            TraitState::Active => "active",
            TraitState::Pinned => "pinned",
            TraitState::Muted => "muted",
        }
    }

    pub fn from_sql(s: &str) -> Option<Self> {
        match s {
            "active" => Some(TraitState::Active),
            "pinned" => Some(TraitState::Pinned),
            "muted" => Some(TraitState::Muted),
            _ => None,
        }
    }
}

// ------------------------------------------------------------------------------------------------
// rows

/// One `taste_traits` row. `evidence_json` is carried untouched: this module never rewrites it.
#[derive(Debug, Clone, PartialEq)]
pub struct Trait {
    pub trait_id: i64,
    pub scope: Scope,
    pub doc_id: Option<String>,
    pub statement: String,
    pub evidence_json: String,
    pub observed_from_tx: i64,
    pub observed_ms: i64,
    pub weight: f64,
    pub state: TraitState,
    pub state_ms: Option<i64>,
    pub model_id: String,
}

/// One `author_rules` row.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub rule_id: i64,
    pub scope: Scope,
    pub doc_id: Option<String>,
    pub rule_text: String,
    pub priority: i64,
    pub created_ms: i64,
    pub retired_ms: Option<i64>,
}

/// Everything `synthesize` needs to know about the document being viewed and the two watermarks.
#[derive(Debug, Clone, PartialEq)]
pub struct TasteSettings {
    /// The document whose profile this is. `None`: only global traits can ever be in view.
    pub doc_id: Option<String>,
    pub doc_scope: DocScope,
    /// `taste_settings` (`global`).`reset_at_ms`; `None` = never reset.
    pub global_reset_at_ms: Option<i64>,
    /// `taste_settings` (`document`).`reset_at_ms` for `doc_id`; `None` = never reset.
    pub doc_reset_at_ms: Option<i64>,
}

impl TasteSettings {
    /// A never-reset, `global`-scoped document: what a document with no rows reads as.
    pub fn fresh(doc_id: Option<&str>) -> Self {
        TasteSettings { doc_id: doc_id.map(str::to_owned), doc_scope: DocScope::Global, global_reset_at_ms: None, doc_reset_at_ms: None }
    }

    fn reset_at(&self, scope: Scope) -> Option<i64> {
        match scope {
            Scope::Global => self.global_reset_at_ms,
            Scope::Document => self.doc_reset_at_ms,
        }
    }

    /// Does an item of `scope` (belonging to `doc_id` when it is document-scoped) belong to this document's profile?
    /// `global`: global + this document's. `document_only`: this document's only. `excluded`: nothing (§4).
    pub fn in_view(&self, scope: Scope, doc_id: Option<&str>) -> bool {
        match (self.doc_scope, scope) {
            (DocScope::Excluded, _) => false,
            (DocScope::Global, Scope::Global) => true,
            (DocScope::DocumentOnly, Scope::Global) => false,
            (DocScope::Global | DocScope::DocumentOnly, Scope::Document) => {
                doc_id.is_some() && doc_id == self.doc_id.as_deref()
            }
        }
    }

    /// In view, observed after its scope's watermark, and not muted: in force (§3).
    fn is_in_force(&self, t: &Trait) -> bool {
        t.state != TraitState::Muted && self.is_current(t)
    }

    /// In view and observed after its scope's watermark (whatever its state).
    fn is_current(&self, t: &Trait) -> bool {
        self.in_view(t.scope, t.doc_id.as_deref()) && self.reset_at(t.scope).map_or(true, |r| t.observed_ms > r)
    }
}

// ------------------------------------------------------------------------------------------------
// synthesis

#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveTrait {
    pub trait_id: i64,
    pub statement: String,
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveRule {
    pub rule_id: i64,
    pub text: String,
    pub priority: i64,
}

/// A muted statement: excluded from the Main Agent's context, sent to Layer 3 as a negative constraint.
#[derive(Debug, Clone, PartialEq)]
pub struct NegativeTrait {
    pub trait_id: i64,
    pub statement: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct EffectiveProfile {
    /// Pinned first, then active; each by weight desc, then oldest, then lowest id.
    pub traits: Vec<EffectiveTrait>,
    /// By priority desc, then oldest, then lowest id.
    pub rules: Vec<EffectiveRule>,
    /// Muted traits in view, by id. Never in `traits`, whatever the input.
    pub negative: Vec<NegativeTrait>,
    /// Traits in force that the cap dropped. Always `omitted_ids.len()`; never a pinned trait.
    pub omitted: usize,
    pub omitted_ids: Vec<i64>,
}

fn weight_desc(a: f64, b: f64) -> Ordering {
    b.total_cmp(&a)
}

/// Pinned, then weight desc, then oldest, then id: the order the context is written in.
fn context_order(a: &Trait, b: &Trait) -> Ordering {
    (b.state == TraitState::Pinned)
        .cmp(&(a.state == TraitState::Pinned))
        .then_with(|| weight_desc(a.weight, b.weight))
        .then_with(|| a.observed_ms.cmp(&b.observed_ms))
        .then_with(|| a.trait_id.cmp(&b.trait_id))
}

/// Which `active` trait the cap drops first: the oldest, then the lighter, then the lower id.
fn drop_order(a: &Trait, b: &Trait) -> Ordering {
    a.observed_ms
        .cmp(&b.observed_ms)
        .then_with(|| a.weight.total_cmp(&b.weight))
        .then_with(|| a.trait_id.cmp(&b.trait_id))
}

/// A rule is live at `now_ms` unless it has been retired at or before it.
fn rule_is_live(r: &Rule, now_ms: i64) -> bool {
    r.retired_ms.map_or(true, |t| t > now_ms)
}

/// The effective profile. Total and deterministic: the same inputs give the same output regardless of input order.
pub fn synthesize(settings: &TasteSettings, traits: &[Trait], rules: &[Rule], now_ms: i64) -> EffectiveProfile {
    let mut negative: Vec<NegativeTrait> = traits
        .iter()
        .filter(|t| t.state == TraitState::Muted && settings.in_view(t.scope, t.doc_id.as_deref()))
        .map(|t| NegativeTrait { trait_id: t.trait_id, statement: t.statement.clone() })
        .collect();
    negative.sort_by_key(|n| n.trait_id);

    let mut pinned: Vec<&Trait> = Vec::new();
    let mut active: Vec<&Trait> = Vec::new();
    for t in traits.iter().filter(|t| settings.is_in_force(t)) {
        if t.state == TraitState::Pinned {
            pinned.push(t);
        } else {
            active.push(t);
        }
    }

    // Overflow drops the oldest `active` first, never a pinned trait.
    let room = MAX_TRAITS.saturating_sub(pinned.len());
    let mut omitted_ids = Vec::new();
    if active.len() > room {
        active.sort_by(|a, b| drop_order(a, b));
        let dropped = active.len() - room;
        omitted_ids = active.drain(..dropped).map(|t| t.trait_id).collect();
        omitted_ids.sort_unstable();
    }

    let mut kept: Vec<&Trait> = pinned.into_iter().chain(active).collect();
    kept.sort_by(|a, b| context_order(a, b));

    let mut live: Vec<&Rule> = rules
        .iter()
        .filter(|r| settings.in_view(r.scope, r.doc_id.as_deref()) && rule_is_live(r, now_ms))
        .collect();
    live.sort_by(|a, b| {
        b.priority.cmp(&a.priority).then_with(|| a.created_ms.cmp(&b.created_ms)).then_with(|| a.rule_id.cmp(&b.rule_id))
    });

    EffectiveProfile {
        traits: kept
            .into_iter()
            .map(|t| EffectiveTrait { trait_id: t.trait_id, statement: t.statement.clone(), pinned: t.state == TraitState::Pinned })
            .collect(),
        rules: live.into_iter().map(|r| EffectiveRule { rule_id: r.rule_id, text: r.rule_text.clone(), priority: r.priority }).collect(),
        negative,
        omitted: omitted_ids.len(),
        omitted_ids,
    }
}

// ------------------------------------------------------------------------------------------------
// resets

/// What a reset resets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResetTarget {
    Global,
    Document(String),
}

/// The complete write set of a reset. Both writes are timestamps; there is no delete in it, by construction.
/// The caller applies it with a `max` against any existing watermark (a reset never moves one backwards: a clock
/// that stepped back must not quietly un-reset the profile).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetPlan {
    /// `taste_settings.scope` / `doc_id` of the row to upsert.
    pub settings_scope: Scope,
    pub settings_doc_id: Option<String>,
    pub reset_at_ms: i64,
    /// A document reset is also mirrored into `docs.taste_reset_at` (§5 keeps the column); a global reset is not.
    pub mirror_to_docs: Option<String>,
}

pub fn reset_watermark(target: ResetTarget, at_ms: i64) -> ResetPlan {
    match target {
        ResetTarget::Global => ResetPlan { settings_scope: Scope::Global, settings_doc_id: None, reset_at_ms: at_ms, mirror_to_docs: None },
        ResetTarget::Document(doc) => ResetPlan {
            settings_scope: Scope::Document,
            settings_doc_id: Some(doc.clone()),
            reset_at_ms: at_ms,
            mirror_to_docs: Some(doc),
        },
    }
}

// ------------------------------------------------------------------------------------------------
// transitions

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TasteError {
    #[error("no such trait: {0}")]
    TraitNotFound(i64),
    #[error("no such rule: {0}")]
    RuleNotFound(i64),
    #[error("trait {0} belongs to a different scope than this document's profile")]
    CrossScope(i64),
    #[error("at most {max} {what} fit in the context; unpin or retire one first")]
    CapReached { what: &'static str, max: usize },
    #[error("the text is empty")]
    EmptyText,
    #[error("the text is longer than {MAX_TEXT_CHARS} characters")]
    TextTooLong,
    #[error("priority must be between -{MAX_PRIORITY} and {MAX_PRIORITY}")]
    PriorityRange,
    #[error("a document-scoped rule needs a document")]
    NoDocument,
}

/// A state change to write. `state_ms` is `Some(now)` for pinned/muted and `None` for active (the schema's
/// `CHECK ((state = 'active') = (state_ms IS NULL))` forces it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatePlan {
    pub trait_id: i64,
    pub state: TraitState,
    pub state_ms: Option<i64>,
}

/// Find the trait, and refuse one that is not part of this document's profile.
fn find<'a>(settings: &TasteSettings, traits: &'a [Trait], trait_id: i64) -> Result<&'a Trait, TasteError> {
    let t = traits.iter().find(|t| t.trait_id == trait_id).ok_or(TasteError::TraitNotFound(trait_id))?;
    if settings.in_view(t.scope, t.doc_id.as_deref()) {
        Ok(t)
    } else {
        Err(TasteError::CrossScope(trait_id))
    }
}

fn plan(t: &Trait, state: TraitState, now_ms: i64) -> Option<StatePlan> {
    (t.state != state).then_some(StatePlan {
        trait_id: t.trait_id,
        state,
        state_ms: (state != TraitState::Active).then_some(now_ms),
    })
}

/// Ratify a trait. Idempotent (`None` when already pinned). Refuses past [`MAX_TRAITS`] pinned traits in force.
pub fn pin(settings: &TasteSettings, traits: &[Trait], trait_id: i64, now_ms: i64) -> Result<Option<StatePlan>, TasteError> {
    let t = find(settings, traits, trait_id)?;
    if t.state == TraitState::Pinned {
        return Ok(None);
    }
    let pinned = traits.iter().filter(|o| o.state == TraitState::Pinned && settings.is_current(o)).count();
    if pinned >= MAX_TRAITS {
        return Err(TasteError::CapReached { what: "pinned traits", max: MAX_TRAITS });
    }
    Ok(plan(t, TraitState::Pinned, now_ms))
}

/// Pinned -> active. Idempotent: anything that is not pinned is left exactly as it is.
pub fn unpin(settings: &TasteSettings, traits: &[Trait], trait_id: i64, now_ms: i64) -> Result<Option<StatePlan>, TasteError> {
    let t = find(settings, traits, trait_id)?;
    Ok(if t.state == TraitState::Pinned { plan(t, TraitState::Active, now_ms) } else { None })
}

/// Reject a trait. Idempotent. Wins over a pin on the same trait: the row keeps its evidence, only its state moves.
pub fn mute(settings: &TasteSettings, traits: &[Trait], trait_id: i64, now_ms: i64) -> Result<Option<StatePlan>, TasteError> {
    let t = find(settings, traits, trait_id)?;
    Ok(plan(t, TraitState::Muted, now_ms))
}

/// Muted -> active. Idempotent: anything that is not muted is left exactly as it is.
pub fn unmute(settings: &TasteSettings, traits: &[Trait], trait_id: i64, now_ms: i64) -> Result<Option<StatePlan>, TasteError> {
    let t = find(settings, traits, trait_id)?;
    Ok(if t.state == TraitState::Muted { plan(t, TraitState::Active, now_ms) } else { None })
}

/// Move a trait to `target` by the matching transition. `Active` means "undo whichever of pin/mute is set".
pub fn set_state(
    settings: &TasteSettings,
    traits: &[Trait],
    trait_id: i64,
    target: TraitState,
    now_ms: i64,
) -> Result<Option<StatePlan>, TasteError> {
    match target {
        TraitState::Pinned => pin(settings, traits, trait_id, now_ms),
        TraitState::Muted => mute(settings, traits, trait_id, now_ms),
        TraitState::Active => {
            let t = find(settings, traits, trait_id)?;
            Ok(plan(t, TraitState::Active, now_ms))
        }
    }
}

// ------------------------------------------------------------------------------------------------
// rules

/// A rule ready to insert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRule {
    pub scope: Scope,
    pub doc_id: Option<String>,
    pub text: String,
    pub priority: i64,
    pub created_ms: i64,
}

/// Collapse every whitespace run (newlines included) to one space and trim: a rule is one line of prose, so it can
/// never forge a heading or a second instruction in the prompt it is pasted into.
pub fn normalize_text(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Validate and shape a new Author Rule. Refuses empty/over-long text, a document rule with no document, and a
/// set already holding [`MAX_RULES`] live rules in this document's view.
pub fn add_rule(
    settings: &TasteSettings,
    rules: &[Rule],
    scope: Scope,
    text: &str,
    priority: i64,
    now_ms: i64,
) -> Result<NewRule, TasteError> {
    let text = normalize_text(text);
    if text.is_empty() {
        return Err(TasteError::EmptyText);
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(TasteError::TextTooLong);
    }
    if !(-MAX_PRIORITY..=MAX_PRIORITY).contains(&priority) {
        return Err(TasteError::PriorityRange);
    }
    let doc_id = match scope {
        Scope::Global => None,
        Scope::Document => Some(settings.doc_id.clone().ok_or(TasteError::NoDocument)?),
    };
    // A rule is counted against the cap whatever the document's scope: it is the author's, and `excluded` can be undone.
    let live = rules
        .iter()
        .filter(|r| rule_is_live(r, now_ms))
        .filter(|r| match r.scope {
            Scope::Global => settings.doc_scope != DocScope::DocumentOnly,
            Scope::Document => r.doc_id.is_some() && r.doc_id == settings.doc_id,
        })
        .count();
    if live >= MAX_RULES {
        return Err(TasteError::CapReached { what: "rules", max: MAX_RULES });
    }
    Ok(NewRule { scope, doc_id, text, priority, created_ms: now_ms })
}

/// A soft retire: `retired_ms` is set, the row stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetirePlan {
    pub rule_id: i64,
    pub retired_ms: i64,
}

/// `None` when the rule is already retired (the first retirement time is kept).
pub fn retire_rule(rule: &Rule, now_ms: i64) -> Option<RetirePlan> {
    rule.retired_ms.is_none().then_some(RetirePlan { rule_id: rule.rule_id, retired_ms: now_ms })
}

// ------------------------------------------------------------------------------------------------
// evidence

/// What `taste_traits.evidence_json` points at (§5): pointers into history, never copies of it.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Deserialize, serde::Serialize)]
pub struct Evidence {
    #[serde(default)]
    pub lineage_ids: Vec<String>,
    #[serde(default)]
    pub tx_ranges: Vec<[i64; 2]>,
}

impl Evidence {
    /// Tolerant: a row whose JSON this build cannot read reads as no evidence here, and is never rewritten.
    pub fn parse(json: &str) -> Evidence {
        serde_json::from_str(json).unwrap_or_default()
    }

    /// Pointers the trait cites: the larger of the two parallel lists.
    pub fn count(&self) -> usize {
        self.lineage_ids.len().max(self.tx_ranges.len())
    }
}

#[cfg(test)]
include!("taste_tests.rs");
