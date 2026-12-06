//! Layer 2 deterministic burst chunker (`SPEC.md` §4 Layer 2).
//!
//! Pure logic: no Tauri, no SQLite store, no network, no wall clock, no RNG.
//! Same `(events, config, now_ms)` ⇒ byte-for-byte identical closed bursts.
//!
//! Boundary rules and precedence (documented in `docs/PHASE2-NOTES.md`):
//! 1. **Between-event transitions** on an open burst when event `e` arrives:
//!    - `pause` (`e.t_ms - last.t_ms > config.pause_ms`) is checked **before** `node_jump`. If the author paused
//!      longer than `pause_ms` and then clicked another paragraph, a live worker ticking during the pause already
//!      closed the burst as `pause`; checking `pause` first makes live passes and full rebuilds agree 100%.
//!    - `node_jump` (`e.node_id != open.node_id`) closes the open burst before `e` starts a new one.
//! 2. **`focus` rows** (`kind = 'focus'`): close an open burst via `pause` or `node_jump` if applicable, but do not
//!    open a zero-edit burst of their own.
//! 3. **On-event (structural) triggers** close the burst containing `e` immediately (in precedence order):
//!    - `ai_resolution`: `e.kind == EventKind::ProposalResolved` (Phase 4 hook; checked before `big_delete` so
//!      accepting/modifying a long paragraph is `ai_resolution`, never `big_delete`).
//!    - `enter`: `e.op_type == OpType::Split` (mid-paragraph Enter) OR an insert/replace whose payload is `"\n\n"`
//!      (end-of-paragraph `paragraphEnter` in `src/editor/enter.ts`; a soft break `"\n"` does not close).
//!    - `paste`: `e.op_type == OpType::Paste`.
//!    - `big_delete`: `e.chars_del > config.big_delete_chars` (strict `>`).
//! 4. **Open tail**: after the last event, closes as `pause` iff `now_ms - last.t_ms > config.pause_ms`, with
//!    `t_end_ms = last.t_ms` (never `now_ms`), so a burst closed by the idle timer is identical on rebuild.

use serde::{Deserialize, Serialize};

pub const DEFAULT_PAUSE_MS: i64 = 4_000;
pub const PAUSE_MS_MIN: i64 = 3_000;
pub const PAUSE_MS_MAX: i64 = 5_000;
pub const DEFAULT_BIG_DELETE_CHARS: i64 = 20;
pub const DEFAULT_REWRITE_WINDOW_MS: i64 = 600_000;
pub const DEFAULT_HIGH_FRICTION_MIN_CHARS_INS: i64 = 40;
pub const DEFAULT_HIGH_FRICTION_DEL_INS_RATIO: f64 = 0.5;
pub const DEFAULT_HIGH_FRICTION_REWRITE_COUNT: i64 = 3;
pub const DEFAULT_HIGH_FRICTION_STALL_MS: i64 = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Change,
    Focus,
    ProposalResolved,
}

impl EventKind {
    pub fn from_sql(s: &str) -> Option<Self> {
        match s {
            "change" => Some(Self::Change),
            "focus" => Some(Self::Focus),
            "proposal_resolved" => Some(Self::ProposalResolved),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Change => "change",
            Self::Focus => "focus",
            Self::ProposalResolved => "proposal_resolved",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpType {
    Insert,
    Delete,
    Replace,
    Paste,
    Cut,
    Split,
    Merge,
    Focus,
    Accept,
    Modify,
    Dismiss,
}

impl OpType {
    pub fn from_sql(s: &str) -> Option<Self> {
        match s {
            "insert" => Some(Self::Insert),
            "delete" => Some(Self::Delete),
            "replace" => Some(Self::Replace),
            "paste" => Some(Self::Paste),
            "cut" => Some(Self::Cut),
            "split" => Some(Self::Split),
            "merge" => Some(Self::Merge),
            "focus" => Some(Self::Focus),
            "accept" => Some(Self::Accept),
            "modify" => Some(Self::Modify),
            "dismiss" => Some(Self::Dismiss),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Insert => "insert",
            Self::Delete => "delete",
            Self::Replace => "replace",
            Self::Paste => "paste",
            Self::Cut => "cut",
            Self::Split => "split",
            Self::Merge => "merge",
            Self::Focus => "focus",
            Self::Accept => "accept",
            Self::Modify => "modify",
            Self::Dismiss => "dismiss",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    Pause,
    NodeJump,
    Enter,
    Paste,
    BigDelete,
    AiResolution,
}

impl CloseReason {
    pub fn from_sql(s: &str) -> Option<Self> {
        match s {
            "pause" => Some(Self::Pause),
            "node_jump" => Some(Self::NodeJump),
            "enter" => Some(Self::Enter),
            "paste" => Some(Self::Paste),
            "big_delete" => Some(Self::BigDelete),
            "ai_resolution" => Some(Self::AiResolution),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::NodeJump => "node_jump",
            Self::Enter => "enter",
            Self::Paste => "paste",
            Self::BigDelete => "big_delete",
            Self::AiResolution => "ai_resolution",
        }
    }
}

/// Configuration for both the pure chunker and the Layer 2 worker/writer.
///
/// Serialized into `l2_bursts.config_json` on every row in declaration order so historical bursts remain
/// byte-for-byte reproducible even if defaults change later.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BurstConfig {
    pub pause_ms: i64,
    pub big_delete_chars: i64,
    pub rewrite_window_ms: i64,
    pub high_friction_min_chars_ins: i64,
    pub high_friction_del_ins_ratio: f64,
    pub high_friction_rewrite_count: i64,
    pub high_friction_stall_ms: i64,
}

impl Default for BurstConfig {
    fn default() -> Self {
        Self {
            pause_ms: DEFAULT_PAUSE_MS,
            big_delete_chars: DEFAULT_BIG_DELETE_CHARS,
            rewrite_window_ms: DEFAULT_REWRITE_WINDOW_MS,
            high_friction_min_chars_ins: DEFAULT_HIGH_FRICTION_MIN_CHARS_INS,
            high_friction_del_ins_ratio: DEFAULT_HIGH_FRICTION_DEL_INS_RATIO,
            high_friction_rewrite_count: DEFAULT_HIGH_FRICTION_REWRITE_COUNT,
            high_friction_stall_ms: DEFAULT_HIGH_FRICTION_STALL_MS,
        }
    }
}

impl BurstConfig {
    /// Deterministic JSON encoding of the thresholds stamped into `l2_bursts.config_json`.
    pub fn to_config_json(&self) -> String {
        serde_json::to_string(self).expect("BurstConfig serializes deterministically")
    }

    /// Validates that `pause_ms` falls within the user-configurable 3000–5000 ms range (`SPEC.md` §4).
    pub fn pause_ms_in_spec_range(&self) -> bool {
        (PAUSE_MS_MIN..=PAUSE_MS_MAX).contains(&self.pause_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct L1Event {
    pub tx_id: i64,
    pub kind: EventKind,
    pub t_ms: i64,
    pub node_id: String,
    pub op_type: OpType,
    pub chars_ins: i64,
    pub chars_del: i64,
    #[serde(default)]
    pub inserted: String,
}

/// Summary of an already-closed burst used to evaluate trailing `rewrite_count` on incremental passes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorBurst {
    pub node_id: String,
    pub t_end_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Burst {
    pub node_id: String,
    pub tx_first: i64,
    pub tx_last: i64,
    pub t_start_ms: i64,
    pub t_end_ms: i64,
    pub close_reason: CloseReason,
    pub chars_ins: i64,
    pub chars_del: i64,
    pub del_ins_ratio: Option<f64>,
    pub rewrite_count: i64,
    pub stall_ms: i64,
    pub high_friction: bool,
    pub config_json: String,
}

/// Named, configurable high-friction predicate (`SPEC.md` §4 Layer 2).
pub fn is_high_friction(
    chars_ins: i64,
    del_ins_ratio: Option<f64>,
    rewrite_count: i64,
    stall_ms: i64,
    config: &BurstConfig,
) -> bool {
    let high_del_ratio = chars_ins >= config.high_friction_min_chars_ins
        && del_ins_ratio.is_some_and(|r| r >= config.high_friction_del_ins_ratio);
    high_del_ratio
        || rewrite_count >= config.high_friction_rewrite_count
        || stall_ms >= config.high_friction_stall_ms
}

/// Returns `Some(CloseReason)` iff `event` itself is a structural boundary that closes a burst immediately.
pub fn structural_reason(event: &L1Event, config: &BurstConfig) -> Option<CloseReason> {
    if event.kind == EventKind::ProposalResolved {
        return Some(CloseReason::AiResolution);
    }
    if event.op_type == OpType::Split
        || (matches!(event.op_type, OpType::Insert | OpType::Replace) && event.inserted == "\n\n")
    {
        return Some(CloseReason::Enter);
    }
    if event.op_type == OpType::Paste {
        return Some(CloseReason::Paste);
    }
    if event.chars_del > config.big_delete_chars {
        return Some(CloseReason::BigDelete);
    }
    None
}

struct OpenBurst {
    node_id: String,
    tx_first: i64,
    tx_last: i64,
    t_start_ms: i64,
    last_t_ms: i64,
    chars_ins: i64,
    chars_del: i64,
    stall_ms: i64,
}

fn finalize_burst(
    open: OpenBurst,
    close_reason: CloseReason,
    history: &mut Vec<PriorBurst>,
    config: &BurstConfig,
    config_json: &str,
) -> Burst {
    let t_end_ms = open.last_t_ms.max(open.t_start_ms);
    let del_ins_ratio = if open.chars_ins == 0 {
        None
    } else {
        Some(open.chars_del as f64 / open.chars_ins as f64)
    };
    let rewrite_count = history
        .iter()
        .filter(|p| p.node_id == open.node_id && t_end_ms.saturating_sub(p.t_end_ms) <= config.rewrite_window_ms)
        .count() as i64;
    let high_friction = is_high_friction(open.chars_ins, del_ins_ratio, rewrite_count, open.stall_ms, config);

    history.push(PriorBurst { node_id: open.node_id.clone(), t_end_ms });

    Burst {
        node_id: open.node_id,
        tx_first: open.tx_first,
        tx_last: open.tx_last,
        t_start_ms: open.t_start_ms,
        t_end_ms,
        close_reason,
        chars_ins: open.chars_ins,
        chars_del: open.chars_del,
        del_ins_ratio,
        rewrite_count,
        stall_ms: open.stall_ms,
        high_friction,
        config_json: config_json.to_string(),
    }
}

/// Pure chunker over `events` (in ascending `tx_id` order), returning **closed bursts only**.
///
/// The open tail remains unemitted unless `now_ms - tail.last_t_ms > config.pause_ms`.
pub fn chunk(events: &[L1Event], config: &BurstConfig, now_ms: i64) -> Vec<Burst> {
    chunk_with_history(&[], events, config, now_ms)
}

/// Pure chunker seeded with prior closed bursts (`(node_id, t_end_ms)`) so incremental worker passes after a
/// persisted `tx_last` watermark compute the exact same `rewrite_count` as a full rebuild from `tx_id = 1`.
pub fn chunk_with_history(
    prior: &[PriorBurst],
    events: &[L1Event],
    config: &BurstConfig,
    now_ms: i64,
) -> Vec<Burst> {
    let config_json = config.to_config_json();
    let mut history: Vec<PriorBurst> = prior.to_vec();
    let mut out = Vec::new();
    let mut open: Option<OpenBurst> = None;

    for e in events {
        if let Some(cur) = open.as_ref() {
            if e.t_ms - cur.last_t_ms > config.pause_ms {
                out.push(finalize_burst(
                    open.take().unwrap(),
                    CloseReason::Pause,
                    &mut history,
                    config,
                    &config_json,
                ));
            } else if e.node_id != cur.node_id {
                out.push(finalize_burst(
                    open.take().unwrap(),
                    CloseReason::NodeJump,
                    &mut history,
                    config,
                    &config_json,
                ));
            }
        }

        if e.kind == EventKind::Focus {
            continue;
        }

        match open.as_mut() {
            Some(cur) => {
                let gap = (e.t_ms - cur.last_t_ms).max(0);
                cur.stall_ms = cur.stall_ms.max(gap);
                cur.tx_last = e.tx_id.max(cur.tx_last);
                cur.last_t_ms = e.t_ms;
                cur.chars_ins += e.chars_ins;
                cur.chars_del += e.chars_del;
            }
            None => {
                open = Some(OpenBurst {
                    node_id: e.node_id.clone(),
                    tx_first: e.tx_id,
                    tx_last: e.tx_id,
                    t_start_ms: e.t_ms,
                    last_t_ms: e.t_ms,
                    chars_ins: e.chars_ins,
                    chars_del: e.chars_del,
                    stall_ms: 0,
                });
            }
        }

        if let Some(reason) = structural_reason(e, config) {
            out.push(finalize_burst(
                open.take().unwrap(),
                reason,
                &mut history,
                config,
                &config_json,
            ));
        }
    }

    if let Some(cur) = open {
        if now_ms - cur.last_t_ms > config.pause_ms {
            out.push(finalize_burst(cur, CloseReason::Pause, &mut history, config, &config_json));
        }
    }

    out
}

#[cfg(test)]
include!("burst_tests.rs");
