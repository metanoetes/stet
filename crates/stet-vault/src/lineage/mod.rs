//! WP4 destination: async semantic lineage and the rolling Author Taste Profile.
//!
//! `taste` is the deterministic full-corpus foundation: positive diction and direct style
//! measurements plus explicit pinned rules and an evidence summary. The semantic lineage worker and
//! Active Mode support build on this module later.
pub mod active;
pub mod manual_sweep;
pub mod node;
pub mod reanalysis;
pub mod recipe;
pub mod runner;
pub mod taste;

pub use active::{
    gate_allows_draft, parse_active_reply, validate_active_card, validate_active_card_against_ids,
    ActiveReply, ActiveReplyError, CardDiff, CardDraft, CardKind,
};
pub use manual_sweep::{run_manual_sweep, ManualSweep, SweepOutcome, WHOLE_WORK_CAP};
pub use node::{
    lineage_node_from_reply, parse_lineage_reply, LineageJudgement, LineageKind, LineageModel,
    LineageNode, LineageReplyError, LineageRequest, NewLineageNode,
};
pub use reanalysis::{
    decide_taste_reanalysis, ReanalysisDecision, ReanalysisPolicy, ReanalysisReason,
};
pub use recipe::{
    select_recipe, select_recipe_manual, ActiveProfile, Recipe, RecipeContext,
    STALL_BRIDGE_SILENCE_US,
};
pub use runner::{
    ActiveClaim, ActiveModeRunner, ActiveModelRequest, ActiveModelTransport, ClaimOutcome,
    RunOutcome, RunnerCard, CARD_BUDGET, CARD_COOLDOWN_MS,
};
