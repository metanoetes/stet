//! Deterministic Active Mode runner guardrails (G1–G4) over scripted model transports.
//!
//! The runner keeps its live claim/card state in memory for this slice. It does not persist cards,
//! mutate a post body, or call a live model. The explicit manual whole-work sweep lives in
//! `manual_sweep.rs`; a live transport, persistence bridge and reanalysis scheduler remain WP4
//! work. The guardrail rules themselves are deterministic and exercised by the scripted tests here.
//!
//! - G1: cheap `NO_OP` gate; zero draft calls on no-op/failure/invalid reply.
//! - G2: one winner per burst, one in-flight claim per post, consumed claims never retry.
//! - G3: captured tx/text is checked before model work and before recording a proposal.
//! - G4: 3 unresolved cards/post, 90 s cooldown from a card's committed time, post-wide mute.

use std::collections::{BTreeMap, BTreeSet};

use super::active::{parse_active_reply, validate_active_card_against_ids, ActiveReply, CardDraft};
use super::recipe::{
    select_recipe_filtered, select_recipe_manual_filtered, ActiveProfile, Recipe, RecipeContext,
};

/// Effective per-dispatch profile and G4 limits (allowing per-model posture overrides).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunnerLimits {
    pub profile: ActiveProfile,
    pub comment_only: bool,
    pub card_budget: usize,
    pub cooldown_ms: i64,
}

/// At most three unresolved bot cards per post.
pub const CARD_BUDGET: usize = 3;
/// Automatic proposals on one post are muted for 90 seconds after any card is created.
pub const CARD_COOLDOWN_MS: i64 = 90_000;

/// The single winning claim for a burst, captured before any model call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveClaim {
    /// Selected winning recipe.
    pub recipe: Recipe,
    /// Profile that selected the recipe.
    pub profile: ActiveProfile,
    /// Post id.
    pub post_id: String,
    /// Target node id.
    pub node_id: String,
    /// Burst id.
    pub burst_id: i64,
    /// Captured committed post transaction.
    pub tx_id: i64,
    /// Exact target text captured at claim time.
    pub target_text: String,
    /// Lineage ids attached to the post that a card may cite.
    pub allowed_lineage_ids: BTreeSet<String>,
    /// Burst ids attached to the post that a card may cite.
    pub allowed_burst_ids: BTreeSet<i64>,
    /// Host wall-clock milliseconds captured for the G4 cooldown after this card.
    pub now_ms: i64,
}

/// Why an automatic arbitration did not acquire a claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaimOutcome {
    /// The claim is owned by the caller; call `execute_claim`.
    Claimed(ActiveClaim),
    /// All recipes declined under this profile.
    NoCandidate,
    /// Another claim for this post is still in flight.
    InFlight,
    /// This burst was already claimed (including an earlier NO_OP/failure).
    AlreadyClaimed {
        /// The recipe claimed first.
        recipe: Recipe,
    },
    /// A human dismissal muted automatic proposals for this post this session.
    Muted,
    /// Three unresolved cards already exist on the post.
    OverBudget,
    /// The last card on the post is within the 90-second automatic cooldown.
    Cooldown,
}

/// Exposed `NO_OP` reason and outcome for one run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    /// All deterministic predicates declined (no model call).
    NoCandidate,
    /// Another arbitration for this post is in flight.
    InFlight,
    /// This burst was already claimed (including an earlier NO_OP/failure).
    AlreadyClaimed {
        /// First winning recipe.
        recipe: Recipe,
    },
    /// A human dismissal muted automatic proposals for this post.
    Muted,
    /// Three unresolved cards exist for this post.
    OverBudget,
    /// The post is inside the committed-card cooldown.
    Cooldown,
    /// G1 cheap gate returned a valid `NO_OP`; no draft call was made.
    GateNoOp {
        /// The selected recipe.
        recipe: Recipe,
        /// Model reason.
        reason: String,
    },
    /// G1 gate transport failed/timed out; no draft call was made.
    GateFailed {
        /// The selected recipe.
        recipe: Recipe,
        /// Transport error.
        reason: String,
    },
    /// G1 gate reply was malformed or failed context validation; no draft call was made.
    GateRejected {
        /// The selected recipe.
        recipe: Recipe,
        /// Validation reason.
        reason: String,
    },
    /// G3 dropped the result because the post tx or target text changed.
    StaleTx {
        /// The selected recipe.
        recipe: Recipe,
    },
    /// G1 draft returned a valid `NO_OP`.
    DraftNoOp {
        /// The selected recipe.
        recipe: Recipe,
        /// Model reason.
        reason: String,
    },
    /// G1 draft transport failed.
    DraftFailed {
        /// The selected recipe.
        recipe: Recipe,
        /// Transport error.
        reason: String,
    },
    /// G1 draft reply failed structural/context validation.
    DraftRejected {
        /// The selected recipe.
        recipe: Recipe,
        /// Validation reason.
        reason: String,
    },
    /// A validated card is now an unresolved in-memory proposal.
    Proposed {
        /// The selected recipe.
        recipe: Recipe,
        /// Runner-assigned card id.
        card_id: u64,
    },
}

/// In-memory card state used by G4. Persistence is intentionally not implied by this struct.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerCard {
    /// Runner-assigned id.
    pub card_id: u64,
    /// Post id.
    pub post_id: String,
    /// Recipe that proposed it.
    pub recipe: Option<Recipe>,
    /// Time the card was created/observed (Unix ms).
    pub created_at_ms: i64,
    /// Whether this card remains unresolved (`proposed`).
    pub unresolved: bool,
    /// True when this card was dismissed by a human.
    pub dismissed: bool,
    /// Persistent `margin_cards.card_id` after the proposed card is stored, if any.
    pub external_id: Option<String>,
    /// Validated proposal from a live model path (not present for guardrail-only seeded rows).
    pub draft: Option<CardDraft>,
}

/// A single model-call request (gate or draft). The request is bounded evidence identity only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveModelRequest {
    /// Profile that selected the recipe.
    pub profile: ActiveProfile,
    /// Winning recipe.
    pub recipe: Recipe,
    /// Post id.
    pub post_id: String,
    /// Target node id.
    pub node_id: String,
    /// Burst id.
    pub burst_id: i64,
    /// Captured committed transaction.
    pub tx_id: i64,
    /// Exact target node text.
    pub target_text: String,
}

impl From<&ActiveClaim> for ActiveModelRequest {
    fn from(claim: &ActiveClaim) -> Self {
        Self {
            profile: claim.profile,
            recipe: claim.recipe,
            post_id: claim.post_id.clone(),
            node_id: claim.node_id.clone(),
            burst_id: claim.burst_id,
            tx_id: claim.tx_id,
            target_text: claim.target_text.clone(),
        }
    }
}

/// Scripted/model transport boundary for both stages.
pub trait ActiveModelTransport {
    /// Cheap gate call. It must return the single JSON reply object from `docs/ACTIVE_MODE.md` §5.
    fn gate(&mut self, request: &ActiveModelRequest) -> Result<String, String>;

    /// Stronger drafting call, woken only by a valid gate CARD verdict.
    fn draft(
        &mut self,
        request: &ActiveModelRequest,
        gate_card: &CardDraft,
    ) -> Result<String, String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct InFlightClaim {
    claim: ActiveClaim,
    gate_passed: bool,
}

/// Deterministic runner with session-local claims, cards, and post mutes.
#[derive(Clone, Debug)]
pub struct ActiveModeRunner {
    /// Current profile.
    pub profile: ActiveProfile,
    claims: BTreeMap<(String, i64), Recipe>,
    in_flight: BTreeMap<String, InFlightClaim>,
    cards: Vec<RunnerCard>,
    muted_posts: BTreeSet<String>,
    next_card_id: u64,
    /// Outcomes of `run_automatic` calls, including cheap `NO_OP` and rejected attempts.
    pub history: Vec<RunOutcome>,
}

impl ActiveModeRunner {
    /// Create a runner for `profile` (Summoned/drafting/revising).
    pub fn new(profile: ActiveProfile) -> Self {
        Self {
            profile,
            claims: BTreeMap::new(),
            in_flight: BTreeMap::new(),
            cards: Vec::new(),
            muted_posts: BTreeSet::new(),
            next_card_id: 1,
            history: Vec::new(),
        }
    }

    /// Current Active Mode profile.
    pub fn profile(&self) -> ActiveProfile {
        self.profile
    }

    /// Change profile without resetting session mute/claims/cooldown state.
    pub fn set_profile(&mut self, profile: ActiveProfile) {
        self.profile = profile;
    }

    /// Number of unresolved cards currently tracked for a post.
    pub fn unresolved_card_count(&self, post_id: &str) -> usize {
        self.cards
            .iter()
            .filter(|card| card.post_id == post_id && card.unresolved)
            .count()
    }

    /// Whether automatic proposals are muted for this post this session.
    pub fn is_muted(&self, post_id: &str) -> bool {
        self.muted_posts.contains(post_id)
    }

    /// The current in-flight claim for a post, if any.
    pub fn in_flight(&self, post_id: &str) -> Option<&ActiveClaim> {
        self.in_flight.get(post_id).map(|entry| &entry.claim)
    }

    /// All in-memory cards, useful to a future persistence bridge.
    pub fn cards(&self) -> &[RunnerCard] {
        &self.cards
    }

    /// Sync an already-persisted unresolved card into in-memory guardrail state. It is also used by
    /// tests to set up guardrail preconditions without a vault card table.
    pub fn note_unresolved_card(&mut self, post_id: &str, created_at_ms: i64) -> u64 {
        let card_id = self.next_card_id;
        self.next_card_id += 1;
        self.cards.push(RunnerCard {
            card_id,
            post_id: post_id.to_string(),
            recipe: None,
            created_at_ms,
            unresolved: true,
            dismissed: false,
            external_id: None,
            draft: None,
        });
        card_id
    }

    /// Seed guardrail state from one stored `MarginCard` row. The external id deduplicates repeated
    /// syncs. A previously resolved card still contributes its creation time to the 90-second
    /// cooldown; it is not treated as unresolved. A historical dismissed row does not create a
    /// session mute by itself (mute is current-session state). Returns the runner-local card id.
    pub fn observe_persistent_card(
        &mut self,
        external_id: &str,
        post_id: &str,
        created_at_ms: i64,
        unresolved: bool,
    ) -> u64 {
        if let Some(existing) = self
            .cards
            .iter()
            .find(|card| card.external_id.as_deref() == Some(external_id))
        {
            return existing.card_id;
        }
        let card_id = self.next_card_id;
        self.next_card_id += 1;
        self.cards.push(RunnerCard {
            card_id,
            post_id: post_id.to_string(),
            recipe: None,
            created_at_ms,
            unresolved,
            dismissed: false,
            external_id: Some(external_id.to_string()),
            draft: None,
        });
        card_id
    }

    /// Attach the persistent id after a proposed runner card has been written to `margin_cards`.
    pub fn link_persistent_card(&mut self, card_id: u64, external_id: &str) -> bool {
        if self
            .cards
            .iter()
            .any(|card| card.card_id != card_id && card.external_id.as_deref() == Some(external_id))
        {
            return false;
        }
        let Some(card) = self.cards.iter_mut().find(|card| card.card_id == card_id) else {
            return false;
        };
        card.external_id = Some(external_id.to_string());
        true
    }

    /// Sync a human resolution of a stored card back to the runner's session state. `dismissed`
    /// adds the post-wide mute; accepted/modified cards are simply no longer unresolved.
    pub fn mark_persistent_card_resolved(&mut self, external_id: &str, dismissed: bool) -> bool {
        let Some(card_id) = self
            .cards
            .iter()
            .find(|card| card.external_id.as_deref() == Some(external_id))
            .map(|card| card.card_id)
        else {
            return false;
        };
        if dismissed {
            self.dismiss_card(card_id)
        } else {
            self.resolve_card(card_id)
        }
    }

    /// The parsed proposal for a runner-local card id, once a gate+draft has been validated.
    pub fn card_draft(&self, card_id: u64) -> Option<&CardDraft> {
        self.cards
            .iter()
            .find(|card| card.card_id == card_id)
            .and_then(|card| card.draft.as_ref())
    }

    /// Mark a card resolved without muting the post.
    pub fn resolve_card(&mut self, card_id: u64) -> bool {
        let Some(card) = self.cards.iter_mut().find(|card| card.card_id == card_id) else {
            return false;
        };
        card.unresolved = false;
        true
    }

    /// Record a human dismissal: resolve the card and mute automatic proposals for the post for the
    /// rest of this session. This survives profile switches. Session state resets on app restart.
    pub fn dismiss_card(&mut self, card_id: u64) -> bool {
        let Some(index) = self.cards.iter().position(|card| card.card_id == card_id) else {
            return false;
        };
        let post_id = self.cards[index].post_id.clone();
        self.cards[index].unresolved = false;
        self.cards[index].dismissed = true;
        self.muted_posts.insert(post_id);
        true
    }

    /// Try to acquire the single automatic claim for this context. This is the G2 arbitration gate.
    pub fn claim_automatic(&mut self, context: &RecipeContext) -> ClaimOutcome {
        let limits = RunnerLimits {
            profile: self.profile,
            comment_only: false,
            card_budget: CARD_BUDGET,
            cooldown_ms: CARD_COOLDOWN_MS,
        };
        self.claim_internal(context, false, limits)
    }

    /// Explicit manual claim: profile gating is skipped (all five predicates are eligible), and a
    /// post-wide dismissal mute does not block the human-requested sweep. Claim, in-flight,
    /// budget, cooldown and all pre-model checks still apply.
    pub fn claim_manual(&mut self, context: &RecipeContext) -> ClaimOutcome {
        let limits = RunnerLimits {
            profile: self.profile,
            comment_only: false,
            card_budget: CARD_BUDGET,
            cooldown_ms: CARD_COOLDOWN_MS,
        };
        self.claim_internal(context, true, limits)
    }

    fn claim_internal(
        &mut self,
        context: &RecipeContext,
        manual: bool,
        limits: RunnerLimits,
    ) -> ClaimOutcome {
        if self.in_flight.contains_key(&context.post_id) {
            return ClaimOutcome::InFlight;
        }
        if let Some(recipe) = self
            .claims
            .get(&(context.post_id.clone(), context.burst.burst_id.unwrap_or(0)))
        {
            return ClaimOutcome::AlreadyClaimed { recipe: *recipe };
        }
        let recipe = match if manual {
            select_recipe_manual_filtered(context, limits.comment_only)
        } else {
            select_recipe_filtered(context, limits.profile, limits.comment_only)
        } {
            Some(recipe) => recipe,
            None => return ClaimOutcome::NoCandidate,
        };
        if !manual && self.muted_posts.contains(&context.post_id) {
            return ClaimOutcome::Muted;
        }
        let effective_budget = limits.card_budget.clamp(1, CARD_BUDGET);
        if self.unresolved_card_count(&context.post_id) >= effective_budget {
            return ClaimOutcome::OverBudget;
        }
        let effective_cooldown = limits.cooldown_ms.max(0);
        if let Some(last) = self
            .cards
            .iter()
            .filter(|card| card.post_id == context.post_id)
            .map(|card| card.created_at_ms)
            .max()
        {
            if context.now_ms.saturating_sub(last) < effective_cooldown {
                return ClaimOutcome::Cooldown;
            }
        }
        let Some(target_text) = context.current_text.clone() else {
            return ClaimOutcome::NoCandidate;
        };
        let Some(burst_id) = context.burst.burst_id else {
            return ClaimOutcome::NoCandidate;
        };
        let mut allowed_lineage_ids = BTreeSet::new();
        let mut allowed_burst_ids = BTreeSet::new();
        allowed_burst_ids.insert(burst_id);
        for row in &context.lineage {
            allowed_lineage_ids.insert(row.lineage_id.clone());
            allowed_burst_ids.insert(row.burst_id);
        }
        let claim = ActiveClaim {
            recipe,
            profile: limits.profile,
            post_id: context.post_id.clone(),
            node_id: context.node_id.clone(),
            burst_id,
            tx_id: context.current_tx_id,
            target_text,
            allowed_lineage_ids,
            allowed_burst_ids,
            now_ms: context.now_ms,
        };
        self.claims
            .insert((context.post_id.clone(), burst_id), recipe);
        self.in_flight.insert(
            context.post_id.clone(),
            InFlightClaim {
                claim: claim.clone(),
                gate_passed: false,
            },
        );
        ClaimOutcome::Claimed(claim)
    }

    fn map_unclaimed(outcome: ClaimOutcome) -> Result<ActiveClaim, RunOutcome> {
        match outcome {
            ClaimOutcome::Claimed(claim) => Ok(claim),
            ClaimOutcome::NoCandidate => Err(RunOutcome::NoCandidate),
            ClaimOutcome::InFlight => Err(RunOutcome::InFlight),
            ClaimOutcome::AlreadyClaimed { recipe } => Err(RunOutcome::AlreadyClaimed { recipe }),
            ClaimOutcome::Muted => Err(RunOutcome::Muted),
            ClaimOutcome::OverBudget => Err(RunOutcome::OverBudget),
            ClaimOutcome::Cooldown => Err(RunOutcome::Cooldown),
        }
    }

    fn check_in_flight(
        &self,
        claim: &ActiveClaim,
        expect_gate_passed: bool,
    ) -> Result<(), RunOutcome> {
        match self.in_flight.get(&claim.post_id) {
            Some(entry) if entry.claim == *claim && entry.gate_passed == expect_gate_passed => {
                Ok(())
            }
            Some(_) => Err(RunOutcome::InFlight),
            None => {
                if let Some(recipe) = self
                    .claims
                    .get(&(claim.post_id.clone(), claim.burst_id))
                    .copied()
                {
                    Err(RunOutcome::AlreadyClaimed { recipe })
                } else {
                    Err(RunOutcome::StaleTx {
                        recipe: claim.recipe,
                    })
                }
            }
        }
    }

    /// Phase 1 (automatic): acquire a burst claim via G2/G4 and run the pre-gate G3 freshness check.
    ///
    /// If the target `(tx_id, text)` is already stale, the in-flight lock is cleared while the
    /// burst claim stays consumed (G2: never retry).
    pub fn prepare_automatic(
        &mut self,
        context: &RecipeContext,
        current: (i64, Option<String>),
    ) -> Result<ActiveClaim, RunOutcome> {
        let claim = Self::map_unclaimed(self.claim_automatic(context))?;
        self.prepare_claim(claim, current)
    }

    /// Phase 1 (automatic) with explicit per-model profile and G4 limits.
    pub fn prepare_automatic_with_limits(
        &mut self,
        context: &RecipeContext,
        current: (i64, Option<String>),
        limits: RunnerLimits,
    ) -> Result<ActiveClaim, RunOutcome> {
        let claim = Self::map_unclaimed(self.claim_internal(context, false, limits))?;
        self.prepare_claim(claim, current)
    }

    /// Phase 1 (manual): acquire a manual claim (skipping profile gating and session mute) and run
    /// the pre-gate G3 freshness check.
    ///
    /// On stale target state, clears `in_flight` while keeping the burst claim consumed.
    pub fn prepare_manual(
        &mut self,
        context: &RecipeContext,
        current: (i64, Option<String>),
    ) -> Result<ActiveClaim, RunOutcome> {
        let claim = Self::map_unclaimed(self.claim_manual(context))?;
        self.prepare_claim(claim, current)
    }

    /// Phase 1 (manual) with explicit per-model `comment_only` and G4 limits.
    pub fn prepare_manual_with_limits(
        &mut self,
        context: &RecipeContext,
        current: (i64, Option<String>),
        limits: RunnerLimits,
    ) -> Result<ActiveClaim, RunOutcome> {
        let claim = Self::map_unclaimed(self.claim_internal(context, true, limits))?;
        self.prepare_claim(claim, current)
    }

    /// Pre-gate G3 freshness check for an already-acquired claim.
    ///
    /// On stale target state, clears `in_flight` while keeping the burst claim consumed.
    pub fn prepare_claim(
        &mut self,
        claim: ActiveClaim,
        current: (i64, Option<String>),
    ) -> Result<ActiveClaim, RunOutcome> {
        self.check_in_flight(&claim, false)?;
        if !target_is_current(&claim, current) {
            self.in_flight.remove(&claim.post_id);
            return Err(RunOutcome::StaleTx {
                recipe: claim.recipe,
            });
        }
        Ok(claim)
    }

    /// Phase 2: validate a raw gate reply (or transport error) against G1 and run the post-gate G3
    /// freshness check.
    ///
    /// On success, keeps the claim in flight for the draft phase and returns the validated gate
    /// `CardDraft`. On any failure, NO_OP, rejection, or stale target, clears `in_flight` (keeping
    /// the burst claim consumed) and returns the corresponding `RunOutcome`.
    pub fn complete_gate(
        &mut self,
        claim: &ActiveClaim,
        gate_reply: Result<&str, &str>,
        current: (i64, Option<String>),
    ) -> Result<CardDraft, RunOutcome> {
        let mut current_once = Some(current);
        self.complete_gate_with(claim, gate_reply, &mut || {
            current_once
                .take()
                .expect("post-gate G3 check runs at most once")
        })
    }

    fn complete_gate_with(
        &mut self,
        claim: &ActiveClaim,
        gate_reply: Result<&str, &str>,
        current: &mut dyn FnMut() -> (i64, Option<String>),
    ) -> Result<CardDraft, RunOutcome> {
        self.check_in_flight(claim, false)?;
        let gate_raw = match gate_reply {
            Ok(raw) => raw,
            Err(reason) => {
                self.in_flight.remove(&claim.post_id);
                return Err(RunOutcome::GateFailed {
                    recipe: claim.recipe,
                    reason: reason.to_string(),
                });
            }
        };
        let gate_card = match parse_active_reply(gate_raw) {
            Ok(ActiveReply::NoOp { reason }) => {
                self.in_flight.remove(&claim.post_id);
                return Err(RunOutcome::GateNoOp {
                    recipe: claim.recipe,
                    reason,
                });
            }
            Ok(ActiveReply::Card(card)) => card,
            Err(error) => {
                self.in_flight.remove(&claim.post_id);
                return Err(RunOutcome::GateRejected {
                    recipe: claim.recipe,
                    reason: error.to_string(),
                });
            }
        };
        if let Err(error) = validate_active_card_against_ids(
            &gate_card,
            &claim.node_id,
            &claim.target_text,
            &claim.allowed_lineage_ids,
            &claim.allowed_burst_ids,
        ) {
            self.in_flight.remove(&claim.post_id);
            return Err(RunOutcome::GateRejected {
                recipe: claim.recipe,
                reason: error.to_string(),
            });
        }
        // G3: re-check after the gate and immediately before sending to the drafting model.
        if !target_is_current(claim, current()) {
            self.in_flight.remove(&claim.post_id);
            return Err(RunOutcome::StaleTx {
                recipe: claim.recipe,
            });
        }
        if let Some(entry) = self.in_flight.get_mut(&claim.post_id) {
            entry.gate_passed = true;
        }
        Ok(gate_card)
    }

    /// Phase 3: validate a raw draft reply (or transport error), run the final G3 freshness check,
    /// register the `RunnerCard`, and clear `in_flight`.
    ///
    /// Requires the claim to have passed `complete_gate` first. On any failure, NO_OP, rejection,
    /// or stale target, clears `in_flight` without registering a card (keeping the burst claim
    /// consumed).
    pub fn complete_draft(
        &mut self,
        claim: &ActiveClaim,
        draft_reply: Result<&str, &str>,
        current: (i64, Option<String>),
    ) -> RunOutcome {
        let mut current_once = Some(current);
        self.complete_draft_with(claim, draft_reply, &mut || {
            current_once
                .take()
                .expect("post-draft G3 check runs at most once")
        })
    }

    fn complete_draft_with(
        &mut self,
        claim: &ActiveClaim,
        draft_reply: Result<&str, &str>,
        current: &mut dyn FnMut() -> (i64, Option<String>),
    ) -> RunOutcome {
        if let Err(outcome) = self.check_in_flight(claim, true) {
            return outcome;
        }
        let draft_raw = match draft_reply {
            Ok(raw) => raw,
            Err(reason) => {
                self.in_flight.remove(&claim.post_id);
                return RunOutcome::DraftFailed {
                    recipe: claim.recipe,
                    reason: reason.to_string(),
                };
            }
        };
        let card = match parse_active_reply(draft_raw) {
            Ok(ActiveReply::NoOp { reason }) => {
                self.in_flight.remove(&claim.post_id);
                return RunOutcome::DraftNoOp {
                    recipe: claim.recipe,
                    reason,
                };
            }
            Ok(ActiveReply::Card(card)) => card,
            Err(error) => {
                self.in_flight.remove(&claim.post_id);
                return RunOutcome::DraftRejected {
                    recipe: claim.recipe,
                    reason: error.to_string(),
                };
            }
        };
        if let Err(error) = validate_active_card_against_ids(
            &card,
            &claim.node_id,
            &claim.target_text,
            &claim.allowed_lineage_ids,
            &claim.allowed_burst_ids,
        ) {
            self.in_flight.remove(&claim.post_id);
            return RunOutcome::DraftRejected {
                recipe: claim.recipe,
                reason: error.to_string(),
            };
        }
        // G3 again: never record a proposal against moved text/tx.
        if !target_is_current(claim, current()) {
            self.in_flight.remove(&claim.post_id);
            return RunOutcome::StaleTx {
                recipe: claim.recipe,
            };
        }
        let card_id = self.next_card_id;
        self.next_card_id += 1;
        self.cards.push(RunnerCard {
            card_id,
            post_id: claim.post_id.clone(),
            recipe: Some(claim.recipe),
            created_at_ms: claim.now_ms,
            unresolved: true,
            dismissed: false,
            external_id: None,
            draft: Some(card),
        });
        self.in_flight.remove(&claim.post_id);
        RunOutcome::Proposed {
            recipe: claim.recipe,
            card_id,
        }
    }

    /// Clear `in_flight` for an active claim after a transport abort or cancellation while keeping
    /// the burst claim consumed (G2: never retry).
    ///
    /// Returns `true` if `claim` matched the active in-flight entry and was removed.
    pub fn abort_claim(&mut self, claim: &ActiveClaim) -> bool {
        let matches = self
            .in_flight
            .get(&claim.post_id)
            .is_some_and(|entry| entry.claim == *claim);
        if matches {
            self.in_flight.remove(&claim.post_id);
            true
        } else {
            false
        }
    }

    /// Run the G1 gate, G3 stale checks, and draft pass for an already-acquired claim.
    ///
    /// `current` returns the live `(tx_id, node_text)` for the target node. It is called before the
    /// gate call, after a gate CARD, and before recording a draft card. Any mismatch yields
    /// `StaleTx` and no card.
    pub fn execute_claim(
        &mut self,
        claim: ActiveClaim,
        transport: &mut dyn ActiveModelTransport,
        current: &mut dyn FnMut() -> (i64, Option<String>),
    ) -> RunOutcome {
        let claim = match self.prepare_claim(claim, current()) {
            Ok(claim) => claim,
            Err(outcome) => return outcome,
        };
        let request = ActiveModelRequest::from(&claim);
        let gate_raw = transport.gate(&request);
        let gate_card = match self.complete_gate_with(
            &claim,
            gate_raw.as_deref().map_err(String::as_str),
            current,
        ) {
            Ok(card) => card,
            Err(outcome) => return outcome,
        };
        let draft_raw = transport.draft(&request, &gate_card);
        self.complete_draft_with(
            &claim,
            draft_raw.as_deref().map_err(String::as_str),
            current,
        )
    }

    /// Acquire a claim and run the complete gate→draft guardrail path in one synchronous call.
    pub fn run_automatic(
        &mut self,
        context: &RecipeContext,
        transport: &mut dyn ActiveModelTransport,
        current: &mut dyn FnMut() -> (i64, Option<String>),
    ) -> RunOutcome {
        let outcome = match Self::map_unclaimed(self.claim_automatic(context)) {
            Ok(claim) => self.execute_claim(claim, transport, current),
            Err(outcome) => outcome,
        };
        self.history.push(outcome.clone());
        outcome
    }

    /// Manual-sweep equivalent of `run_automatic`: ignores profile gating and the post mute, uses
    /// all five recipes, and still enforces claim/in-flight/budget/cooldown/stale/reply guardrails.
    pub fn run_manual_candidate(
        &mut self,
        context: &RecipeContext,
        transport: &mut dyn ActiveModelTransport,
        current: &mut dyn FnMut() -> (i64, Option<String>),
    ) -> RunOutcome {
        let outcome = match Self::map_unclaimed(self.claim_manual(context)) {
            Ok(claim) => self.execute_claim(claim, transport, current),
            Err(outcome) => outcome,
        };
        self.history.push(outcome.clone());
        outcome
    }
}

fn target_is_current(claim: &ActiveClaim, current: (i64, Option<String>)) -> bool {
    current.0 == claim.tx_id && current.1.as_deref() == Some(claim.target_text.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lineage::manual_sweep::{run_manual_sweep, ManualSweep, SweepOutcome};
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    struct Scripted {
        gates: Vec<Result<String, String>>,
        drafts: Vec<Result<String, String>>,
        gate_calls: usize,
        draft_calls: usize,
    }

    impl Scripted {
        fn new(gates: Vec<Result<String, String>>, drafts: Vec<Result<String, String>>) -> Self {
            Self {
                gates,
                drafts,
                gate_calls: 0,
                draft_calls: 0,
            }
        }
    }

    impl ActiveModelTransport for Scripted {
        fn gate(&mut self, _request: &ActiveModelRequest) -> Result<String, String> {
            let index = self.gate_calls.min(self.gates.len().saturating_sub(1));
            self.gate_calls += 1;
            self.gates[index].clone()
        }

        fn draft(
            &mut self,
            _request: &ActiveModelRequest,
            _gate_card: &CardDraft,
        ) -> Result<String, String> {
            let index = self.draft_calls.min(self.drafts.len().saturating_sub(1));
            self.draft_calls += 1;
            self.drafts[index].clone()
        }
    }

    struct FlipTransport {
        state: Rc<RefCell<(i64, Option<String>)>>,
        flip_tx_on_gate: bool,
        flip_text_on_draft: bool,
        gate_calls: usize,
        draft_calls: usize,
    }

    impl ActiveModelTransport for FlipTransport {
        fn gate(&mut self, _request: &ActiveModelRequest) -> Result<String, String> {
            self.gate_calls += 1;
            if self.flip_tx_on_gate {
                self.state.borrow_mut().0 += 1;
            }
            Ok(comment_json("gate"))
        }

        fn draft(
            &mut self,
            _request: &ActiveModelRequest,
            _gate_card: &CardDraft,
        ) -> Result<String, String> {
            self.draft_calls += 1;
            if self.flip_text_on_draft {
                self.state.borrow_mut().1 = Some("Changed".into());
            }
            Ok(comment_json("draft"))
        }
    }

    fn comment_json_for_node(node_id: &str, text: &str) -> String {
        serde_json::json!({
            "action": "CARD",
            "card": {
                "kind": "comment",
                "target_node_id": node_id,
                "body": "A short note.",
                "rationale": text,
                "evidence": {"lineage_ids": [], "burst_ids": []}
            }
        })
        .to_string()
    }

    fn comment_json(text: &str) -> String {
        comment_json_for_node("n_one", text)
    }

    struct AlwaysCard {
        gate_calls: usize,
        draft_calls: usize,
    }

    impl ActiveModelTransport for AlwaysCard {
        fn gate(&mut self, request: &ActiveModelRequest) -> Result<String, String> {
            self.gate_calls += 1;
            Ok(comment_json_for_node(&request.node_id, "gate"))
        }

        fn draft(
            &mut self,
            request: &ActiveModelRequest,
            _gate_card: &CardDraft,
        ) -> Result<String, String> {
            self.draft_calls += 1;
            Ok(comment_json_for_node(&request.node_id, "draft"))
        }
    }

    fn context() -> RecipeContext {
        let burst: crate::burst::DiffSnapshot = serde_json::from_value(serde_json::json!({
            "schema": "stet.burst.v1", "burst_id": 1, "post_id": "p_one", "node_id": "n_one",
            "tx_first": null, "tx_last": 9, "t_start_hw_us": 1000000, "t_end_hw_us": 2000000,
            "close_reason": "big_delete", "chars_inserted": 0, "chars_deleted": 30,
            "del_ins_ratio": null, "rewrite_count": 0, "undo_count": 0, "redo_count": 0,
            "undo_redo_oscillations": 0,
            "dwell": {"n":0,"min_us":null,"p50_us":null,"p95_us":null,"max_us":null},
            "flight": {"n":0,"min_us":null,"p50_us":null,"p95_us":null,"max_us":null},
            "rollover_count": 0, "rollover_rate": null, "rhythm_breaks": 0,
            "stall_gaps": 0, "max_gap_us": 0, "high_friction": false,
            "thresholds": {"pause_us":4000000,"big_delete_chars":20,"rewrite_window_us":600000000,
              "stall_gap_us":1500000,"rhythm_break_floor_us":500000,"rhythm_break_factor":2,
              "high_friction_min_chars_inserted":40,"high_friction_del_ins_ratio":0.5,
              "high_friction_rewrite_count":3,"high_friction_oscillations":2,
              "high_friction_rhythm_breaks":3,"high_friction_stall_gaps":2}
        }))
        .unwrap();
        let mut context = RecipeContext::new("p_one", "n_one", &burst);
        context.current_text = Some("Now".into());
        context.current_tx_id = 9;
        context.now_ms = 1_000_000;
        context
    }

    fn sweep_context(index: usize) -> RecipeContext {
        let mut context = context();
        let node_id = format!("n_{index}");
        context.node_id = node_id.clone();
        context.current_text = Some(format!("Now {index}"));
        context.burst.node_id = Some(node_id);
        context.burst.burst_id = Some(100 + index as i64);
        context.now_ms = 1_000_000 + index as i64 * 90_000;
        context
    }

    fn sweep_current(context: &RecipeContext) -> (i64, Option<String>) {
        (context.current_tx_id, context.current_text.clone())
    }

    #[test]
    fn automatic_claim_is_single_winner_and_gate_noop_consumes_burst() {
        let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
        let context = context();
        let gate = r#"{"action":"NO_OP","reason":"thin evidence"}"#.to_string();
        let mut transport = Scripted::new(vec![Ok(gate)], vec![Ok(comment_json("draft"))]);
        let mut current = || (9, Some("Now".to_string()));
        let outcome = runner.run_automatic(&context, &mut transport, &mut current);
        assert_eq!(
            outcome,
            RunOutcome::GateNoOp {
                recipe: Recipe::CutCheck,
                reason: "thin evidence".into()
            }
        );
        assert_eq!(transport.gate_calls, 1);
        assert_eq!(transport.draft_calls, 0);
        assert_eq!(runner.in_flight("p_one"), None);
        let again = runner.run_automatic(&context, &mut transport, &mut current);
        assert_eq!(
            again,
            RunOutcome::AlreadyClaimed {
                recipe: Recipe::CutCheck
            }
        );
        assert_eq!(transport.gate_calls, 1, "a consumed burst is never retried");
    }

    #[test]
    fn gate_error_timeout_and_malformed_reply_never_call_draft() {
        for gate in [
            Err("timeout".to_string()),
            Ok("not json".to_string()),
            Err("transport down".to_string()),
        ] {
            let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
            let mut transport = Scripted::new(vec![gate], vec![Ok(comment_json("draft"))]);
            let context = context();
            let mut current = || (9, Some("Now".to_string()));
            let outcome = runner.run_automatic(&context, &mut transport, &mut current);
            assert!(matches!(
                outcome,
                RunOutcome::GateFailed { .. } | RunOutcome::GateRejected { .. }
            ));
            assert_eq!(transport.gate_calls, 1);
            assert_eq!(transport.draft_calls, 0);
        }
    }

    #[test]
    fn stale_tx_or_text_drops_after_gate_and_after_draft() {
        // Stale before the gate is sent: zero model calls.
        let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
        let context = context();
        let mut transport = Scripted::new(
            vec![Ok(comment_json("gate"))],
            vec![Ok(comment_json("draft"))],
        );
        let mut current = || (10, Some("Now".to_string()));
        let outcome = runner.run_automatic(&context, &mut transport, &mut current);
        assert_eq!(
            outcome,
            RunOutcome::StaleTx {
                recipe: Recipe::CutCheck
            }
        );
        assert_eq!(
            transport.gate_calls, 0,
            "stale before gate sends no model call"
        );

        // A write while the gate is in flight: the post tx moves during gate, so no draft call.
        let state = Rc::new(RefCell::new((9, Some("Now".to_string()))));
        let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
        let mut transport = FlipTransport {
            state: state.clone(),
            flip_tx_on_gate: true,
            flip_text_on_draft: false,
            gate_calls: 0,
            draft_calls: 0,
        };
        let mut current = {
            let state = state.clone();
            move || state.borrow().clone()
        };
        let outcome = runner.run_automatic(&context, &mut transport, &mut current);
        assert_eq!(
            outcome,
            RunOutcome::StaleTx {
                recipe: Recipe::CutCheck
            }
        );
        assert_eq!(transport.gate_calls, 1);
        assert_eq!(transport.draft_calls, 0);
        assert_eq!(runner.unresolved_card_count("p_one"), 0);

        // A write while the draft is in flight: the node text moves during draft, so the validated
        // result is dropped instead of becoming a card.
        let state = Rc::new(RefCell::new((9, Some("Now".to_string()))));
        let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
        let mut transport = FlipTransport {
            state: state.clone(),
            flip_tx_on_gate: false,
            flip_text_on_draft: true,
            gate_calls: 0,
            draft_calls: 0,
        };
        let mut current = {
            let state = state.clone();
            move || state.borrow().clone()
        };
        let outcome = runner.run_automatic(&context, &mut transport, &mut current);
        assert_eq!(
            outcome,
            RunOutcome::StaleTx {
                recipe: Recipe::CutCheck
            }
        );
        assert_eq!(transport.gate_calls, 1);
        assert_eq!(transport.draft_calls, 1);
        assert_eq!(runner.unresolved_card_count("p_one"), 0);

        // A claim acquired and not yet executed blocks a second arbitration for the same post.
        let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
        assert!(matches!(
            runner.claim_automatic(&context),
            ClaimOutcome::Claimed(_)
        ));
        assert_eq!(runner.claim_automatic(&context), ClaimOutcome::InFlight);
    }

    #[test]
    fn budget_cooldown_and_dismissal_mute_are_enforced() {
        let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
        let mut context = context();
        let first = runner.note_unresolved_card("p_one", 1_000_000);
        let second = runner.note_unresolved_card("p_one", 1_000_000);
        let third = runner.note_unresolved_card("p_one", 1_000_000);
        assert!(runner
            .claim_automatic(&context)
            .eq(&ClaimOutcome::OverBudget));
        runner.resolve_card(first);
        runner.resolve_card(second);
        runner.resolve_card(third);
        context.now_ms = 1_050_000;
        let cooldown = runner.note_unresolved_card("p_one", 1_000_000);
        runner.resolve_card(cooldown);
        assert!(matches!(
            runner.claim_automatic(&context),
            ClaimOutcome::Cooldown
        ));
        context.now_ms = 1_100_000; // >= 90 s after latest card
        let claimed = runner.claim_automatic(&context);
        assert!(matches!(claimed, ClaimOutcome::Claimed(_)));
        drop(runner);

        // A dismissal mutes the whole post, including after a profile switch.
        let mut muted_runner = ActiveModeRunner::new(ActiveProfile::Revising);
        let dismissed = muted_runner.note_unresolved_card("p_one", 1_000_000);
        muted_runner.dismiss_card(dismissed);
        muted_runner.set_profile(ActiveProfile::Drafting);
        assert!(muted_runner.is_muted("p_one"));
        let mut muted_context = context;
        muted_context.now_ms = 2_000_000;
        muted_context.burst.high_friction = true;
        muted_context.burst.rewrite_count = 3;
        muted_context.burst.chars_deleted = 0;
        assert_eq!(
            muted_runner.claim_automatic(&muted_context),
            ClaimOutcome::Muted
        );
    }

    #[test]
    fn a_lively_drafting_script_with_no_high_friction_bursts_yields_zero_cards() {
        let mut runner = ActiveModeRunner::new(ActiveProfile::Drafting);
        for index in 0..200_i64 {
            let mut context = context();
            context.burst.high_friction = false;
            context.now_ms = index * 1_000;
            let mut transport = Scripted::new(Vec::new(), Vec::new());
            let mut current = || (9, Some("Now".to_string()));
            assert_eq!(
                runner.run_automatic(&context, &mut transport, &mut current),
                RunOutcome::NoCandidate
            );
            assert_eq!(transport.gate_calls, 0);
            assert_eq!(transport.draft_calls, 0);
        }
        assert_eq!(runner.cards().len(), 0);
    }

    #[test]
    fn drafting_profile_reaches_only_its_two_protected_flow_recipes_through_the_runner() {
        // CutCheck is armed but Drafting is not allowed to reach a higher-precedence recipe.
        let mut forbidden = context();
        forbidden.burst.high_friction = true;
        let mut runner = ActiveModeRunner::new(ActiveProfile::Drafting);
        assert_eq!(
            runner.claim_automatic(&forbidden),
            ClaimOutcome::NoCandidate
        );

        let mut loop_context = forbidden.clone();
        loop_context.burst.chars_deleted = 0;
        loop_context.burst.rewrite_count = 3;
        let mut runner = ActiveModeRunner::new(ActiveProfile::Drafting);
        match runner.claim_automatic(&loop_context) {
            ClaimOutcome::Claimed(claim) => assert_eq!(claim.recipe, Recipe::LoopBreaker),
            other => panic!("expected loop_breaker, got {other:?}"),
        }

        let mut stall_context = context();
        stall_context.burst.high_friction = true;
        stall_context.burst.chars_deleted = 0;
        stall_context.burst.close_reason = crate::burst::CloseReason::Pause;
        stall_context.burst.t_end_hw_us = 1_000_000;
        stall_context.now_hw_us = 30_000_000;
        let mut runner = ActiveModeRunner::new(ActiveProfile::Drafting);
        match runner.claim_automatic(&stall_context) {
            ClaimOutcome::Claimed(claim) => assert_eq!(claim.recipe, Recipe::StallBridge),
            other => panic!("expected stall_bridge, got {other:?}"),
        }
    }

    #[test]
    fn manual_sweep_pauses_at_budget_then_resumes_to_the_five_card_cap() {
        let contexts: Vec<_> = (0..6).map(sweep_context).collect();
        let mut runner = ActiveModeRunner::new(ActiveProfile::Summoned);
        let mut sweep = ManualSweep::default();
        let mut transport = AlwaysCard {
            gate_calls: 0,
            draft_calls: 0,
        };
        let mut current = sweep_current;
        let mut never_cancel = || false;
        let first = run_manual_sweep(
            &mut sweep,
            &contexts,
            &mut runner,
            &mut transport,
            &mut current,
            &mut never_cancel,
        );
        assert_eq!(
            first,
            SweepOutcome::BudgetPaused {
                next_index: 3,
                cards_created: 3
            }
        );
        assert_eq!(sweep.created_card_ids.len(), 3);
        assert_eq!(runner.unresolved_card_count("p_one"), 3);

        let created = sweep.created_card_ids.clone();
        for card_id in created {
            assert!(runner.resolve_card(card_id));
        }
        assert_eq!(runner.unresolved_card_count("p_one"), 0);
        let resumed = run_manual_sweep(
            &mut sweep,
            &contexts,
            &mut runner,
            &mut transport,
            &mut current,
            &mut never_cancel,
        );
        assert_eq!(resumed, SweepOutcome::CapReached { cards_created: 5 });
        assert_eq!(
            sweep.next_index, 5,
            "the sixth context is beyond the 5-card cap"
        );
        assert_eq!(sweep.created_card_ids.len(), 5);
        assert_eq!(runner.unresolved_card_count("p_one"), 2);
    }

    #[test]
    fn manual_sweep_is_one_card_per_node_and_can_cancel_mid_sweep() {
        let mut duplicate = sweep_context(1);
        duplicate.node_id = "n_0".into();
        duplicate.current_text = Some("Now 0".into());
        duplicate.burst.node_id = Some("n_0".into());
        let contexts = vec![sweep_context(0), duplicate];
        let mut runner = ActiveModeRunner::new(ActiveProfile::Summoned);
        let mut sweep = ManualSweep::default();
        let mut transport = AlwaysCard {
            gate_calls: 0,
            draft_calls: 0,
        };
        let mut current = sweep_current;
        let mut never_cancel = || false;
        let outcome = run_manual_sweep(
            &mut sweep,
            &contexts,
            &mut runner,
            &mut transport,
            &mut current,
            &mut never_cancel,
        );
        assert_eq!(outcome, SweepOutcome::Completed { cards_created: 1 });
        assert_eq!(runner.unresolved_card_count("p_one"), 1);

        let contexts: Vec<_> = (0..5).map(sweep_context).collect();
        let mut runner = ActiveModeRunner::new(ActiveProfile::Summoned);
        let mut sweep = ManualSweep::default();
        let mut transport = AlwaysCard {
            gate_calls: 0,
            draft_calls: 0,
        };
        let mut current = sweep_current;
        let calls = Cell::new(0usize);
        let mut cancel_after_first = || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        };
        let outcome = run_manual_sweep(
            &mut sweep,
            &contexts,
            &mut runner,
            &mut transport,
            &mut current,
            &mut cancel_after_first,
        );
        assert_eq!(outcome, SweepOutcome::Cancelled { cards_created: 1 });
        assert!(sweep.finished);
        assert_eq!(sweep.created_card_ids.len(), 1);
        assert_eq!(runner.unresolved_card_count("p_one"), 1);
        assert_eq!(
            runner.cards().len(),
            1,
            "cancel leaves created cards in place"
        );
    }

    #[test]
    fn valid_gate_then_valid_draft_registers_one_card() {
        let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
        let context = context();
        let gate = serde_json::json!({
            "action": "CARD",
            "card": {
                "kind": "comment", "target_node_id": "n_one", "body": "A note.",
                "rationale": "Relevant.", "evidence": {"lineage_ids": [], "burst_ids": []}
            }
        })
        .to_string();
        let draft = gate.clone();
        let mut transport = Scripted::new(vec![Ok(gate)], vec![Ok(draft)]);
        let mut current = || (9, Some("Now".to_string()));
        let outcome = runner.run_automatic(&context, &mut transport, &mut current);
        assert_eq!(
            outcome,
            RunOutcome::Proposed {
                recipe: Recipe::CutCheck,
                card_id: 1
            }
        );
        assert_eq!(transport.gate_calls, 1);
        assert_eq!(transport.draft_calls, 1);
        assert_eq!(runner.unresolved_card_count("p_one"), 1);
        assert_eq!(runner.cards()[0].recipe, Some(Recipe::CutCheck));
        assert_eq!(runner.card_draft(1).unwrap().body, "A note.");
        assert!(runner.link_persistent_card(1, "mc_external"));
        assert_eq!(
            runner.cards()[0].external_id.as_deref(),
            Some("mc_external")
        );
    }

    #[test]
    fn vault_persisted_cards_seed_guardrails_and_sync_resolution() {
        use crate::store::{
            ActorKind, Key, MarginCardStatus, NewActor, NewChange, NewMarginCard, NewPost,
            NodeInput, NodeKind, Vault, Visibility,
        };

        let vault = Vault::open_in_memory(Key::from_bytes([0x44; 32])).unwrap();
        let human = [0x11; 32];
        let bot = [0x21; 32];
        vault
            .create_actor(NewActor {
                pubkey: human,
                kind: ActorKind::Human,
                label: "author".into(),
                parent_pubkey: None,
                created_at: 1,
            })
            .unwrap();
        vault
            .create_actor(NewActor {
                pubkey: bot,
                kind: ActorKind::Bot,
                label: "bot".into(),
                parent_pubkey: Some(human),
                created_at: 2,
            })
            .unwrap();
        vault
            .create_post(NewPost {
                post_id: "p_one".into(),
                parent_post_id: None,
                author_pubkey: human,
                board: "stet".into(),
                visibility: Visibility::Canon,
                vault_only: false,
                created_at: 3,
            })
            .unwrap();
        vault
            .append_change(NewChange {
                post_id: "p_one".into(),
                author_pubkey: human,
                change_hash: [0x55; 32],
                heads: vec!["h".into()],
                change_bytes: vec![1, 2, 3],
                created_at: 4,
                base_tx_id: None,
                nodes: Some(vec![NodeInput {
                    node_id: "n_one".into(),
                    ordinal: 0,
                    kind: NodeKind::Paragraph,
                    text: "Now".into(),
                    attribution_json: "[]".into(),
                }]),
            })
            .unwrap();
        for id in ["mc_1", "mc_2", "mc_3"] {
            vault
                .add_margin_card(NewMarginCard {
                    card_id: id.into(),
                    post_id: "p_one".into(),
                    target_node_id: "n_one".into(),
                    author_pubkey: bot,
                    recipe: "cut_check".into(),
                    kind: "comment".into(),
                    body: "A note.".into(),
                    diff_from: None,
                    diff_to: None,
                    rationale: "relevant".into(),
                    evidence_json: "{}".into(),
                    created_at: 1_000_000,
                })
                .unwrap();
        }
        let cards = vault.list_margin_cards("p_one").unwrap();
        let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
        for card in &cards {
            runner.observe_persistent_card(
                &card.card_id,
                &card.post_id,
                card.created_at,
                card.status == MarginCardStatus::Proposed,
            );
        }
        let before_resync = runner.cards().len();
        runner.observe_persistent_card(
            &cards[0].card_id,
            &cards[0].post_id,
            cards[0].created_at,
            true,
        );
        assert_eq!(
            runner.cards().len(),
            before_resync,
            "persistent sync is idempotent"
        );
        assert_eq!(runner.unresolved_card_count("p_one"), 3);
        let initial_context = context();
        assert_eq!(
            runner.claim_automatic(&initial_context),
            ClaimOutcome::OverBudget
        );

        // A stored human dismissal syncs to the current session mute.
        vault
            .resolve_margin_card("mc_1", &human, MarginCardStatus::Dismissed, None, 1_000_010)
            .unwrap();
        assert!(runner.mark_persistent_card_resolved("mc_1", true));
        assert!(runner.is_muted("p_one"));

        // A fresh session seeded from the same rows gets cooldown but not yesterday's mute.
        let mut fresh = ActiveModeRunner::new(ActiveProfile::Revising);
        let changed = vault.list_margin_cards("p_one").unwrap();
        for card in &changed {
            fresh.observe_persistent_card(
                &card.card_id,
                &card.post_id,
                card.created_at,
                card.status == MarginCardStatus::Proposed,
            );
        }
        assert!(!fresh.is_muted("p_one"));
        let mut context = context();
        context.now_ms = 1_000_000; // within 90 s of committed cards
        assert_eq!(fresh.claim_automatic(&context), ClaimOutcome::Cooldown);
        context.now_ms = 1_090_000; // exactly at the cooldown boundary
        assert!(matches!(
            fresh.claim_automatic(&context),
            ClaimOutcome::Claimed(_)
        ));
    }

    #[test]
    fn phase_sequence_matches_execute_claim_card() {
        let context = context();
        let current = (9, Some("Now".to_string()));
        let gate_reply = comment_json("gate");
        let draft_reply = comment_json("draft");

        let mut sync_runner = ActiveModeRunner::new(ActiveProfile::Revising);
        let mut transport =
            Scripted::new(vec![Ok(gate_reply.clone())], vec![Ok(draft_reply.clone())]);
        let sync_outcome =
            sync_runner.run_automatic(&context, &mut transport, &mut || current.clone());

        let mut phase_runner = ActiveModeRunner::new(ActiveProfile::Revising);
        let claim = phase_runner
            .prepare_automatic(&context, current.clone())
            .expect("phase prepare claims");
        assert_eq!(phase_runner.in_flight("p_one"), Some(&claim));

        let gate_card = phase_runner
            .complete_gate(&claim, Ok(&gate_reply), current.clone())
            .expect("phase gate passes");
        assert_eq!(gate_card.rationale, "gate");
        assert_eq!(
            phase_runner.in_flight("p_one"),
            Some(&claim),
            "in_flight stays held between gate and draft"
        );

        let phase_outcome = phase_runner.complete_draft(&claim, Ok(&draft_reply), current.clone());
        assert_eq!(phase_outcome, sync_outcome);
        assert!(phase_runner.in_flight("p_one").is_none());
        assert_eq!(phase_runner.cards(), sync_runner.cards());
    }

    #[test]
    fn phase_stale_before_gate_post_gate_and_post_draft_drops_and_clears() {
        // 1. Stale before gate (during prepare_automatic).
        let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
        let mut ctx = context();
        let outcome = runner
            .prepare_automatic(&ctx, (10, Some("Now".into())))
            .expect_err("stale tx before gate");
        assert_eq!(
            outcome,
            RunOutcome::StaleTx {
                recipe: Recipe::CutCheck
            }
        );
        assert!(runner.in_flight("p_one").is_none());
        assert!(runner.cards().is_empty());
        assert_eq!(
            runner.prepare_automatic(&ctx, (9, Some("Now".into()))),
            Err(RunOutcome::AlreadyClaimed {
                recipe: Recipe::CutCheck
            }),
            "consumed claim is preserved after pre-gate stale"
        );

        // 2. Stale post-gate (text moved while gate was in flight).
        ctx.burst.burst_id = Some(2);
        let claim = runner
            .prepare_automatic(&ctx, (9, Some("Now".into())))
            .expect("burst 2 claims");
        let gate_err = runner
            .complete_gate(
                &claim,
                Ok(&comment_json("gate")),
                (9, Some("Moved text.".into())),
            )
            .expect_err("stale text post-gate");
        assert_eq!(
            gate_err,
            RunOutcome::StaleTx {
                recipe: Recipe::CutCheck
            }
        );
        assert!(runner.in_flight("p_one").is_none());
        assert!(runner.cards().is_empty());
        assert_eq!(
            runner.prepare_automatic(&ctx, (9, Some("Now".into()))),
            Err(RunOutcome::AlreadyClaimed {
                recipe: Recipe::CutCheck
            })
        );

        // 3. Stale post-draft (tx moved while draft was in flight).
        ctx.burst.burst_id = Some(3);
        let claim = runner
            .prepare_automatic(&ctx, (9, Some("Now".into())))
            .expect("burst 3 claims");
        let _gate_card = runner
            .complete_gate(&claim, Ok(&comment_json("gate")), (9, Some("Now".into())))
            .expect("gate succeeds");
        let draft_out =
            runner.complete_draft(&claim, Ok(&comment_json("draft")), (10, Some("Now".into())));
        assert_eq!(
            draft_out,
            RunOutcome::StaleTx {
                recipe: Recipe::CutCheck
            }
        );
        assert!(runner.in_flight("p_one").is_none());
        assert!(runner.cards().is_empty());
        assert_eq!(
            runner.prepare_automatic(&ctx, (9, Some("Now".into()))),
            Err(RunOutcome::AlreadyClaimed {
                recipe: Recipe::CutCheck
            })
        );
    }

    #[test]
    fn phase_gate_noop_error_and_malformed_never_reach_draft() {
        let current = (9, Some("Now".to_string()));
        let wrong_node = comment_json_for_node("n_other", "wrong node");
        let cases: Vec<(Result<&str, &str>, RunOutcome)> = vec![
            (
                Ok(r#"{"action":"NO_OP","reason":"author is moving on"}"#),
                RunOutcome::GateNoOp {
                    recipe: Recipe::CutCheck,
                    reason: "author is moving on".into(),
                },
            ),
            (
                Err("transport timeout"),
                RunOutcome::GateFailed {
                    recipe: Recipe::CutCheck,
                    reason: "transport timeout".into(),
                },
            ),
            (
                Ok("not json"),
                RunOutcome::GateRejected {
                    recipe: Recipe::CutCheck,
                    reason: parse_active_reply("not json").unwrap_err().to_string(),
                },
            ),
            (
                Ok(wrong_node.as_str()),
                RunOutcome::GateRejected {
                    recipe: Recipe::CutCheck,
                    reason: "card.target_node_id does not equal the arbitrated target".into(),
                },
            ),
        ];

        for (i, (reply, expected)) in cases.into_iter().enumerate() {
            let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
            let mut ctx = context();
            ctx.burst.burst_id = Some((i + 10) as i64);
            let claim = runner
                .prepare_automatic(&ctx, current.clone())
                .expect("claim");
            let gate_res = runner.complete_gate(&claim, reply, current.clone());
            assert_eq!(gate_res, Err(expected));
            assert!(runner.in_flight("p_one").is_none());

            // Attempting draft after a failed gate cannot register a card.
            let draft_out =
                runner.complete_draft(&claim, Ok(&comment_json("draft")), current.clone());
            assert_eq!(
                draft_out,
                RunOutcome::AlreadyClaimed {
                    recipe: Recipe::CutCheck
                }
            );
            assert!(runner.cards().is_empty());
        }
    }

    #[test]
    fn phase_prevents_double_claim_out_of_order_and_double_register() {
        let current = (9, Some("Now".to_string()));
        let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
        let ctx1 = context();
        let claim = runner
            .prepare_automatic(&ctx1, current.clone())
            .expect("first claim");

        // Second claim on same post while in flight is rejected.
        let mut ctx2 = context();
        ctx2.burst.burst_id = Some(2);
        assert_eq!(
            runner.prepare_automatic(&ctx2, current.clone()),
            Err(RunOutcome::InFlight)
        );
        assert_eq!(
            runner.prepare_automatic(&ctx1, current.clone()),
            Err(RunOutcome::InFlight)
        );

        // Skipping gate before draft is rejected and does not register a card.
        assert_eq!(
            runner.complete_draft(&claim, Ok(&comment_json("draft")), current.clone()),
            RunOutcome::InFlight
        );
        assert!(runner.cards().is_empty());
        assert_eq!(runner.in_flight("p_one"), Some(&claim));

        // Passing gate keeps in_flight; a duplicate complete_gate is rejected.
        let _gate = runner
            .complete_gate(&claim, Ok(&comment_json("gate")), current.clone())
            .expect("gate");
        assert_eq!(
            runner.complete_gate(&claim, Ok(&comment_json("gate")), current.clone()),
            Err(RunOutcome::InFlight)
        );
        assert_eq!(runner.in_flight("p_one"), Some(&claim));

        // Completing draft registers exactly one card; replaying complete_draft does not double-register.
        let first_draft =
            runner.complete_draft(&claim, Ok(&comment_json("draft")), current.clone());
        assert_eq!(
            first_draft,
            RunOutcome::Proposed {
                recipe: Recipe::CutCheck,
                card_id: 1
            }
        );
        assert!(runner.in_flight("p_one").is_none());
        assert_eq!(runner.cards().len(), 1);

        let replay_draft =
            runner.complete_draft(&claim, Ok(&comment_json("draft")), current.clone());
        assert_eq!(
            replay_draft,
            RunOutcome::AlreadyClaimed {
                recipe: Recipe::CutCheck
            }
        );
        assert_eq!(runner.cards().len(), 1);
    }

    #[test]
    fn abort_claim_clears_in_flight_keeps_consumed_and_ignores_mismatch() {
        let current = (9, Some("Now".to_string()));
        let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
        let ctx1 = context();
        let claim1 = runner
            .prepare_automatic(&ctx1, current.clone())
            .expect("claim1");
        assert_eq!(runner.in_flight("p_one"), Some(&claim1));

        assert!(runner.abort_claim(&claim1));
        assert!(runner.in_flight("p_one").is_none());
        assert!(!runner.abort_claim(&claim1));
        assert!(runner.cards().is_empty());

        // Same burst stays consumed (G2: never retry).
        assert_eq!(
            runner.prepare_automatic(&ctx1, current.clone()),
            Err(RunOutcome::AlreadyClaimed {
                recipe: Recipe::CutCheck
            })
        );

        // A new burst on the same post can now claim; aborting the old claim does not clear it.
        let mut ctx2 = context();
        ctx2.burst.burst_id = Some(2);
        let claim2 = runner
            .prepare_automatic(&ctx2, current.clone())
            .expect("claim2");
        assert!(!runner.abort_claim(&claim1));
        assert_eq!(runner.in_flight("p_one"), Some(&claim2));
        assert!(runner.abort_claim(&claim2));
        assert!(runner.in_flight("p_one").is_none());
    }

    #[test]
    fn profile_getter_and_setter_preserve_mutes_and_claims() {
        let current = (9, Some("Now".to_string()));
        let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
        assert_eq!(runner.profile(), ActiveProfile::Revising);

        let ctx1 = context();
        let claim1 = runner
            .prepare_automatic(&ctx1, current.clone())
            .expect("claim1");
        let _gate = runner
            .complete_gate(&claim1, Ok(&comment_json("gate")), current.clone())
            .expect("gate");
        let proposed = runner.complete_draft(&claim1, Ok(&comment_json("draft")), current.clone());
        let RunOutcome::Proposed { card_id, .. } = proposed else {
            panic!("expected proposed");
        };
        assert!(runner.dismiss_card(card_id));
        assert!(runner.is_muted("p_one"));

        runner.set_profile(ActiveProfile::Drafting);
        assert_eq!(runner.profile(), ActiveProfile::Drafting);
        assert!(runner.is_muted("p_one"));

        runner.set_profile(ActiveProfile::Summoned);
        assert_eq!(runner.profile(), ActiveProfile::Summoned);
        assert!(runner.is_muted("p_one"));

        // Manual prepare bypasses Summoned profile and mute, while burst 1 remains consumed.
        assert_eq!(
            runner.prepare_manual(&ctx1, current.clone()),
            Err(RunOutcome::AlreadyClaimed {
                recipe: Recipe::CutCheck
            })
        );
        let mut ctx2 = context();
        ctx2.burst.burst_id = Some(2);
        ctx2.now_ms += CARD_COOLDOWN_MS;
        let manual_claim = runner
            .prepare_manual(&ctx2, current)
            .expect("manual prepare works while muted in Summoned");
        assert_eq!(manual_claim.profile, ActiveProfile::Summoned);
        assert!(runner.abort_claim(&manual_claim));
    }
}
