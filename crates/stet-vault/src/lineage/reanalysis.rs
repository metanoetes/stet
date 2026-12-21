//! Scheduling policy for routine full-corpus Author Taste Profile reanalysis.
//!
//! The policy is deterministic and clock-injected. It prevents one profile snapshot per keystroke by
//! debouncing a changed corpus, and caps stale profile age at a day even when no watermark changed.

use super::taste::TasteSnapshot;
use super::taste::{TASTE_ALGORITHM_VERSION, TASTE_PROFILE_SCHEMA};

/// Small default controller for "routine" full-corpus reanalysis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReanalysisPolicy {
    /// Do not re-snapshot a changed corpus more often than this (default 5 minutes).
    pub min_interval_ms: i64,
    /// Re-check an unchanged corpus after this much age (default 24 hours). Because snapshots are
    /// immutable by content identity, an unchanged re-check returns the existing snapshot rather
    /// than creating a duplicate.
    pub max_age_ms: i64,
}

impl Default for ReanalysisPolicy {
    fn default() -> Self {
        Self {
            min_interval_ms: 5 * 60 * 1000,
            max_age_ms: 24 * 60 * 60 * 1000,
        }
    }
}

/// Why a full-corpus reanalysis is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReanalysisReason {
    /// No profile snapshot exists yet.
    NoSnapshot,
    /// An explicit **Reanalyze my voice** request.
    Manual,
    /// The stored snapshot was produced by a different schema/algorithm.
    AlgorithmChanged,
    /// The current corpus watermark differs from the snapshot's watermark.
    CorpusChanged,
    /// The latest snapshot is at least the policy max age; re-check the full corpus.
    MaxAge,
}

/// Result of a deterministic due check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReanalysisDecision {
    /// A full-corpus pass should run.
    Due(ReanalysisReason),
    /// Not yet; `next_due_ms` is the earliest time the elapsed policy gate could allow it. A corpus
    /// change may still make it due earlier only if the caller ignores the elapsed gate.
    NotDue {
        /// Earliest next eligible check, if a gate is currently active.
        next_due_ms: Option<i64>,
    },
}

/// Decide whether a reanalysis is due at `now_ms`.
///
/// `latest` is the latest snapshot for the same scope (or `None`). `current_watermark` must come
/// from `taste::corpus_watermark` over the full eligible corpus. A manual request always wins,
/// except that the write layer still rejects duplicate immutable snapshot identities; callers
/// should use the existing snapshot when unchanged.
pub fn decide_taste_reanalysis(
    now_ms: i64,
    latest: Option<&TasteSnapshot>,
    current_watermark: &str,
    policy: &ReanalysisPolicy,
    manual: bool,
) -> ReanalysisDecision {
    if manual {
        return ReanalysisDecision::Due(ReanalysisReason::Manual);
    }
    let Some(latest) = latest else {
        return ReanalysisDecision::Due(ReanalysisReason::NoSnapshot);
    };
    if latest.schema != TASTE_PROFILE_SCHEMA || latest.algorithm_version != TASTE_ALGORITHM_VERSION
    {
        return ReanalysisDecision::Due(ReanalysisReason::AlgorithmChanged);
    }
    let last = latest.created_at;
    if latest.corpus_watermark != current_watermark {
        let gate = last.saturating_add(policy.min_interval_ms);
        return if now_ms >= gate {
            ReanalysisDecision::Due(ReanalysisReason::CorpusChanged)
        } else {
            ReanalysisDecision::NotDue {
                next_due_ms: Some(gate),
            }
        };
    }
    let gate = last.saturating_add(policy.max_age_ms);
    if now_ms >= gate {
        ReanalysisDecision::Due(ReanalysisReason::MaxAge)
    } else {
        ReanalysisDecision::NotDue {
            next_due_ms: Some(gate),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lineage::taste::TasteSnapshot;

    fn snapshot(watermark: &str, created_at: i64) -> TasteSnapshot {
        TasteSnapshot {
            snapshot_id: "ts_1".into(),
            scope: "global".into(),
            scope_ref: String::new(),
            schema: TASTE_PROFILE_SCHEMA.into(),
            algorithm_version: TASTE_ALGORITHM_VERSION.into(),
            corpus_watermark: watermark.into(),
            profile_json: "{}".into(),
            created_at,
        }
    }

    #[test]
    fn no_snapshot_is_always_due() {
        let policy = ReanalysisPolicy::default();
        assert_eq!(
            decide_taste_reanalysis(100, None, "sha256:a", &policy, false),
            ReanalysisDecision::Due(ReanalysisReason::NoSnapshot)
        );
    }

    #[test]
    fn changed_corpus_is_debounced_for_five_minutes_then_due() {
        let policy = ReanalysisPolicy::default();
        let latest = snapshot("sha256:a", 1_000_000);
        assert_eq!(
            decide_taste_reanalysis(1_000_000, Some(&latest), "sha256:b", &policy, false),
            ReanalysisDecision::NotDue {
                next_due_ms: Some(1_300_000)
            }
        );
        assert_eq!(
            decide_taste_reanalysis(1_300_000, Some(&latest), "sha256:b", &policy, false),
            ReanalysisDecision::Due(ReanalysisReason::CorpusChanged)
        );
    }

    #[test]
    fn unchanged_corpus_reanalyzes_daily_even_with_no_watermark_change() {
        let policy = ReanalysisPolicy::default();
        let latest = snapshot("sha256:a", 0);
        assert_eq!(
            decide_taste_reanalysis(86_399_999, Some(&latest), "sha256:a", &policy, false),
            ReanalysisDecision::NotDue {
                next_due_ms: Some(86_400_000)
            }
        );
        assert_eq!(
            decide_taste_reanalysis(86_400_000, Some(&latest), "sha256:a", &policy, false),
            ReanalysisDecision::Due(ReanalysisReason::MaxAge)
        );
    }

    #[test]
    fn algorithm_change_and_manual_request_bypass_debounce() {
        let policy = ReanalysisPolicy::default();
        let mut old = snapshot("sha256:a", 1_000_000);
        old.algorithm_version = "taste-0".into();
        assert_eq!(
            decide_taste_reanalysis(1_000_001, Some(&old), "sha256:a", &policy, false),
            ReanalysisDecision::Due(ReanalysisReason::AlgorithmChanged)
        );
        assert_eq!(
            decide_taste_reanalysis(1_000_001, Some(&old), "sha256:a", &policy, true),
            ReanalysisDecision::Due(ReanalysisReason::Manual)
        );
    }
}
