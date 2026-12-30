//! The deterministic, streaming Layer 2 burst analyzer.
//!
//! This module is pure: ordered events and stored thresholds are its only
//! state. It performs no I/O, reads no observer clock, and uses no randomness.
//! Rebuilding all inputs from the start must produce exactly the snapshots an
//! incremental caller saw close, in the same order.

use std::collections::HashMap;

use super::types::*;

/// Direction of one explicit undo/redo record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Undo,
    Redo,
}

/// A closed burst remembered for the trailing rewrite window.
#[derive(Debug, Clone)]
struct RevisionRecord {
    post_id: String,
    node_id: Option<String>,
    t_end_hw_us: u64,
}

/// One explicit undo/redo record remembered for the trailing oscillation window.
#[derive(Debug, Clone)]
struct UndoRedoRecord {
    post_id: String,
    node_id: Option<String>,
    hw_ts_us: u64,
    direction: Direction,
}

/// One L0 record kept for the burst's dwell/flight pass and its L0 stall gaps.
#[derive(Debug, Clone)]
struct L0LogEntry {
    hw_ts_us: u64,
    kind: L0Kind,
    payload: L0Payload,
}

/// The still-open burst. It is not emitted until a closing rule fires.
#[derive(Debug, Clone)]
struct OpenBurst {
    post_id: String,
    node_id: Option<String>,
    tx_first: Option<i64>,
    tx_last: Option<i64>,
    t_start_hw_us: u64,
    t_end_hw_us: u64,
    chars_inserted: u64,
    chars_deleted: u64,
    undo_count: u64,
    redo_count: u64,
    undo_redo: Vec<(u64, Direction)>,
    l0_log: Vec<L0LogEntry>,
    last_l0_hw_ts: Option<u64>,
    stall_gaps: u64,
    max_gap_us: u64,
}

impl OpenBurst {
    fn new(event: &BurstEvent, thresholds: &BurstThresholds) -> Self {
        let mut open = Self {
            post_id: event.post_id.clone(),
            node_id: event.node_id.clone(),
            tx_first: None,
            tx_last: None,
            t_start_hw_us: event.hw_ts_us,
            t_end_hw_us: event.hw_ts_us,
            chars_inserted: 0,
            chars_deleted: 0,
            undo_count: 0,
            redo_count: 0,
            undo_redo: Vec::new(),
            l0_log: Vec::new(),
            last_l0_hw_ts: None,
            stall_gaps: 0,
            max_gap_us: 0,
        };
        open.absorb(event, thresholds);
        open
    }

    fn absorb(&mut self, event: &BurstEvent, thresholds: &BurstThresholds) {
        self.t_end_hw_us = event.hw_ts_us;
        if let Some(tx_id) = event.tx_id {
            if self.tx_first.is_none() {
                self.tx_first = Some(tx_id);
            }
            self.tx_last = Some(tx_id);
        }
        if let Some(edit) = &event.edit {
            self.chars_inserted += scalar_count(&edit.inserted);
            self.chars_deleted += scalar_count(&edit.deleted);
        }
        if let Some(pulse) = &event.pulse {
            if let Some(previous) = self.last_l0_hw_ts {
                let gap = event.hw_ts_us.saturating_sub(previous);
                if gap > self.max_gap_us {
                    self.max_gap_us = gap;
                }
                // `>=`: an internal gap at or above the stall threshold counts.
                if gap >= thresholds.stall_gap_us {
                    self.stall_gaps += 1;
                }
            }
            self.last_l0_hw_ts = Some(event.hw_ts_us);
            self.l0_log.push(L0LogEntry {
                hw_ts_us: event.hw_ts_us,
                kind: pulse.kind,
                payload: pulse.payload.clone(),
            });
        }
        if let Some(direction) = explicit_direction(event) {
            match direction {
                Direction::Undo => self.undo_count += 1,
                Direction::Redo => self.redo_count += 1,
            }
            self.undo_redo.push((event.hw_ts_us, direction));
        }
    }
}

fn scalar_count(text: &str) -> u64 {
    text.chars().count() as u64
}

/// The explicit undo/redo record an event carries, if any.
///
/// An L0 `undo`/`redo` and an L1 structural `undo`/`redo` on the same fused
/// event are one record, not two. Undo wins if a malformed event sets both.
fn explicit_direction(event: &BurstEvent) -> Option<Direction> {
    let pulse = event.pulse.as_ref().map(|p| p.kind);
    let undo = pulse == Some(L0Kind::Undo) || event.signals.undo;
    let redo = pulse == Some(L0Kind::Redo) || event.signals.redo;
    if undo {
        Some(Direction::Undo)
    } else if redo {
        Some(Direction::Redo)
    } else {
        None
    }
}

/// The structural reason this event closes the burst it belongs to, in the
/// contract's precedence order: `ai_resolution`, `enter`, `paste`, `big_delete`,
/// `undo`. Pause and node-jump are checked before this, on the event's arrival.
fn structural_reason(event: &BurstEvent, thresholds: &BurstThresholds) -> Option<CloseReason> {
    if event.signals.ai_resolution {
        return Some(CloseReason::AiResolution);
    }
    if event.signals.enter {
        return Some(CloseReason::Enter);
    }
    if event
        .pulse
        .as_ref()
        .is_some_and(|p| p.kind == L0Kind::Paste && p.payload.line_count.unwrap_or(0) > 1)
    {
        return Some(CloseReason::Paste);
    }
    if event
        .edit
        .as_ref()
        .is_some_and(|e| scalar_count(&e.deleted) > thresholds.big_delete_chars)
    {
        return Some(CloseReason::BigDelete);
    }
    if explicit_direction(event) == Some(Direction::Undo) {
        return Some(CloseReason::Undo);
    }
    None
}

/// Dwell and flight samples for one burst's L0 log.
///
/// Pairing is per burst: `held` starts empty for every burst, so a keydown from
/// the previous burst is never used and a keyup whose keydown was in the
/// previous burst yields no dwell. Flight pairs are the adjacent non-repeat
/// typing keydowns *in this burst*; the earlier key's matching keyup must also
/// be in this burst, otherwise that pair yields no sample. The later keydown
/// may precede that keyup, which produces a signed negative (rollover) flight.
///
/// The composition rules follow `docs/TRACE_SCHEMA.md` §4: composition start clears held
/// keys and starts a timing break; composition end closes the segment, so the
/// next typing keydown has no prior flight.
fn timing_samples(log: &[L0LogEntry]) -> (Vec<i64>, Vec<i64>) {
    struct KeyDownSample {
        hw_ts_us: u64,
        keyup_hw_ts_us: Option<u64>,
    }

    let mut downs: Vec<KeyDownSample> = Vec::new();
    let mut held: HashMap<String, usize> = HashMap::new();
    let mut dwell = Vec::new();
    let mut flight_pairs: Vec<(usize, u64)> = Vec::new();
    let mut previous_typing_down: Option<usize> = None;

    for entry in log {
        match entry.kind {
            L0Kind::CompositionStart => {
                held.clear();
                previous_typing_down = None;
            }
            L0Kind::CompositionEnd => {
                previous_typing_down = None;
            }
            L0Kind::KeyDown => {
                if !entry.payload.is_typing_keydown() {
                    continue;
                }
                let Some(code) = entry.payload.code.as_deref() else {
                    continue;
                };
                if let Some(previous) = previous_typing_down {
                    // The previous key's keyup may arrive after this keydown
                    // (a rollover); record the adjacent pair and resolve it once
                    // the whole burst has been scanned.
                    flight_pairs.push((previous, entry.hw_ts_us));
                }
                downs.push(KeyDownSample {
                    hw_ts_us: entry.hw_ts_us,
                    keyup_hw_ts_us: None,
                });
                let index = downs.len() - 1;
                held.insert(code.to_owned(), index);
                previous_typing_down = Some(index);
            }
            L0Kind::KeyUp => {
                if !entry.payload.is_typing_keyup() {
                    continue;
                }
                let Some(code) = entry.payload.code.as_deref() else {
                    continue;
                };
                if let Some(index) = held.remove(code) {
                    let sample = &mut downs[index];
                    let keyup = entry.hw_ts_us;
                    sample.keyup_hw_ts_us = Some(keyup);
                    // Dwell is contractually non-negative. The raw timestamps are
                    // never sorted, so guard a backwards clock sample with 0.
                    dwell.push(keyup.saturating_sub(sample.hw_ts_us) as i64);
                }
            }
            _ => {}
        }
    }

    let mut flights = Vec::with_capacity(flight_pairs.len());
    for (previous, later_hw_ts_us) in flight_pairs {
        if let Some(keyup) = downs[previous].keyup_hw_ts_us {
            flights.push(later_hw_ts_us as i64 - keyup as i64);
        }
    }

    (dwell, flights)
}

/// Non-rollover flights strictly greater than
/// `max(rhythm_break_floor_us, rhythm_break_factor * median positive flight)`.
///
/// The median is the contract's nearest-rank p50 over the burst's positive
/// flights (zero when there are none). A flight exactly on the threshold is
/// not a break.
fn count_rhythm_breaks(flights: &[i64], thresholds: &BurstThresholds) -> u64 {
    let positives: Vec<i64> = flights.iter().copied().filter(|f| *f > 0).collect();
    let median = Summary::from_samples(positives).p50_us.unwrap_or(0);
    let threshold = u128::from(thresholds.rhythm_break_floor_us)
        .max(u128::from(thresholds.rhythm_break_factor) * median.max(0) as u128);
    flights
        .iter()
        .filter(|f| **f >= 0 && (**f as u128) > threshold)
        .count() as u64
}

/// Stateful, incremental form of the pure chunker.
///
/// Feed ordered events with [`push`](Self::push); every snapshot it returns is
/// already closed and independent of later input. Call
/// [`flush`](Self::flush) as the observer clock advances. A trailing burst is
/// only closed by `flush` when the gap is strictly greater than `pause_us`, and
/// its `t_end_hw_us` is the last event's timestamp — never `now_hw_us`.
///
/// The analyzer retains only the trailing-window history it needs for
/// `rewrite_count` and `undo_redo_oscillations`, so a full rebuild with
/// [`analyze`] over the same ordered events and thresholds returns the same
/// snapshots as an incremental run.
#[derive(Debug, Clone)]
pub struct BurstAnalyzer {
    thresholds: BurstThresholds,
    open: Option<OpenBurst>,
    revisions: Vec<RevisionRecord>,
    undo_redo_history: Vec<UndoRedoRecord>,
}

impl BurstAnalyzer {
    /// Creates an analyzer that applies `thresholds` to every burst it emits.
    pub fn new(thresholds: BurstThresholds) -> Self {
        Self {
            thresholds,
            open: None,
            revisions: Vec::new(),
            undo_redo_history: Vec::new(),
        }
    }

    /// The thresholds this analyzer stamps into every snapshot.
    pub fn thresholds(&self) -> &BurstThresholds {
        &self.thresholds
    }

    /// Whether a burst is currently open (not yet emitted).
    pub fn has_open_burst(&self) -> bool {
        self.open.is_some()
    }

    /// Processes one ordered event and returns every burst it closes.
    ///
    /// At most two snapshots are returned: the open burst closed by a pause or
    /// node jump, and then the incoming event's own one-event burst if the
    /// event is structural (it is included in that new burst at `tx_last`).
    pub fn push(&mut self, event: &BurstEvent) -> Vec<DiffSnapshot> {
        let mut closed = Vec::new();

        let boundary = match &self.open {
            Some(open) => {
                let paused =
                    event.hw_ts_us.saturating_sub(open.t_end_hw_us) > self.thresholds.pause_us;
                let jumped = open.post_id != event.post_id || open.node_id != event.node_id;
                if paused {
                    Some(CloseReason::Pause)
                } else if jumped {
                    Some(CloseReason::NodeJump)
                } else {
                    None
                }
            }
            None => None,
        };
        if let Some(reason) = boundary {
            closed.push(self.finalize(reason));
        }

        match &mut self.open {
            Some(open) => open.absorb(event, &self.thresholds),
            None => self.open = Some(OpenBurst::new(event, &self.thresholds)),
        }

        if let Some(reason) = structural_reason(event, &self.thresholds) {
            closed.push(self.finalize(reason));
        }
        closed
    }

    /// Processes an ordered batch and returns every burst it closes.
    pub fn push_all(&mut self, events: &[BurstEvent]) -> Vec<DiffSnapshot> {
        let mut closed = Vec::new();
        for event in events {
            closed.extend(self.push(event));
        }
        closed
    }

    /// Advances the observer clock. If a burst is open and `now_hw_us` is
    /// strictly more than `pause_us` after its last event, closes that burst as
    /// `pause` and returns the snapshot. Otherwise returns `None`; calling this
    /// again is harmless (it is idempotent once nothing is open).
    pub fn flush(&mut self, now_hw_us: u64) -> Option<DiffSnapshot> {
        let should_close = self.open.as_ref().is_some_and(|open| {
            now_hw_us.saturating_sub(open.t_end_hw_us) > self.thresholds.pause_us
        });
        if should_close {
            Some(self.finalize(CloseReason::Pause))
        } else {
            None
        }
    }

    /// Closes the open burst and builds its draft snapshot, updating the
    /// trailing-window histories only after the snapshot's counts are taken.
    fn finalize(&mut self, reason: CloseReason) -> DiffSnapshot {
        let open = self
            .open
            .take()
            .expect("finalize is called only with an open burst");
        let thresholds = self.thresholds;
        let (dwell, flights) = timing_samples(&open.l0_log);
        let flight_summary = Summary::from_samples(flights.clone());
        let dwell_summary = Summary::from_samples(dwell);

        let rollover_count = flights.iter().filter(|f| **f < 0).count() as u64;
        let rollover_rate = if flights.is_empty() {
            None
        } else {
            Some(rollover_count as f64 / flights.len() as f64)
        };
        let rhythm_breaks = count_rhythm_breaks(&flights, &thresholds);

        let revision = open.chars_inserted > 0 && open.chars_deleted > 0;
        let window_start = open
            .t_end_hw_us
            .saturating_sub(thresholds.rewrite_window_us);

        let rewrite_count = self
            .revisions
            .iter()
            .filter(|record| {
                record.post_id == open.post_id
                    && record.node_id == open.node_id
                    && record.t_end_hw_us >= window_start
                    && record.t_end_hw_us <= open.t_end_hw_us
            })
            .count() as u64
            + u64::from(revision);

        let mut directions: Vec<Direction> = self
            .undo_redo_history
            .iter()
            .filter(|record| {
                record.post_id == open.post_id
                    && record.node_id == open.node_id
                    && record.hw_ts_us >= window_start
                    && record.hw_ts_us <= open.t_end_hw_us
            })
            .map(|record| record.direction)
            .collect();
        directions.extend(
            open.undo_redo
                .iter()
                .filter(|(hw_ts_us, _)| *hw_ts_us >= window_start && *hw_ts_us <= open.t_end_hw_us)
                .map(|(_, direction)| *direction),
        );
        let undo_redo_oscillations = directions
            .windows(2)
            .filter(|pair| pair[0] != pair[1])
            .count() as u64;

        if revision {
            self.revisions.push(RevisionRecord {
                post_id: open.post_id.clone(),
                node_id: open.node_id.clone(),
                t_end_hw_us: open.t_end_hw_us,
            });
        }
        for (hw_ts_us, direction) in &open.undo_redo {
            self.undo_redo_history.push(UndoRedoRecord {
                post_id: open.post_id.clone(),
                node_id: open.node_id.clone(),
                hw_ts_us: *hw_ts_us,
                direction: *direction,
            });
        }

        let del_ins_ratio = if open.chars_inserted > 0 {
            Some(open.chars_deleted as f64 / open.chars_inserted as f64)
        } else {
            None
        };
        let ratio_rule = open.chars_inserted >= thresholds.high_friction_min_chars_inserted
            && del_ins_ratio.is_some_and(|ratio| ratio >= thresholds.high_friction_del_ins_ratio);
        let high_friction = ratio_rule
            || rewrite_count >= thresholds.high_friction_rewrite_count
            || undo_redo_oscillations >= thresholds.high_friction_oscillations
            || rhythm_breaks >= thresholds.high_friction_rhythm_breaks
            || open.stall_gaps >= thresholds.high_friction_stall_gaps;

        DiffSnapshot {
            schema: SNAPSHOT_SCHEMA.to_string(),
            burst_id: None,
            post_id: open.post_id,
            node_id: open.node_id,
            tx_first: open.tx_first,
            tx_last: open.tx_last,
            t_start_hw_us: open.t_start_hw_us,
            t_end_hw_us: open.t_end_hw_us,
            close_reason: reason,
            chars_inserted: open.chars_inserted,
            chars_deleted: open.chars_deleted,
            del_ins_ratio,
            rewrite_count,
            undo_count: open.undo_count,
            redo_count: open.redo_count,
            undo_redo_oscillations,
            dwell: dwell_summary,
            flight: flight_summary,
            rollover_count,
            rollover_rate,
            rhythm_breaks,
            stall_gaps: open.stall_gaps,
            max_gap_us: open.max_gap_us,
            high_friction,
            thresholds,
        }
    }
}

/// Runs the pure chunker over a complete ordered input and returns every burst
/// closed by an event, followed by the trailing open burst if `now_hw_us` is
/// strictly more than `pause_us` after its last event.
///
/// The returned snapshots are drafts: `burst_id` is `None`. After the store
/// assigns ids, call [`DiffSnapshot::with_burst_id`]. The trailing burst that is
/// still within the pause window at `now_hw_us` is intentionally not returned;
/// feed more events or call [`BurstAnalyzer::flush`] with a later clock.
pub fn analyze(
    events: &[BurstEvent],
    thresholds: &BurstThresholds,
    now_hw_us: u64,
) -> Vec<DiffSnapshot> {
    let mut analyzer = BurstAnalyzer::new(*thresholds);
    let mut closed = analyzer.push_all(events);
    if let Some(snapshot) = analyzer.flush(now_hw_us) {
        closed.push(snapshot);
    }
    closed
}
