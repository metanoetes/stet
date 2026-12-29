//! Contract tests for the deterministic Layer 2 burst analyzer
//! (`docs/PULSE_SCHEMA.md` §5). All inputs are synthetic and deterministic.

use stet_vault::burst::*;

const POST: &str = "p_test";
const NODE: &str = "n_test";

fn base(hw_ts_us: u64) -> BurstEvent {
    BurstEvent {
        post_id: POST.to_string(),
        node_id: Some(NODE.to_string()),
        tx_id: None,
        hw_ts_us,
        pulse: None,
        edit: None,
        signals: StructuralSignals::default(),
    }
}

fn tx(mut event: BurstEvent, tx_id: i64) -> BurstEvent {
    event.tx_id = Some(tx_id);
    event
}

fn on(mut event: BurstEvent, node: &str) -> BurstEvent {
    event.node_id = Some(node.to_string());
    event
}

fn with_signals(mut event: BurstEvent, change: impl FnOnce(&mut StructuralSignals)) -> BurstEvent {
    change(&mut event.signals);
    event
}

fn pulse_kind(hw_ts_us: u64, kind: L0Kind) -> BurstEvent {
    let mut event = base(hw_ts_us);
    event.pulse = Some(L0Event {
        kind,
        payload: L0Payload::default(),
    });
    event
}

fn pulse_with_line_count(hw_ts_us: u64, kind: L0Kind, line_count: u32) -> BurstEvent {
    let mut event = pulse_kind(hw_ts_us, kind);
    event.pulse.as_mut().unwrap().payload.line_count = Some(line_count);
    event
}

fn down(hw_ts_us: u64, code: &str) -> BurstEvent {
    let mut event = pulse_kind(hw_ts_us, L0Kind::KeyDown);
    let payload = &mut event.pulse.as_mut().unwrap().payload;
    payload.typing_key = true;
    payload.key = Some("a".to_string());
    payload.code = Some(code.to_string());
    event
}

fn up(hw_ts_us: u64, code: &str) -> BurstEvent {
    let mut event = down(hw_ts_us, code);
    event.pulse.as_mut().unwrap().kind = L0Kind::KeyUp;
    event
}

fn repeat_down(hw_ts_us: u64, code: &str) -> BurstEvent {
    let mut event = down(hw_ts_us, code);
    event.pulse.as_mut().unwrap().payload.repeat = true;
    event
}

fn non_typing_down(hw_ts_us: u64, code: &str) -> BurstEvent {
    let mut event = pulse_kind(hw_ts_us, L0Kind::KeyDown);
    let payload = &mut event.pulse.as_mut().unwrap().payload;
    payload.typing_key = false;
    payload.key = Some("Shift".to_string());
    payload.code = Some(code.to_string());
    payload.modifiers.shift = true;
    event
}

fn edit(hw_ts_us: u64, inserted: &str, deleted: &str) -> BurstEvent {
    let mut event = base(hw_ts_us);
    event.edit = Some(L1Edit {
        inserted: inserted.to_string(),
        deleted: deleted.to_string(),
    });
    event
}

fn undo(hw_ts_us: u64) -> BurstEvent {
    pulse_kind(hw_ts_us, L0Kind::Undo)
}

fn redo(hw_ts_us: u64) -> BurstEvent {
    pulse_kind(hw_ts_us, L0Kind::Redo)
}

/// Builds consecutive typing pairs with the requested dwells. `flights[i]` is
/// the gap from pair i's keyup to pair i+1's keydown, so it may be negative
/// (a rollover) as long as the next keydown is still after its own keydown.
fn typing_run(dwells: &[i64], flights: &[i64]) -> Vec<BurstEvent> {
    let mut events = Vec::new();
    let mut timestamp = 0i64;
    for (index, dwell) in dwells.iter().enumerate() {
        let code = format!("Key{index}");
        events.push(down(timestamp as u64, &code));
        let keyup = timestamp + dwell;
        events.push(up(keyup as u64, &code));
        timestamp = keyup;
        if let Some(flight) = flights.get(index) {
            timestamp += flight;
        }
    }
    events
}

#[test]
fn thresholds_defaults_and_field_names_match_the_contract() {
    let thresholds = BurstThresholds::default();
    assert_eq!(thresholds.pause_us, 8_000_000);
    assert_eq!(thresholds.big_delete_chars, 20);
    assert_eq!(thresholds.rewrite_window_us, 600_000_000);
    assert_eq!(thresholds.stall_gap_us, 1_500_000);
    assert_eq!(thresholds.rhythm_break_floor_us, 500_000);
    assert_eq!(thresholds.rhythm_break_factor, 2);
    assert_eq!(thresholds.high_friction_min_chars_inserted, 40);
    assert_eq!(thresholds.high_friction_del_ins_ratio, 0.5);
    assert_eq!(thresholds.high_friction_rewrite_count, 3);
    assert_eq!(thresholds.high_friction_oscillations, 2);
    assert_eq!(thresholds.high_friction_rhythm_breaks, 3);
    assert_eq!(thresholds.high_friction_stall_gaps, 2);

    let json = serde_json::to_value(thresholds).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "pause_us": 8000000,
            "big_delete_chars": 20,
            "rewrite_window_us": 600000000,
            "stall_gap_us": 1500000,
            "rhythm_break_floor_us": 500000,
            "rhythm_break_factor": 2,
            "high_friction_min_chars_inserted": 40,
            "high_friction_del_ins_ratio": 0.5,
            "high_friction_rewrite_count": 3,
            "high_friction_oscillations": 2,
            "high_friction_rhythm_breaks": 3,
            "high_friction_stall_gaps": 2
        })
    );
    assert_eq!(json.as_object().unwrap().len(), 12);

    // Missing fields fall back to the defaults, and stored thresholds round-trip.
    let partial: BurstThresholds = serde_json::from_str(r#"{"pause_us":3000000}"#).unwrap();
    assert_eq!(partial.pause_us, 3_000_000);
    assert_eq!(partial.big_delete_chars, 20);
    let round_trip: BurstThresholds = serde_json::from_value(json).unwrap();
    assert_eq!(round_trip, thresholds);

    assert_eq!(thresholds.validate(), Ok(()));
    assert!(BurstThresholds {
        pause_us: 2_999_999,
        ..thresholds
    }
    .validate()
    .is_err());
    assert!(BurstThresholds {
        pause_us: 15_000_001,
        ..thresholds
    }
    .validate()
    .is_err());
}

#[test]
fn canonical_l0_event_json_deserializes_into_our_input() {
    let raw = serde_json::json!({
        "session_id": "s_1",
        "doc_id": "p_1",
        "node_id": "n_1",
        "seq": 1,
        "hw_ts_us": 1000,
        "kind": "keydown",
        "payload": {
            "clock_source": "event_timeStamp",
            "key": "a",
            "code": "KeyA",
            "repeat": false,
            "is_composing": false,
            "modifiers": { "alt": false, "ctrl": false, "meta": false, "shift": false },
            "typing_key": true,
            "flight_us": null,
            "rollover": false
        }
    });
    let l0: L0Event = serde_json::from_value(raw).unwrap();
    assert_eq!(l0.kind, L0Kind::KeyDown);
    assert!(l0.payload.is_typing_keydown());
    assert_eq!(l0.payload.code.as_deref(), Some("KeyA"));

    let after_edit_kind: serde_json::Value = serde_json::json!({
        "kind": "beforeinput",
        "payload": { "clock_source": "event_timeStamp", "input_type": "insertText", "data": "x",
                     "is_composing": false, "range": null }
    });
    let beforeinput: L0Event = serde_json::from_value(after_edit_kind).unwrap();
    assert_eq!(beforeinput.kind, L0Kind::BeforeInput);
    assert!(!beforeinput.payload.typing_key);
}

#[test]
fn pause_is_strictly_greater_and_t_end_is_the_last_event_time() {
    let thresholds = BurstThresholds::default();
    let pause = thresholds.pause_us;
    let first = tx(edit(1_000, "a", ""), 1);
    let at_boundary = tx(edit(1_000 + pause, "b", ""), 2);
    let just_over = tx(edit(1_000 + 2 * pause + 1, "c", ""), 3);

    let at_boundary_snaps = analyze(
        &[first.clone(), at_boundary.clone()],
        &thresholds,
        first.hw_ts_us + pause,
    );
    assert!(
        at_boundary_snaps.is_empty(),
        "gap == pause_us must not close"
    );

    let observer_now = just_over.hw_ts_us + 50 * pause;
    let snapshots = analyze(
        &[first, at_boundary.clone(), just_over.clone()],
        &thresholds,
        observer_now,
    );
    assert_eq!(snapshots.len(), 2);

    let closed = &snapshots[0];
    assert_eq!(closed.close_reason, CloseReason::Pause);
    assert_eq!(closed.t_start_hw_us, 1_000);
    assert_eq!(closed.t_end_hw_us, at_boundary.hw_ts_us);
    assert_ne!(closed.t_end_hw_us, observer_now);
    assert_eq!(
        closed.chars_inserted, 2,
        "the event after the pause starts the next burst"
    );
    assert_eq!(closed.tx_first, Some(1));
    assert_eq!(closed.tx_last, Some(2));

    let tail = &snapshots[1];
    assert_eq!(tail.t_start_hw_us, just_over.hw_ts_us);
    assert_eq!(
        tail.t_end_hw_us, just_over.hw_ts_us,
        "flush must not stamp observer time"
    );
    assert_eq!(tail.close_reason, CloseReason::Pause);
    assert_eq!(tail.chars_inserted, 1);
}

#[test]
fn pause_wins_over_node_jump() {
    let thresholds = BurstThresholds::default();
    let pause = thresholds.pause_us;

    let long_gap = analyze(
        &[edit(0, "a", ""), on(edit(pause + 1, "b", ""), "n_other")],
        &thresholds,
        pause + 1,
    );
    assert_eq!(long_gap.len(), 1);
    assert_eq!(long_gap[0].close_reason, CloseReason::Pause);
    assert_eq!(long_gap[0].node_id.as_deref(), Some(NODE));
    assert_eq!(long_gap[0].t_end_hw_us, 0);
    assert_eq!(long_gap[0].chars_inserted, 1);

    let same_instant = analyze(
        &[edit(0, "a", ""), on(edit(pause, "b", ""), "n_other")],
        &thresholds,
        pause,
    );
    assert_eq!(same_instant.len(), 1);
    assert_eq!(same_instant[0].close_reason, CloseReason::NodeJump);
    assert_eq!(same_instant[0].node_id.as_deref(), Some(NODE));
    assert_eq!(same_instant[0].t_end_hw_us, 0);
    assert_eq!(same_instant[0].chars_inserted, 1);
}

#[test]
fn pause_closes_before_an_incoming_structural_undo() {
    let thresholds = BurstThresholds::default();
    let pause = thresholds.pause_us;

    let snapshots = analyze(&[edit(0, "a", ""), undo(pause + 1)], &thresholds, pause + 1);
    assert_eq!(
        snapshots.len(),
        2,
        "the pause closes the prior burst, and undo closes its own"
    );
    assert_eq!(snapshots[0].close_reason, CloseReason::Pause);
    assert_eq!(snapshots[0].chars_inserted, 1);
    assert_eq!(snapshots[0].t_end_hw_us, 0);
    assert_eq!(snapshots[1].close_reason, CloseReason::Undo);
    assert_eq!(snapshots[1].t_start_hw_us, pause + 1);
    assert_eq!(snapshots[1].t_end_hw_us, pause + 1);
    assert_eq!(snapshots[1].undo_count, 1);
    assert_eq!(snapshots[1].chars_inserted, 0);

    let boundary = analyze(&[edit(0, "a", ""), undo(pause)], &thresholds, pause);
    assert_eq!(boundary.len(), 1, "gap == pause_us stays in the same burst");
    assert_eq!(boundary[0].close_reason, CloseReason::Undo);
    assert_eq!(boundary[0].chars_inserted, 1);
    assert_eq!(boundary[0].undo_count, 1);
    assert_eq!(boundary[0].t_start_hw_us, 0);
    assert_eq!(boundary[0].t_end_hw_us, pause);
}

#[test]
fn node_jump_closes_before_an_incoming_structural_event() {
    let thresholds = BurstThresholds::default();
    let snapshots = analyze(
        &[edit(0, "a", ""), on(undo(100), "n_other")],
        &thresholds,
        100,
    );
    assert_eq!(snapshots.len(), 2);
    assert_eq!(snapshots[0].close_reason, CloseReason::NodeJump);
    assert_eq!(snapshots[0].node_id.as_deref(), Some(NODE));
    assert_eq!(snapshots[0].t_end_hw_us, 0);
    assert_eq!(snapshots[0].chars_inserted, 1);
    assert_eq!(snapshots[1].close_reason, CloseReason::Undo);
    assert_eq!(snapshots[1].node_id.as_deref(), Some("n_other"));
    assert_eq!(snapshots[1].t_start_hw_us, 100);
    assert_eq!(snapshots[1].undo_count, 1);
}

#[test]
fn every_structural_trigger_closes_the_burst_it_belongs_to() {
    let thresholds = BurstThresholds::default();
    let triggers = [
        (
            with_signals(edit(100, "b", ""), |signals| signals.ai_resolution = true),
            CloseReason::AiResolution,
        ),
        (
            with_signals(edit(100, "b", ""), |signals| signals.enter = true),
            CloseReason::Enter,
        ),
        (
            pulse_with_line_count(100, L0Kind::Paste, 2),
            CloseReason::Paste,
        ),
        (edit(100, "", &"x".repeat(21)), CloseReason::BigDelete),
        (undo(100), CloseReason::Undo),
    ];

    for (trigger, expected) in triggers {
        let events = [edit(0, "a", ""), trigger];
        let snapshots = analyze(&events, &thresholds, 100);
        assert_eq!(snapshots.len(), 1, "{expected:?}");
        let snapshot = &snapshots[0];
        assert_eq!(snapshot.close_reason, expected);
        assert_eq!(snapshot.t_start_hw_us, 0);
        assert_eq!(
            snapshot.t_end_hw_us, 100,
            "the closing event is included at tx_last"
        );
        assert!(snapshot.chars_inserted >= 1);
    }

    // L1 structural signals (explicit undo/redo) are the same first-class records.
    let l1_undo = with_signals(base(100), |signals| signals.undo = true);
    let snapshots = analyze(&[edit(0, "a", ""), l1_undo], &thresholds, 100);
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].close_reason, CloseReason::Undo);
    assert_eq!(snapshots[0].undo_count, 1);
}

#[test]
fn strict_structural_boundaries_paste_and_big_delete() {
    let thresholds = BurstThresholds::default();

    // A single-line paste does not close: the following undo must see one burst.
    let single_line_paste = pulse_with_line_count(100, L0Kind::Paste, 1);
    assert!(analyze(
        &[edit(0, "a", ""), single_line_paste.clone()],
        &thresholds,
        100
    )
    .is_empty());
    let snapshots = analyze(
        &[edit(0, "a", ""), single_line_paste, undo(200)],
        &thresholds,
        200,
    );
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].close_reason, CloseReason::Undo);
    assert_eq!(snapshots[0].t_start_hw_us, 0);
    assert_eq!(snapshots[0].t_end_hw_us, 200);

    // Exactly 20 deleted scalars is not a big delete; 21 is. Twenty emoji are
    // 20 scalars, 40 UTF-16 code units, and 80 UTF-8 bytes: only the scalar
    // count may drive the boundary.
    assert!(analyze(
        &[edit(0, "a", ""), edit(100, "", &"😀".repeat(20))],
        &thresholds,
        100
    )
    .is_empty());
    let snapshots = analyze(
        &[edit(0, "a", ""), edit(100, "", &"😀".repeat(21))],
        &thresholds,
        100,
    );
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].close_reason, CloseReason::BigDelete);
    assert_eq!(snapshots[0].chars_deleted, 21);

    // Redo never closes a burst.
    assert!(analyze(&[edit(0, "a", ""), redo(100)], &thresholds, 100).is_empty());
}

#[test]
fn structural_precedence_is_ai_resolution_enter_paste_big_delete_undo() {
    let thresholds = BurstThresholds::default();
    let deleted = "z".repeat(30);

    let all = {
        let mut event = edit(100, "", &deleted);
        event.signals = StructuralSignals {
            ai_resolution: true,
            enter: true,
            undo: true,
            redo: false,
        };
        event.pulse = Some(L0Event {
            kind: L0Kind::Paste,
            payload: L0Payload {
                line_count: Some(2),
                ..L0Payload::default()
            },
        });
        event
    };
    let no_ai = {
        let mut event = all.clone();
        event.signals.ai_resolution = false;
        event
    };
    let no_enter = {
        let mut event = no_ai.clone();
        event.signals.enter = false;
        event
    };
    let no_paste = {
        let mut event = no_enter.clone();
        event.pulse = None;
        event
    };
    let just_undo = with_signals(base(100), |signals| signals.undo = true);

    let cases = [
        (all, CloseReason::AiResolution),
        (no_ai, CloseReason::Enter),
        (no_enter, CloseReason::Paste),
        (no_paste, CloseReason::BigDelete),
        (just_undo, CloseReason::Undo),
    ];
    for (trigger, expected) in cases {
        let snapshots = analyze(&[edit(0, "a", ""), trigger], &thresholds, 100);
        assert_eq!(snapshots.len(), 1, "{expected:?}");
        assert_eq!(snapshots[0].close_reason, expected);
        assert_eq!(snapshots[0].t_end_hw_us, 100);
    }
}

#[test]
fn chars_are_unicode_scalars_and_ratios_and_revisions_follow_the_contract() {
    let thresholds = BurstThresholds::default();

    // "aé😀" is 3 scalars (7 UTF-8 bytes, 5 UTF-16 code units); "😀😀" is 2.
    let snapshots = analyze(
        &[
            tx(edit(1_000, "aé😀", "😀😀"), 1),
            tx(edit(2_000, "b", ""), 2),
            with_signals(edit(3_000, "", ""), |signals| signals.enter = true),
        ],
        &thresholds,
        3_000,
    );
    assert_eq!(snapshots.len(), 1);
    let snapshot = &snapshots[0];
    assert_eq!(snapshot.chars_inserted, 4);
    assert_eq!(snapshot.chars_deleted, 2);
    assert_eq!(snapshot.del_ins_ratio, Some(0.5));
    assert_eq!(snapshot.rewrite_count, 1, "a revision burst counts itself");
    assert!(snapshot.is_revision());
    assert_eq!(snapshot.close_reason, CloseReason::Enter);

    // Deletion only: inserted == 0, so the ratio is null and it is not a revision.
    let deletion_only = analyze(
        &[
            edit(100, "", "deleted"),
            with_signals(edit(200, "", ""), |signals| signals.enter = true),
        ],
        &thresholds,
        200,
    );
    assert_eq!(deletion_only[0].chars_inserted, 0);
    assert_eq!(deletion_only[0].chars_deleted, 7);
    assert_eq!(deletion_only[0].del_ins_ratio, None);
    assert_eq!(deletion_only[0].rewrite_count, 0);
    assert!(!deletion_only[0].is_revision());

    // Insertion only: ratio is zero, and it is not a revision either.
    let insertion_only = analyze(
        &[
            edit(100, "abc", ""),
            with_signals(edit(200, "", ""), |signals| signals.enter = true),
        ],
        &thresholds,
        200,
    );
    assert_eq!(insertion_only[0].chars_inserted, 3);
    assert_eq!(insertion_only[0].del_ins_ratio, Some(0.0));
    assert_eq!(insertion_only[0].rewrite_count, 0);
    assert!(!insertion_only[0].is_revision());
}

#[test]
fn rewrite_count_uses_the_inclusive_trailing_window_same_post_and_node() {
    let thresholds = BurstThresholds::default();
    let window = thresholds.rewrite_window_us;

    let revision_burst =
        |end: u64| -> Vec<BurstEvent> { vec![edit(end - 10, "a", "b"), undo(end)] };
    let insertion_burst =
        |end: u64| -> Vec<BurstEvent> { vec![edit(end - 10, "a", ""), undo(end)] };

    let first = 1_000_000_000u64;
    let second = 1_100_000_000u64;
    let third = 1_500_000_000u64;
    let fourth = 1_600_000_000u64;
    let fifth = 1_600_000_001u64;

    let mut events = Vec::new();
    events.extend(revision_burst(first));
    events.extend(insertion_burst(second));
    events.extend(revision_burst(third));
    events.extend(revision_burst(fourth));
    events.extend(revision_burst(fifth));

    let snapshots = analyze(&events, &thresholds, fifth);
    assert_eq!(snapshots.len(), 5);
    let counts: Vec<u64> = snapshots.iter().map(|s| s.rewrite_count).collect();
    assert_eq!(counts, vec![1, 1, 2, 3, 3]);

    // The fourth's lower bound is exactly the first's t_end: inclusive.
    assert_eq!(fourth - window, first);
    // The fifth's lower bound is one microsecond after the first: excluded.
    assert_eq!(fifth - window, first + 1);

    // rewrite_count >= 3 is high friction; 2 is not (default 3).
    assert!(!snapshots[2].high_friction);
    assert!(snapshots[3].high_friction);
    assert!(snapshots[4].high_friction);
}

#[test]
fn undo_redo_oscillations_count_direction_changes_and_repeats_do_not() {
    let thresholds = BurstThresholds::default();

    let events = [
        undo(0),
        redo(100),
        undo(200),
        redo(300),
        redo(310),
        undo(320),
    ];
    let snapshots = analyze(&events, &thresholds, 320);
    assert_eq!(snapshots.len(), 3);

    assert_eq!((snapshots[0].undo_count, snapshots[0].redo_count), (1, 0));
    assert_eq!(snapshots[0].undo_redo_oscillations, 0);

    assert_eq!((snapshots[1].undo_count, snapshots[1].redo_count), (1, 1));
    assert_eq!(
        snapshots[1].undo_redo_oscillations, 2,
        "undo -> redo -> undo"
    );
    assert!(snapshots[1].high_friction);

    // History is U,R,U,R,R,U: the repeated redo adds no direction change.
    assert_eq!((snapshots[2].undo_count, snapshots[2].redo_count), (1, 2));
    assert_eq!(snapshots[2].undo_redo_oscillations, 4);
    assert!(snapshots[2].high_friction);

    // A different node has its own undo/redo history.
    let other = [undo(0), on(redo(100), "n_other"), on(undo(110), "n_other")];
    let other_snapshots = analyze(&other, &thresholds, 110);
    assert_eq!(other_snapshots.len(), 2);
    assert_eq!(other_snapshots[1].undo_redo_oscillations, 1);
    assert!(!other_snapshots[1].high_friction);
}

#[test]
fn undo_redo_window_is_inclusive_on_its_lower_edge() {
    let base_thresholds = BurstThresholds::default();
    let events = [undo(0), redo(1_000), undo(1_010)];

    let narrow = BurstThresholds {
        rewrite_window_us: 1_000,
        ..base_thresholds
    };
    let snapshots = analyze(&events, &narrow, 1_010);
    assert_eq!(snapshots.len(), 2);
    assert_eq!(
        snapshots[1].undo_redo_oscillations, 1,
        "undo at 0 is out of the window"
    );
    assert!(!snapshots[1].high_friction);

    let wide = BurstThresholds {
        rewrite_window_us: 1_010,
        ..base_thresholds
    };
    let snapshots = analyze(&events, &wide, 1_010);
    assert_eq!(
        snapshots[1].undo_redo_oscillations, 2,
        "undo at 0 is exactly on the edge"
    );
    assert!(snapshots[1].high_friction);
}

#[test]
fn dwell_flight_and_rollover_ignore_repeats_and_non_typing_keys() {
    let thresholds = BurstThresholds::default();
    let events = vec![
        down(0, "KeyA"),
        repeat_down(20, "KeyA"),
        up(50, "KeyA"),
        down(80, "KeyB"),
        non_typing_down(90, "ShiftLeft"),
        up(100, "KeyB"),
        down(120, "KeyC"),
        down(150, "KeyD"),
        up(170, "KeyC"),
        up(200, "KeyD"),
        undo(300),
    ];

    let snapshots = analyze(&events, &thresholds, 300);
    assert_eq!(snapshots.len(), 1);
    let snapshot = &snapshots[0];

    assert_eq!(snapshot.dwell.n, 4);
    assert_eq!(snapshot.dwell.min_us, Some(20));
    assert_eq!(snapshot.dwell.p50_us, Some(50));
    assert_eq!(snapshot.dwell.p95_us, Some(50));
    assert_eq!(snapshot.dwell.max_us, Some(50));

    assert_eq!(snapshot.flight.n, 3);
    assert_eq!(snapshot.flight.min_us, Some(-20));
    assert_eq!(snapshot.flight.p50_us, Some(20));
    assert_eq!(snapshot.flight.p95_us, Some(30));
    assert_eq!(snapshot.flight.max_us, Some(30));

    assert_eq!(snapshot.rollover_count, 1);
    assert_eq!(snapshot.rollover_rate, Some(1.0 / 3.0));
    assert_eq!(snapshot.rhythm_breaks, 0);
    assert_eq!(snapshot.max_gap_us, 100);
}

#[test]
fn cross_burst_keydown_keyup_and_flight_pairs_are_excluded() {
    let thresholds = BurstThresholds::default();
    let events = vec![
        down(0, "KeyA"),
        up(50, "KeyA"),
        down(60, "KeyC"),
        undo(100),
        up(200, "KeyC"),
        down(300, "KeyB"),
        up(350, "KeyB"),
        undo(400),
    ];

    let snapshots = analyze(&events, &thresholds, 400);
    assert_eq!(snapshots.len(), 2);

    let first = &snapshots[0];
    assert_eq!(
        first.dwell.n, 1,
        "only the KeyA pair is complete in this burst"
    );
    assert_eq!(first.dwell.min_us, Some(50));
    assert_eq!(first.flight.n, 1);
    assert_eq!(
        first.flight.min_us,
        Some(10),
        "KeyA keyup 50 -> KeyC keydown 60"
    );
    assert_eq!(first.rollover_count, 0);

    let second = &snapshots[1];
    assert_eq!(
        second.dwell.n, 1,
        "KeyC's keydown was in the previous burst"
    );
    assert_eq!(second.dwell.min_us, Some(50), "only KeyB's 350 - 300");
    assert_eq!(
        second.flight.n, 0,
        "no adjacent typing keydown pair in this burst"
    );
    assert_eq!(second.rollover_count, 0);
    assert_eq!(second.rollover_rate, None);
}

#[test]
fn nearest_rank_percentiles_use_the_documented_formula() {
    let thresholds = BurstThresholds::default();
    let dwells: Vec<i64> = (1..=10).map(|i| i * 10).collect();
    let flights: Vec<i64> = (1..=9).map(|i| i * 10).collect();
    let mut events = typing_run(&dwells, &flights);
    let last = events.last().unwrap().hw_ts_us;
    events.push(undo(last + 10));

    let snapshots = analyze(&events, &thresholds, last + 10);
    assert_eq!(snapshots.len(), 1);
    let snapshot = &snapshots[0];

    assert_eq!(snapshot.dwell.n, 10);
    assert_eq!(snapshot.dwell.min_us, Some(10));
    assert_eq!(snapshot.dwell.p50_us, Some(50));
    assert_eq!(snapshot.dwell.p95_us, Some(100));
    assert_eq!(snapshot.dwell.max_us, Some(100));

    assert_eq!(snapshot.flight.n, 9);
    assert_eq!(snapshot.flight.min_us, Some(10));
    assert_eq!(snapshot.flight.p50_us, Some(50));
    assert_eq!(snapshot.flight.p95_us, Some(90));
    assert_eq!(snapshot.flight.max_us, Some(90));
    assert_eq!(snapshot.rollover_count, 0);
    assert_eq!(snapshot.rollover_rate, Some(0.0));

    // The helper itself is likewise nearest-rank (not an average of the middle pair).
    let summary = Summary::from_samples(vec![50, 10, 40, 20, 30]);
    assert_eq!(summary.n, 5);
    assert_eq!(summary.min_us, Some(10));
    assert_eq!(summary.p50_us, Some(30));
    assert_eq!(summary.p95_us, Some(50));
    assert_eq!(summary.max_us, Some(50));
}

#[test]
fn zero_input_burst_has_nulls_and_zero_gaps() {
    let thresholds = BurstThresholds::default();
    let events = [pulse_kind(100, L0Kind::SelectionChange)];
    let now = 100 + thresholds.pause_us + 1;
    let snapshots = analyze(&events, &thresholds, now);
    assert_eq!(snapshots.len(), 1);
    let snapshot = &snapshots[0];

    assert_eq!(snapshot.chars_inserted, 0);
    assert_eq!(snapshot.chars_deleted, 0);
    assert_eq!(snapshot.del_ins_ratio, None);
    assert_eq!(snapshot.rewrite_count, 0);
    assert_eq!(snapshot.undo_count, 0);
    assert_eq!(snapshot.redo_count, 0);
    assert_eq!(snapshot.undo_redo_oscillations, 0);
    assert_eq!(snapshot.dwell.n, 0);
    assert_eq!(snapshot.dwell.min_us, None);
    assert_eq!(snapshot.dwell.p50_us, None);
    assert_eq!(snapshot.dwell.p95_us, None);
    assert_eq!(snapshot.dwell.max_us, None);
    assert_eq!(snapshot.flight.n, 0);
    assert_eq!(snapshot.flight.min_us, None);
    assert_eq!(snapshot.flight.p50_us, None);
    assert_eq!(snapshot.flight.p95_us, None);
    assert_eq!(snapshot.flight.max_us, None);
    assert_eq!(snapshot.rollover_count, 0);
    assert_eq!(snapshot.rollover_rate, None);
    assert_eq!(snapshot.rhythm_breaks, 0);
    assert_eq!(snapshot.stall_gaps, 0);
    assert_eq!(snapshot.max_gap_us, 0, "fewer than two L0 events");
    assert!(!snapshot.high_friction);
    assert_eq!(snapshot.close_reason, CloseReason::Pause);
    assert_eq!(snapshot.t_start_hw_us, 100);
    assert_eq!(snapshot.t_end_hw_us, 100);

    assert_eq!(
        serde_json::to_value(snapshot.dwell).unwrap(),
        serde_json::json!({
            "n": 0, "min_us": null, "p50_us": null, "p95_us": null, "max_us": null
        })
    );
    assert!(analyze(&[], &thresholds, now).is_empty());
}

#[test]
fn rhythm_breaks_use_floor_and_median_positive_flight_with_strict_greater() {
    let thresholds = BurstThresholds::default();

    // Median positive flight = 200_000; factor*median = 400_000 < floor 500_000.
    // 500_000 exactly is not a break; 500_001 and 900_000 are.
    let flights_a = [100_000i64, 100_000, 200_000, 500_000, 500_001, 900_000];
    let mut events = typing_run(&[1_000i64; 7], &flights_a);
    let last = events.last().unwrap().hw_ts_us;
    events.push(undo(last + 1_000));
    let snapshots = analyze(&events, &thresholds, last + 1_000);
    assert_eq!(snapshots[0].rhythm_breaks, 2);
    assert!(!snapshots[0].high_friction);

    // The stored floor is used: raising it to 500_001 leaves only 900_000.
    let raised_floor = BurstThresholds {
        rhythm_break_floor_us: 500_001,
        ..thresholds
    };
    assert_eq!(
        analyze(&events, &raised_floor, last + 1_000)[0].rhythm_breaks,
        1
    );

    // Median = 400_000 so factor*median = 800_000 > floor; 800_000 exactly is
    // not a break, 900_000 is.
    let flights_b = [400_000i64, 400_000, 400_000, 400_000, 800_000, 900_000];
    let mut events = typing_run(&[1_000i64; 7], &flights_b);
    let last = events.last().unwrap().hw_ts_us;
    events.push(undo(last + 1_000));
    let snapshots = analyze(&events, &thresholds, last + 1_000);
    assert_eq!(snapshots[0].rhythm_breaks, 1);
    assert!(!snapshots[0].high_friction);
}

#[test]
fn rhythm_break_count_reaching_the_threshold_is_high_friction() {
    let thresholds = BurstThresholds::default();
    // Eight small flights keep the median positive flight at 100_000, so the
    // threshold is the 500_000 floor and all three 600_000 flights break it.
    let mut flights = vec![100_000i64; 8];
    flights.extend([600_000i64; 3]);
    let mut events = typing_run(&[1_000i64; 12], &flights);
    let last = events.last().unwrap().hw_ts_us;
    events.push(undo(last + 1_000));

    let snapshots = analyze(&events, &thresholds, last + 1_000);
    assert_eq!(snapshots[0].rhythm_breaks, 3);
    assert!(snapshots[0].high_friction);
    assert_eq!(snapshots[0].stall_gaps, 0);

    let raised = BurstThresholds {
        high_friction_rhythm_breaks: 4,
        ..thresholds
    };
    let snapshots = analyze(&events, &raised, last + 1_000);
    assert_eq!(snapshots[0].rhythm_breaks, 3);
    assert!(!snapshots[0].high_friction);
}

#[test]
fn stall_gaps_use_adjacent_l0_events_only_and_closing_pause_is_not_internal() {
    let thresholds = BurstThresholds::default();
    let events = vec![
        pulse_kind(0, L0Kind::SelectionChange),
        pulse_kind(1_000_000, L0Kind::SelectionChange),
        pulse_kind(2_500_000, L0Kind::SelectionChange),
        edit(3_000_000, "a", ""),
        pulse_kind(4_499_000, L0Kind::SelectionChange),
        undo(4_500_000),
    ];
    let snapshots = analyze(&events, &thresholds, 4_500_000);
    assert_eq!(snapshots.len(), 1);
    let snapshot = &snapshots[0];

    // 1_000_000 -> 2_500_000 is exactly the stall threshold and counts; the
    // intervening L1 edit is not an L0 event and does not split the next gap.
    assert_eq!(snapshot.stall_gaps, 2);
    assert_eq!(snapshot.max_gap_us, 1_999_000);
    assert_eq!(snapshot.t_end_hw_us, 4_500_000);
    assert_eq!(snapshot.close_reason, CloseReason::Undo);
    assert!(
        snapshot.high_friction,
        "two stall gaps meets the default threshold"
    );

    // An observer-clock pause closes the tail without becoming an internal gap
    // and without changing t_end to the observer time.
    let without_undo = &events[..5];
    let now = 4_499_000 + thresholds.pause_us + 1;
    let paused = analyze(without_undo, &thresholds, now);
    assert_eq!(paused.len(), 1);
    assert_eq!(paused[0].close_reason, CloseReason::Pause);
    assert_eq!(paused[0].t_end_hw_us, 4_499_000);
    assert_eq!(paused[0].stall_gaps, 2);
    assert_eq!(paused[0].max_gap_us, 1_999_000);
    assert!(paused[0].high_friction);

    let raised = BurstThresholds {
        high_friction_stall_gaps: 3,
        ..thresholds
    };
    assert!(!analyze(without_undo, &raised, now)[0].high_friction);
}

#[test]
fn high_friction_ratio_rule_uses_stored_thresholds_at_strict_boundaries() {
    let thresholds = BurstThresholds::default();
    let closing = with_signals(edit(100, "", ""), |signals| signals.enter = true);

    let true_case = analyze(
        &[edit(0, &"a".repeat(40), &"b".repeat(20)), closing.clone()],
        &thresholds,
        100,
    );
    assert_eq!(true_case[0].del_ins_ratio, Some(0.5));
    assert!(
        true_case[0].high_friction,
        "inserted 40 and ratio 0.5 meets both >= rules"
    );

    let short_case = analyze(
        &[edit(0, &"a".repeat(39), &"b".repeat(19)), closing.clone()],
        &thresholds,
        100,
    );
    assert!(short_case[0].del_ins_ratio.unwrap() < 0.5);
    assert!(!short_case[0].high_friction);

    let no_delete_case = analyze(
        &[edit(0, &"a".repeat(40), ""), closing.clone()],
        &thresholds,
        100,
    );
    assert!(
        !no_delete_case[0].high_friction,
        "ratio 0 with a deletion rule"
    );

    // Stored thresholds, not the defaults, decide the rule.
    let raised = BurstThresholds {
        high_friction_min_chars_inserted: 41,
        ..thresholds
    };
    let raised_case = analyze(
        &[edit(0, &"a".repeat(40), &"b".repeat(20)), closing],
        &raised,
        100,
    );
    assert_eq!(raised_case[0].chars_inserted, 40);
    assert!(!raised_case[0].high_friction);
}

#[test]
fn draft_snapshot_serialization_matches_the_committed_shape() {
    let thresholds = BurstThresholds::default();
    let events = [
        tx(edit(1_000_000, "ab", ""), 11),
        tx(edit(2_000_000, "c", "d"), 12),
        undo(3_000_000),
    ];
    let snapshots = analyze(&events, &thresholds, 3_000_000);
    assert_eq!(snapshots.len(), 1);
    let draft = snapshots[0].clone();
    assert_eq!(draft.schema, "stet.burst.v1");
    assert_eq!(
        draft.burst_id, None,
        "the store assigns burst_id after the pure result"
    );

    let committed = draft.clone().with_burst_id(17);
    let expected = serde_json::json!({
        "schema": "stet.burst.v1",
        "burst_id": 17,
        "post_id": "p_test",
        "node_id": "n_test",
        "tx_first": 11,
        "tx_last": 12,
        "t_start_hw_us": 1_000_000,
        "t_end_hw_us": 3_000_000,
        "close_reason": "undo",
        "chars_inserted": 3,
        "chars_deleted": 1,
        "del_ins_ratio": 1.0_f64 / 3.0,
        "rewrite_count": 1,
        "undo_count": 1,
        "redo_count": 0,
        "undo_redo_oscillations": 0,
        "dwell": { "n": 0, "min_us": null, "p50_us": null, "p95_us": null, "max_us": null },
        "flight": { "n": 0, "min_us": null, "p50_us": null, "p95_us": null, "max_us": null },
        "rollover_count": 0,
        "rollover_rate": null,
        "rhythm_breaks": 0,
        "stall_gaps": 0,
        "max_gap_us": 0,
        "high_friction": false,
        "thresholds": serde_json::to_value(thresholds).unwrap()
    });

    assert_eq!(expected.as_object().unwrap().len(), 25);
    assert_eq!(serde_json::to_value(&committed).unwrap(), expected);

    let mut draft_expected = expected.clone();
    draft_expected.as_object_mut().unwrap().remove("burst_id");
    let draft_json = serde_json::to_value(&draft).unwrap();
    assert_eq!(draft_json, draft_expected);
    assert!(draft_json.get("burst_id").is_none());

    let round_trip: DiffSnapshot = serde_json::from_value(expected).unwrap();
    assert_eq!(round_trip, committed);
}

#[test]
fn unanchored_and_txless_input_still_produces_an_honest_draft() {
    let thresholds = BurstThresholds::default();
    let mut event = edit(1_000, "x", "");
    event.node_id = None;
    event.tx_id = None;
    let snapshots = analyze(&[event], &thresholds, 1_000 + thresholds.pause_us + 1);
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].node_id, None);
    assert_eq!(snapshots[0].tx_first, None);
    assert_eq!(snapshots[0].tx_last, None);
    assert_eq!(snapshots[0].burst_id, None);
}

#[test]
#[allow(clippy::vec_init_then_push)]
fn incremental_chunking_equals_a_full_rebuild_byte_for_byte() {
    let thresholds = BurstThresholds::default();

    let mut events = Vec::new();
    // Burst 1 on n_test: a revision closed by undo.
    events.push(tx(edit(1_000, "aé😀", "xy"), 11));
    events.push(tx(edit(2_000, "z", "q"), 12));
    events.push(tx(undo(3_000), 13));
    // Burst 2 on n_test: redo, rollover typing, a repeated redo and undo.
    events.push(redo(4_000));
    events.push(down(4_100, "KeyA"));
    events.push(down(4_150, "KeyB"));
    events.push(up(4_180, "KeyA"));
    events.push(up(4_200, "KeyB"));
    events.push(redo(4_400));
    events.push(undo(4_500));
    // Burst 3 on n_other, closed by undo.
    events.push(on(tx(edit(4_600, "m", "n"), 14), "n_other"));
    events.push(on(undo(5_000), "n_other"));
    // Burst 4 on n_test, closed by a block paste.
    events.push(on(tx(edit(10_000_000, "p", "r"), 15), "n_test"));
    events.push(on(
        pulse_with_line_count(10_000_100, L0Kind::Paste, 3),
        "n_test",
    ));
    // Burst 5: one-event big delete.
    events.push(on(tx(edit(10_000_200, "", &"e".repeat(21)), 16), "n_test"));
    // Burst 6: single-line paste stays, then undo closes.
    events.push(on(
        pulse_with_line_count(10_000_300, L0Kind::Paste, 1),
        "n_test",
    ));
    events.push(on(undo(10_000_400), "n_test"));
    // Burst 7: two internal stall gaps and an idle tail closed by flush.
    events.push(on(
        pulse_kind(10_000_500, L0Kind::SelectionChange),
        "n_test",
    ));
    events.push(on(
        pulse_kind(11_600_500, L0Kind::SelectionChange),
        "n_test",
    ));
    events.push(on(
        pulse_kind(13_200_000, L0Kind::SelectionChange),
        "n_test",
    ));

    let last = events.last().unwrap().hw_ts_us;
    let now = last + thresholds.pause_us + 1;

    let rebuilt = analyze(&events, &thresholds, now);
    assert!(rebuilt.len() >= 7);
    assert!(rebuilt.iter().any(|s| s.rollover_count > 0));
    assert!(rebuilt.iter().any(|s| s.rewrite_count >= 2));
    assert!(rebuilt.iter().any(|s| s.stall_gaps == 2));

    let mut analyzer = BurstAnalyzer::new(thresholds);
    let mut incremental = Vec::new();
    for event in &events {
        incremental.extend(analyzer.push(event));
    }
    if let Some(snapshot) = analyzer.flush(now) {
        incremental.push(snapshot);
    }
    assert_eq!(rebuilt, incremental);
    assert_eq!(
        serde_json::to_string(&rebuilt).unwrap(),
        serde_json::to_string(&incremental).unwrap()
    );

    // Batching makes no difference, and a second full pass is identical.
    let mut analyzer = BurstAnalyzer::new(thresholds);
    let mut chunked = Vec::new();
    for chunk in events.chunks(3) {
        chunked.extend(analyzer.push_all(chunk));
    }
    if let Some(snapshot) = analyzer.flush(now) {
        chunked.push(snapshot);
    }
    assert_eq!(rebuilt, chunked);
    let second_rebuild = analyze(&events, &thresholds, now);
    assert_eq!(rebuilt, second_rebuild);
    assert_eq!(
        serde_json::to_string(&rebuilt).unwrap(),
        serde_json::to_string(&second_rebuild).unwrap()
    );
}

#[test]
fn incrementally_flushing_at_each_events_clock_matches_the_rebuild() {
    let thresholds = BurstThresholds::default();
    let events = vec![
        down(0, "KeyA"),
        up(50, "KeyA"),
        down(80, "KeyB"),
        up(100, "KeyB"),
        edit(120, "x", ""),
        edit(4_000_200, "y", ""),
        undo(4_000_300),
        redo(4_000_400),
        on(undo(4_000_500), "n_other"),
    ];
    let now = events.last().unwrap().hw_ts_us + thresholds.pause_us + 1;

    let mut analyzer = BurstAnalyzer::new(thresholds);
    let mut incremental = Vec::new();
    for event in &events {
        incremental.extend(analyzer.push(event));
        if let Some(snapshot) = analyzer.flush(event.hw_ts_us) {
            incremental.push(snapshot);
        }
    }
    if let Some(snapshot) = analyzer.flush(now) {
        incremental.push(snapshot);
    }
    assert_eq!(incremental, analyze(&events, &thresholds, now));
}

#[test]
fn the_burst_path_has_no_model_network_clock_or_random_references() {
    let sources = [
        ("mod.rs", include_str!("../src/burst/mod.rs")),
        ("types.rs", include_str!("../src/burst/types.rs")),
        ("analyzer.rs", include_str!("../src/burst/analyzer.rs")),
    ];
    let forbidden = [
        "std::net",
        "tokio::net",
        "TcpStream",
        "UdpSocket",
        "reqwest",
        "ureq",
        "hyper::",
        "rand::",
        "thread_rng",
        "SystemTime",
        "Instant::",
        "std::time",
        "chrono",
        "http://",
        "https://",
        "ollama",
        "openai",
        "anthropic",
        "llm",
        "LLM",
    ];
    for (name, source) in sources {
        for token in forbidden {
            assert!(
                !source.contains(token),
                "{name} contains forbidden token {token:?}"
            );
        }
    }
}
