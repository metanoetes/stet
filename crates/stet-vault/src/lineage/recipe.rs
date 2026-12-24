//! Deterministic Active Mode recipe predicates and profile gating.
//!
//! This module decides *whether* an explicit deterministic trigger is armed. The separate runner
//! module applies claim/gate/stale/budget guardrails and calls a model only after a recipe wins.
//! No model, wall clock, or random source is used here: the caller supplies `now_hw_us` and the
//! stored L2/L3 facts.

use crate::burst::{CloseReason, DiffSnapshot};

use super::{LineageKind, LineageNode};

/// Active Mode profile from `docs/ACTIVE_MODE.md` §2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveProfile {
    /// No automatic recipes; explicit summon / manual sweep only.
    Summoned,
    /// Protected-flow automatic recipes only for high-friction bursts.
    Drafting,
    /// All five automatic recipes at standard thresholds.
    Revising,
}

impl ActiveProfile {
    /// The locked textual value.
    pub const fn as_str(self) -> &'static str {
        match self {
            ActiveProfile::Summoned => "summoned",
            ActiveProfile::Drafting => "drafting",
            ActiveProfile::Revising => "revising",
        }
    }

    /// Parse one of the three closed profile names.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "summoned" => Some(ActiveProfile::Summoned),
            "drafting" => Some(ActiveProfile::Drafting),
            "revising" => Some(ActiveProfile::Revising),
            _ => None,
        }
    }
}

/// The five deterministic Active Mode recipes in their exact binding precedence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Recipe {
    /// Restore or merge an abandoned branch.
    UndoFork,
    /// Comment on what a big delete removed.
    CutCheck,
    /// Offer an alternative to a looping rewrite.
    LoopBreaker,
    /// Name a drift from the effective taste profile.
    VoiceDrift,
    /// Bridge a long silent pause.
    StallBridge,
}

impl Recipe {
    /// The exact priority order from `docs/ACTIVE_MODE.md` §3.
    pub const PRECEDENCE: [Recipe; 5] = [
        Recipe::UndoFork,
        Recipe::CutCheck,
        Recipe::LoopBreaker,
        Recipe::VoiceDrift,
        Recipe::StallBridge,
    ];

    /// The locked recipe name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Recipe::UndoFork => "undo_fork",
            Recipe::CutCheck => "cut_check",
            Recipe::LoopBreaker => "loop_breaker",
            Recipe::VoiceDrift => "voice_drift",
            Recipe::StallBridge => "stall_bridge",
        }
    }

    /// Parse a closed recipe name.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "undo_fork" => Some(Recipe::UndoFork),
            "cut_check" => Some(Recipe::CutCheck),
            "loop_breaker" => Some(Recipe::LoopBreaker),
            "voice_drift" => Some(Recipe::VoiceDrift),
            "stall_bridge" => Some(Recipe::StallBridge),
            _ => None,
        }
    }

    /// True when this recipe's §3 contract only permits an `inline_edit` card (`undo_fork`).
    pub const fn requires_inline_edit(self) -> bool {
        matches!(self, Recipe::UndoFork)
    }

    /// Whether an automatic dispatch may use this recipe under `profile` for this burst.
    ///
    /// Drafting is protected-flow: only `loop_breaker` and `stall_bridge`, and only when L2 marked
    /// the burst high-friction. The binding doc does not assign separate numeric thresholds for
    /// "stricter", so the high-friction requirement is the additional gate.
    pub fn allowed_automatic(self, profile: ActiveProfile, high_friction: bool) -> bool {
        match profile {
            ActiveProfile::Summoned => false,
            ActiveProfile::Drafting => {
                high_friction && matches!(self, Recipe::LoopBreaker | Recipe::StallBridge)
            }
            ActiveProfile::Revising => true,
        }
    }
}

/// The stall_bridge silence threshold from `docs/ACTIVE_MODE.md` (20 seconds in microseconds).
pub const STALL_BRIDGE_SILENCE_US: u64 = 20_000_000;

/// All deterministic facts for one burst/node decision.
///
/// Context booleans are supplied by the caller from deterministic local state: `stall_at_end`,
/// `edited_since_burst`, `previous_card_dismissed`, `stall_bridge_card_on_node`,
/// `voice_drift_toward_pinned`, `voice_drift_muted_trait_predicts`, and `cut_restored` are
/// intentionally explicit so the predicate logic stays pure and testable.
#[derive(Clone, Debug)]
pub struct RecipeContext {
    /// Post under evaluation.
    pub post_id: String,
    /// Node addressed by the burst.
    pub node_id: String,
    /// Current node text, or `None` when the paragraph was deleted.
    pub current_text: Option<String>,
    /// Current committed post transaction.
    pub current_tx_id: i64,
    /// L2 snapshot for this burst.
    pub burst: DiffSnapshot,
    /// Semantic lineage for the post (any order; predicates sort by created_at/tx).
    pub lineage: Vec<LineageNode>,
    /// Host/time axis for stall_bridge.
    pub now_hw_us: u64,
    /// Host wall clock in ms (for guardrail cooldown only; predicates do not read it).
    pub now_ms: i64,
    /// Is this the last burst recorded on this node?
    pub is_last_burst_on_node: bool,
    /// Has any edit (including an open burst) happened since this burst's end?
    pub edited_since_burst: bool,
    /// Is the stall at the very end of the document?
    pub stall_at_end: bool,
    /// Was the previous card on this post dismissed?
    pub previous_card_dismissed: bool,
    /// Does a stall_bridge card already exist on this node this session?
    pub stall_bridge_card_on_node: bool,
    /// Is the effective taste profile readable?
    pub profile_readable: bool,
    /// Would a muted trait predict this drift? (Only relevant to voice_drift.)
    pub voice_drift_muted_trait_predicts: bool,
    /// Did the drift move toward a pinned trait?
    pub voice_drift_toward_pinned: bool,
    /// Recent text lengths on this node, oldest first (used to detect convergence).
    pub recent_node_text_lengths: Vec<usize>,
    /// Has the author restored from this cut already?
    pub cut_restored: bool,
}

impl RecipeContext {
    /// Build a context with neutral facts around one burst. Callers fill the local facts they know.
    pub fn new(post_id: &str, node_id: &str, burst: &DiffSnapshot) -> Self {
        Self {
            post_id: post_id.to_string(),
            node_id: node_id.to_string(),
            current_text: None,
            current_tx_id: burst.tx_last.unwrap_or(0),
            burst: burst.clone(),
            lineage: Vec::new(),
            now_hw_us: burst.t_end_hw_us,
            now_ms: 0,
            is_last_burst_on_node: true,
            edited_since_burst: false,
            stall_at_end: false,
            previous_card_dismissed: false,
            stall_bridge_card_on_node: false,
            profile_readable: true,
            voice_drift_muted_trait_predicts: false,
            voice_drift_toward_pinned: false,
            recent_node_text_lengths: Vec::new(),
            cut_restored: false,
        }
    }

    /// Does `recipe`'s deterministic predicate fire for this context?
    pub fn fires(&self, recipe: Recipe) -> bool {
        match recipe {
            Recipe::UndoFork => self.fires_undo_fork(),
            Recipe::CutCheck => self.fires_cut_check(),
            Recipe::LoopBreaker => self.fires_loop_breaker(),
            Recipe::VoiceDrift => self.fires_voice_drift(),
            Recipe::StallBridge => self.fires_stall_bridge(),
        }
    }

    fn node_lineage(&self) -> Vec<&LineageNode> {
        let mut rows: Vec<&LineageNode> = self
            .lineage
            .iter()
            .filter(|row| row.post_id == self.post_id && row.node_id == self.node_id)
            .collect();
        rows.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then_with(|| left.lineage_id.cmp(&right.lineage_id))
        });
        rows
    }

    fn fires_undo_fork(&self) -> bool {
        let current = match self.current_text.as_deref() {
            Some(text) => text,
            None => return false,
        };
        let rows = self.node_lineage();
        for (index, row) in rows.iter().enumerate() {
            if row.kind != LineageKind::AbandonedBranch {
                continue;
            }
            if row.after_text.trim().is_empty() || row.after_text == row.before_text {
                continue;
            }
            if row.after_text == current || self.current_tx_id <= row.tx_id {
                continue;
            }
            // A later structural cut shows the branch was intentionally removed.
            let deliberately_cut = rows[index + 1..]
                .iter()
                .any(|later| later.kind == LineageKind::StructuralCut);
            if !deliberately_cut {
                return true;
            }
        }
        false
    }

    fn fires_cut_check(&self) -> bool {
        if self.current_text.is_none() || self.cut_restored {
            return false;
        }
        // Conservative approximation of "nothing was inserted after that delete": the burst's
        // aggregate insert count is zero. A mixed insert/delete burst stays silent.
        self.burst.chars_deleted > self.burst.thresholds.big_delete_chars
            && self.burst.chars_inserted == 0
    }

    fn fires_loop_breaker(&self) -> bool {
        if self.burst.rewrite_count < 3 {
            return false;
        }
        // Converging: each recorded later version is strictly shorter and the newest is within 15%
        // of the previous (current) version. With no history we cannot prove convergence, so the
        // deterministic default is to allow the candidate.
        let lengths = &self.recent_node_text_lengths;
        if lengths.len() >= 2 {
            let strictly_shorter = lengths.windows(2).all(|pair| pair[1] < pair[0]);
            let newest = *lengths.last().unwrap() as f64;
            let previous = lengths[lengths.len() - 2] as f64;
            if strictly_shorter && newest >= previous * 0.85 {
                return false;
            }
        }
        true
    }

    fn fires_voice_drift(&self) -> bool {
        if !self.profile_readable || self.voice_drift_toward_pinned {
            return false;
        }
        let mut recent: Vec<&LineageNode> = self
            .lineage
            .iter()
            .filter(|row| row.post_id == self.post_id)
            .collect();
        recent.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then_with(|| left.lineage_id.cmp(&right.lineage_id))
        });
        if recent.len() < 3 {
            return false;
        }
        let last_three_shift = recent.len() >= 3
            && recent
                .iter()
                .rev()
                .take(3)
                .all(|row| row.kind == LineageKind::ToneShift);
        last_three_shift || self.voice_drift_muted_trait_predicts
    }

    fn fires_stall_bridge(&self) -> bool {
        self.is_last_burst_on_node
            && self.burst.close_reason == CloseReason::Pause
            && self.now_hw_us.saturating_sub(self.burst.t_end_hw_us) >= STALL_BRIDGE_SILENCE_US
            && !self.edited_since_burst
            && !self.stall_at_end
            && !self.previous_card_dismissed
            && !self.stall_bridge_card_on_node
    }
}

/// Select the single automatic winner for one arbitration tick.
///
/// Profiles are checked before predicates; then the exact §3 precedence picks the first firing
/// recipe. At most one recipe is returned. `None` is the cheap local `NO_OP` path.
pub fn select_recipe(context: &RecipeContext, profile: ActiveProfile) -> Option<Recipe> {
    select_recipe_filtered(context, profile, false)
}

/// Automatic recipe arbitration with optional `comment_only` filtering (skipping inline-edit-only
/// recipes when the model policy forbids `INLINE_EDIT` proposals).
pub fn select_recipe_filtered(
    context: &RecipeContext,
    profile: ActiveProfile,
    comment_only: bool,
) -> Option<Recipe> {
    Recipe::PRECEDENCE.iter().copied().find(|recipe| {
        (!comment_only || !recipe.requires_inline_edit())
            && recipe.allowed_automatic(profile, context.burst.high_friction)
            && context.fires(*recipe)
    })
}

/// The explicit manual sweep path: all five recipe predicates are eligible regardless of the
/// active profile, because the human explicitly requested the sweep. Precedence is unchanged.
pub fn select_recipe_manual(context: &RecipeContext) -> Option<Recipe> {
    select_recipe_manual_filtered(context, false)
}

/// Manual recipe arbitration with optional `comment_only` filtering.
pub fn select_recipe_manual_filtered(
    context: &RecipeContext,
    comment_only: bool,
) -> Option<Recipe> {
    Recipe::PRECEDENCE
        .iter()
        .copied()
        .find(|recipe| (!comment_only || !recipe.requires_inline_edit()) && context.fires(*recipe))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lineage::LineageKind;

    fn snapshot(reason: CloseReason, high_friction: bool) -> DiffSnapshot {
        let close_reason = serde_json::to_value(reason).unwrap();
        serde_json::from_value(serde_json::json!({
            "schema": "stet.burst.v1",
            "burst_id": 1,
            "post_id": "p_one",
            "node_id": "n_one",
            "tx_first": null,
            "tx_last": 9,
            "t_start_hw_us": 1_000_000,
            "t_end_hw_us": 2_000_000,
            "close_reason": close_reason,
            "chars_inserted": 0,
            "chars_deleted": 0,
            "del_ins_ratio": null,
            "rewrite_count": 0,
            "undo_count": 0,
            "redo_count": 0,
            "undo_redo_oscillations": 0,
            "dwell": {"n":0,"min_us":null,"p50_us":null,"p95_us":null,"max_us":null},
            "flight": {"n":0,"min_us":null,"p50_us":null,"p95_us":null,"max_us":null},
            "rollover_count": 0,
            "rollover_rate": null,
            "rhythm_breaks": 0,
            "stall_gaps": 0,
            "max_gap_us": 0,
            "high_friction": high_friction,
            "thresholds": {
                "pause_us": 4_000_000,
                "big_delete_chars": 20,
                "rewrite_window_us": 600_000_000,
                "stall_gap_us": 1_500_000,
                "rhythm_break_floor_us": 500_000,
                "rhythm_break_factor": 2,
                "high_friction_min_chars_inserted": 40,
                "high_friction_del_ins_ratio": 0.5,
                "high_friction_rewrite_count": 3,
                "high_friction_oscillations": 2,
                "high_friction_rhythm_breaks": 3,
                "high_friction_stall_gaps": 2
            }
        }))
        .unwrap()
    }

    fn lineage(id: &str, kind: LineageKind, tx: i64, before: &str, after: &str) -> LineageNode {
        LineageNode {
            lineage_id: id.into(),
            post_id: "p_one".into(),
            node_id: "n_one".into(),
            burst_id: 1,
            tx_id: tx,
            kind,
            before_text: before.into(),
            after_text: after.into(),
            summary: "test".into(),
            detail_json: "{}".into(),
            created_at: tx,
        }
    }

    #[test]
    fn profile_table_matches_the_binding_contract() {
        let high = snapshot(CloseReason::Pause, true);
        for high_friction in [true, false] {
            let mut s = high.clone();
            s.high_friction = high_friction;
            let context = RecipeContext::new("p_one", "n_one", &s);
            for recipe in Recipe::PRECEDENCE {
                assert!(!recipe.allowed_automatic(ActiveProfile::Summoned, high_friction));
            }
            assert!(Recipe::LoopBreaker.allowed_automatic(ActiveProfile::Revising, false));
            if high_friction {
                assert!(Recipe::LoopBreaker.allowed_automatic(ActiveProfile::Drafting, true));
                assert!(Recipe::StallBridge.allowed_automatic(ActiveProfile::Drafting, true));
                assert!(!Recipe::VoiceDrift.allowed_automatic(ActiveProfile::Drafting, true));
            } else {
                assert!(!Recipe::LoopBreaker.allowed_automatic(ActiveProfile::Drafting, false));
            }
            assert!(!context.fires(Recipe::UndoFork));
        }
    }

    #[test]
    fn all_five_are_armed_and_precedence_picks_exactly_the_first() {
        let mut burst = snapshot(CloseReason::Pause, true);
        burst.chars_deleted = 30;
        burst.chars_inserted = 0;
        burst.rewrite_count = 3;
        burst.t_end_hw_us = 1_000_000;
        let mut context = RecipeContext::new("p_one", "n_one", &burst);
        context.current_text = Some("Now".into());
        context.current_tx_id = 20;
        context.now_hw_us = 30_000_000;
        context.lineage = vec![
            lineage(
                "l_fork",
                LineageKind::AbandonedBranch,
                5,
                "old",
                "After state",
            ),
            lineage("l_ts1", LineageKind::ToneShift, 11, "a", "b"),
            lineage("l_ts2", LineageKind::ToneShift, 12, "b", "c"),
            lineage("l_ts3", LineageKind::ToneShift, 13, "c", "d"),
        ];
        assert!(Recipe::PRECEDENCE
            .iter()
            .all(|recipe| context.fires(*recipe)));
        assert_eq!(
            select_recipe(&context, ActiveProfile::Revising),
            Some(Recipe::UndoFork)
        );
        let mut next = context.clone();
        next.lineage[0].kind = LineageKind::Refinement;
        assert_eq!(
            select_recipe(&next, ActiveProfile::Revising),
            Some(Recipe::CutCheck)
        );
        next.burst.chars_deleted = 0;
        assert_eq!(
            select_recipe(&next, ActiveProfile::Revising),
            Some(Recipe::LoopBreaker)
        );
        next.burst.rewrite_count = 0;
        assert_eq!(
            select_recipe(&next, ActiveProfile::Revising),
            Some(Recipe::VoiceDrift)
        );
        next.profile_readable = false;
        assert_eq!(
            select_recipe(&next, ActiveProfile::Revising),
            Some(Recipe::StallBridge)
        );
        next.edited_since_burst = true;
        assert_eq!(select_recipe(&next, ActiveProfile::Revising), None);
        // Drafting can only reach its two protected-flow recipes, never higher-precedence ones.
        let mut high = context.clone();
        high.lineage[0].kind = LineageKind::Refinement;
        high.burst.chars_deleted = 0;
        assert_eq!(
            select_recipe(&high, ActiveProfile::Drafting),
            Some(Recipe::LoopBreaker)
        );
        high.burst.rewrite_count = 0;
        high.profile_readable = false;
        assert_eq!(
            select_recipe(&high, ActiveProfile::Drafting),
            Some(Recipe::StallBridge)
        );
        assert_eq!(select_recipe(&context, ActiveProfile::Summoned), None);
    }

    #[test]
    fn every_recipe_has_a_fire_case_and_a_silent_case() {
        let mut base = snapshot(CloseReason::Pause, true);
        base.t_end_hw_us = 1_000_000;
        let mut context = RecipeContext::new("p_one", "n_one", &base);
        context.current_text = Some("Now".into());
        context.current_tx_id = 20;
        context.now_hw_us = 30_000_000;

        // undo_fork fire and silence (a later structural cut makes it deliberate).
        context.lineage = vec![lineage(
            "l1",
            LineageKind::AbandonedBranch,
            5,
            "old",
            "After state",
        )];
        assert!(context.fires(Recipe::UndoFork));
        context
            .lineage
            .push(lineage("l2", LineageKind::StructuralCut, 6, "x", "y"));
        assert!(!context.fires(Recipe::UndoFork));
        context.lineage.clear();

        // cut_check fire and silence (too small / restored).
        context.burst.chars_deleted = 30;
        assert!(context.fires(Recipe::CutCheck));
        context.burst.chars_deleted = 20;
        assert!(!context.fires(Recipe::CutCheck));
        context.burst.chars_deleted = 30;
        context.cut_restored = true;
        assert!(!context.fires(Recipe::CutCheck));
        context.cut_restored = false;

        // loop_breaker fire and silence (converging).
        context.burst.rewrite_count = 3;
        assert!(context.fires(Recipe::LoopBreaker));
        context.burst.rewrite_count = 2;
        assert!(!context.fires(Recipe::LoopBreaker));
        context.burst.rewrite_count = 3;
        context.recent_node_text_lengths = vec![100, 90, 80];
        assert!(!context.fires(Recipe::LoopBreaker));
        context.recent_node_text_lengths.clear();

        // voice_drift fire and silence (pinned trait).
        context.lineage = vec![
            lineage("l1", LineageKind::ToneShift, 1, "a", "b"),
            lineage("l2", LineageKind::ToneShift, 2, "b", "c"),
            lineage("l3", LineageKind::ToneShift, 3, "c", "d"),
        ];
        assert!(context.fires(Recipe::VoiceDrift));
        context.voice_drift_toward_pinned = true;
        assert!(!context.fires(Recipe::VoiceDrift));
        context.voice_drift_toward_pinned = false;
        context.lineage.clear();

        // stall_bridge fire and silence (edited since / at end).
        assert!(context.fires(Recipe::StallBridge));
        context.edited_since_burst = true;
        assert!(!context.fires(Recipe::StallBridge));
        context.edited_since_burst = false;
        context.stall_at_end = true;
        assert!(!context.fires(Recipe::StallBridge));
        context.edited_since_burst = true;
        assert!(!context.fires(Recipe::StallBridge));
    }
}
