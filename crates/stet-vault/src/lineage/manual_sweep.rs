//! Explicit `whole_work_upgrade` sweep state.
//!
//! A human summon may walk the post's nodes in document order and use every recipe predicate
//! regardless of profile gating. The sweep obeys the same claim/budget/cooldown/stale guardrails as
//! automatic dispatch, produces at most one card per node and five cards per sweep, can stop when
//! the per-post 3-card budget is full, and can be cancelled with already-created cards left in place.
//! Model transport remains scripted/abstract; no live model or card persistence is implied.

use std::collections::BTreeSet;

use super::recipe::RecipeContext;
use super::runner::{ActiveModeRunner, ActiveModelTransport, RunOutcome};

/// Maximum cards one explicit whole-work sweep may create.
pub const WHOLE_WORK_CAP: usize = 5;

/// Resumable sweep state. `BudgetPaused` leaves `next_index` at the blocked node so an explicit
/// resume after resolving cards continues from there. `CapReached`/`Cancelled`/`Completed` are
/// terminal for this state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ManualSweep {
    /// Next context index to consider.
    pub next_index: usize,
    /// Card ids created by this sweep so far.
    pub created_card_ids: Vec<u64>,
    /// Nodes already considered in this sweep (one card per node).
    pub processed_nodes: BTreeSet<(String, String)>,
    /// True after completion, cap, or cancellation.
    pub finished: bool,
    /// Per-candidate outcomes for evidence/inspection.
    pub outcomes: Vec<(usize, RunOutcome)>,
}

/// End state of one `run_manual_sweep` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SweepOutcome {
    /// All contexts were considered (no terminal cap, cancellation or pause).
    Completed {
        /// Cards created in the sweep so far.
        cards_created: usize,
    },
    /// The sweep reached its five-card cap.
    CapReached {
        /// Number of cards at the cap (five).
        cards_created: usize,
    },
    /// The human cancelled before the next node; existing cards remain untouched.
    Cancelled {
        /// Cards already created and left in place.
        cards_created: usize,
    },
    /// The post has three unresolved cards; resolve cards and call the sweep again to resume.
    BudgetPaused {
        /// The blocked context index.
        next_index: usize,
        /// Cards created so far.
        cards_created: usize,
    },
    /// The post is inside its 90 second cooldown; call again later.
    CooldownPaused {
        /// The blocked context index.
        next_index: usize,
        /// Cards created so far.
        cards_created: usize,
    },
    /// Another claim for this post is in flight; call again after it completes.
    InFlight {
        /// The blocked context index.
        next_index: usize,
        /// Cards created so far.
        cards_created: usize,
    },
}

/// Run (or resume) the manual sweep over ordered node contexts.
///
/// `should_cancel` is asked before each node and after processing one node. A cancellation returns
/// `Cancelled` with already-created cards left in the runner. `current` returns the live
/// `(tx_id, node_text)` for the context's node and is used by the G3 stale checks.
pub fn run_manual_sweep(
    sweep: &mut ManualSweep,
    contexts: &[RecipeContext],
    runner: &mut ActiveModeRunner,
    transport: &mut dyn ActiveModelTransport,
    current: &mut dyn FnMut(&RecipeContext) -> (i64, Option<String>),
    should_cancel: &mut dyn FnMut() -> bool,
) -> SweepOutcome {
    if sweep.finished {
        return SweepOutcome::Completed {
            cards_created: sweep.created_card_ids.len(),
        };
    }
    while sweep.next_index < contexts.len() {
        if should_cancel() {
            sweep.finished = true;
            return SweepOutcome::Cancelled {
                cards_created: sweep.created_card_ids.len(),
            };
        }
        if sweep.created_card_ids.len() >= WHOLE_WORK_CAP {
            sweep.finished = true;
            return SweepOutcome::CapReached {
                cards_created: sweep.created_card_ids.len(),
            };
        }
        let index = sweep.next_index;
        let context = &contexts[index];
        let node_key = (context.post_id.clone(), context.node_id.clone());
        if sweep.processed_nodes.contains(&node_key) {
            sweep.next_index += 1;
            continue;
        }
        let outcome = {
            let mut current_here = || current(context);
            runner.run_manual_candidate(context, transport, &mut current_here)
        };
        sweep.outcomes.push((index, outcome.clone()));
        match outcome {
            RunOutcome::Proposed { card_id, .. } => {
                sweep.created_card_ids.push(card_id);
                sweep.processed_nodes.insert(node_key);
                sweep.next_index += 1;
                if sweep.created_card_ids.len() >= WHOLE_WORK_CAP {
                    sweep.finished = true;
                    return SweepOutcome::CapReached {
                        cards_created: sweep.created_card_ids.len(),
                    };
                }
                if should_cancel() {
                    sweep.finished = true;
                    return SweepOutcome::Cancelled {
                        cards_created: sweep.created_card_ids.len(),
                    };
                }
            }
            RunOutcome::OverBudget => {
                return SweepOutcome::BudgetPaused {
                    next_index: sweep.next_index,
                    cards_created: sweep.created_card_ids.len(),
                };
            }
            RunOutcome::Cooldown => {
                return SweepOutcome::CooldownPaused {
                    next_index: sweep.next_index,
                    cards_created: sweep.created_card_ids.len(),
                };
            }
            RunOutcome::InFlight => {
                return SweepOutcome::InFlight {
                    next_index: sweep.next_index,
                    cards_created: sweep.created_card_ids.len(),
                };
            }
            // NO_OP/rejection/stale outcomes consume this context but create no card. A failed or
            // stale node is not retried by the same sweep state.
            RunOutcome::NoCandidate
            | RunOutcome::AlreadyClaimed { .. }
            | RunOutcome::Muted
            | RunOutcome::GateNoOp { .. }
            | RunOutcome::GateFailed { .. }
            | RunOutcome::GateRejected { .. }
            | RunOutcome::StaleTx { .. }
            | RunOutcome::DraftNoOp { .. }
            | RunOutcome::DraftFailed { .. }
            | RunOutcome::DraftRejected { .. } => {
                sweep.processed_nodes.insert(node_key);
                sweep.next_index += 1;
                if should_cancel() {
                    sweep.finished = true;
                    return SweepOutcome::Cancelled {
                        cards_created: sweep.created_card_ids.len(),
                    };
                }
            }
        }
    }
    sweep.finished = true;
    SweepOutcome::Completed {
        cards_created: sweep.created_card_ids.len(),
    }
}
