// Included into `core::burst` via `include!` so tests are addressable as `core::burst::<name>`.

use std::path::Path;

fn ev(
    tx_id: i64,
    t_ms: i64,
    node_id: &str,
    op_type: OpType,
    chars_ins: i64,
    chars_del: i64,
    inserted: &str,
) -> L1Event {
    L1Event {
        tx_id,
        kind: EventKind::Change,
        t_ms,
        node_id: node_id.to_string(),
        op_type,
        chars_ins,
        chars_del,
        inserted: inserted.to_string(),
    }
}

#[test]
fn trigger_pause_and_near_miss() {
    let cfg = BurstConfig::default(); // pause_ms = 4000
    assert!(cfg.pause_ms_in_spec_range());

    // Near-miss between events: 3999 ms and 4000 ms gaps stay open; 4001 ms closes with `pause`.
    let near_miss_3999 = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 3, 0, "abc"),
        ev(2, 4_999, "n_aaaaaaaaaaaa", OpType::Insert, 3, 0, "def"),
    ];
    assert!(chunk(&near_miss_3999, &cfg, 5_500).is_empty(), "3999 ms gap must stay open");

    let near_miss_4000 = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 3, 0, "abc"),
        ev(2, 5_000, "n_aaaaaaaaaaaa", OpType::Insert, 3, 0, "def"),
    ];
    assert!(chunk(&near_miss_4000, &cfg, 5_500).is_empty(), "exact 4000 ms gap must stay open (strict >)");

    // Tail near-miss vs close on `now_ms`.
    let single = vec![ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 5, 0, "hello")];
    assert!(chunk(&single, &cfg, 4_999).is_empty(), "tail 3999 ms gap must stay open");
    assert!(chunk(&single, &cfg, 5_000).is_empty(), "tail 4000 ms gap must stay open");

    let closed_tail = chunk(&single, &cfg, 5_001);
    assert_eq!(closed_tail.len(), 1);
    assert_eq!(closed_tail[0].close_reason, CloseReason::Pause);
    assert_eq!(closed_tail[0].tx_first, 1);
    assert_eq!(closed_tail[0].tx_last, 1);
    assert_eq!(closed_tail[0].t_end_ms, 1_000, "t_end_ms must be last event's t_ms, never now_ms");

    // Between-event close at 4001 ms leaves the second event open in the tail.
    let closes_at_4001 = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 3, 0, "abc"),
        ev(2, 5_001, "n_aaaaaaaaaaaa", OpType::Insert, 4, 0, "defg"),
    ];
    let bursts = chunk(&closes_at_4001, &cfg, 6_000);
    assert_eq!(bursts.len(), 1);
    assert_eq!(bursts[0].close_reason, CloseReason::Pause);
    assert_eq!(bursts[0].tx_first, 1);
    assert_eq!(bursts[0].tx_last, 1);

    // Configurable pause_ms (3000..=5000): at 3000 ms, 3000 stays open and 3001 closes.
    let cfg_3s = BurstConfig { pause_ms: 3_000, ..BurstConfig::default() };
    assert!(cfg_3s.pause_ms_in_spec_range());
    assert!(chunk(&single, &cfg_3s, 4_000).is_empty());
    assert_eq!(chunk(&single, &cfg_3s, 4_001)[0].close_reason, CloseReason::Pause);
}

#[test]
fn trigger_node_jump_and_near_miss() {
    let cfg = BurstConfig::default();

    // Near-miss: next event on the SAME node_id within pause_ms stays open.
    let same_node = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 4, 0, "word"),
        ev(2, 1_500, "n_aaaaaaaaaaaa", OpType::Insert, 5, 0, " next"),
    ];
    assert!(chunk(&same_node, &cfg, 2_000).is_empty(), "same node_id must stay open");

    // Different node_id within pause_ms closes the first burst as `node_jump` and keeps the new node open.
    let jumped = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 4, 0, "word"),
        ev(2, 1_300, "n_aaaaaaaaaaaa", OpType::Insert, 1, 0, "."),
        ev(3, 1_800, "n_bbbbbbbbbbbb", OpType::Insert, 6, 0, "second"),
    ];
    let bursts = chunk(&jumped, &cfg, 2_000);
    assert_eq!(bursts.len(), 1);
    assert_eq!(bursts[0].close_reason, CloseReason::NodeJump);
    assert_eq!(bursts[0].node_id, "n_aaaaaaaaaaaa");
    assert_eq!(bursts[0].tx_first, 1);
    assert_eq!(bursts[0].tx_last, 2);

    // Pause precedes node_jump when BOTH hold, matching live worker behavior during the pause.
    let pause_then_jump = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 4, 0, "word"),
        ev(2, 6_000, "n_bbbbbbbbbbbb", OpType::Insert, 6, 0, "second"),
    ];
    let bursts_pause = chunk(&pause_then_jump, &cfg, 7_000);
    assert_eq!(bursts_pause.len(), 1);
    assert_eq!(bursts_pause[0].close_reason, CloseReason::Pause);
}

#[test]
fn trigger_enter_and_near_miss() {
    let cfg = BurstConfig::default();

    // Near-miss: soft newline ("\n" from Shift-Enter) is NOT a paragraph split/break and stays open.
    let soft_break = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 5, 0, "line1"),
        ev(2, 1_200, "n_aaaaaaaaaaaa", OpType::Insert, 1, 0, "\n"),
    ];
    assert!(chunk(&soft_break, &cfg, 1_500).is_empty(), "soft break '\\n' must not close as enter");

    // Mid-paragraph split (`op_type = split`) closes immediately with `enter`.
    let mid_split = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 10, 0, "alpha beta"),
        ev(2, 1_200, "n_aaaaaaaaaaaa", OpType::Split, 2, 0, "\n\n"),
    ];
    let b1 = chunk(&mid_split, &cfg, 1_200);
    assert_eq!(b1.len(), 1);
    assert_eq!(b1[0].close_reason, CloseReason::Enter);
    assert_eq!((b1[0].tx_first, b1[0].tx_last), (1, 2));

    // End-of-paragraph Enter (`paragraphEnter` inserts "\n\n" with `op_type = insert`) also closes with `enter`.
    let end_break = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 5, 0, "alpha"),
        ev(2, 1_250, "n_aaaaaaaaaaaa", OpType::Insert, 2, 0, "\n\n"),
    ];
    let b2 = chunk(&end_break, &cfg, 1_250);
    assert_eq!(b2.len(), 1);
    assert_eq!(b2[0].close_reason, CloseReason::Enter);
}

#[test]
fn trigger_paste_and_near_miss() {
    let cfg = BurstConfig::default();

    // Near-miss: typing/inserting the same text (`op_type = insert`) does NOT close.
    let typed = vec![ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 30, 0, "A sentence typed normally here")];
    assert!(chunk(&typed, &cfg, 1_500).is_empty(), "ordinary insert must not close as paste");

    // Pasting (`op_type = paste`) closes immediately as `paste`.
    let pasted = vec![ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Paste, 30, 0, "\n\nA pasted block paragraph.")];
    let bursts = chunk(&pasted, &cfg, 1_000);
    assert_eq!(bursts.len(), 1);
    assert_eq!(bursts[0].close_reason, CloseReason::Paste);
    assert_eq!((bursts[0].tx_first, bursts[0].tx_last), (1, 1));
}

#[test]
fn trigger_big_delete_and_near_miss() {
    let cfg = BurstConfig::default(); // big_delete_chars = 20

    // Near-miss: deleting 20 chars (`== big_delete_chars`) does NOT close.
    let del_20 = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 30, 0, "012345678901234567890123456789"),
        ev(2, 1_400, "n_aaaaaaaaaaaa", OpType::Delete, 0, 20, ""),
    ];
    assert!(chunk(&del_20, &cfg, 1_500).is_empty(), "20-char delete must stay open (strict >)");

    // Deleting 21 chars (`> big_delete_chars`) closes immediately as `big_delete`.
    let del_21 = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 30, 0, "012345678901234567890123456789"),
        ev(2, 1_400, "n_aaaaaaaaaaaa", OpType::Delete, 0, 21, ""),
    ];
    let bursts = chunk(&del_21, &cfg, 1_400);
    assert_eq!(bursts.len(), 1);
    assert_eq!(bursts[0].close_reason, CloseReason::BigDelete);
    assert_eq!(bursts[0].chars_ins, 30);
    assert_eq!(bursts[0].chars_del, 21);
}

#[test]
fn trigger_ai_resolution_and_near_miss() {
    let cfg = BurstConfig::default();

    // Near-miss: an ordinary human `change` replacement (`<= 20` deleted chars) stays open.
    let human_replace = vec![ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Replace, 12, 10, "sharper verb")];
    assert!(chunk(&human_replace, &cfg, 1_200).is_empty());

    // `kind = proposal_resolved` closes immediately as `ai_resolution`, even when chars_del > 20 (precedence)
    // and when chars_ins == 0 (`dismiss`).
    let resolved = vec![
        L1Event {
            tx_id: 1,
            kind: EventKind::ProposalResolved,
            t_ms: 1_000,
            node_id: "n_aaaaaaaaaaaa".to_string(),
            op_type: OpType::Modify,
            chars_ins: 45,
            chars_del: 42,
            inserted: "Author-edited proposal text.".to_string(),
        },
        L1Event {
            tx_id: 2,
            kind: EventKind::ProposalResolved,
            t_ms: 1_500,
            node_id: "n_aaaaaaaaaaaa".to_string(),
            op_type: OpType::Dismiss,
            chars_ins: 0,
            chars_del: 0,
            inserted: String::new(),
        },
    ];
    let bursts = chunk(&resolved, &cfg, 1_500);
    assert_eq!(bursts.len(), 2);
    assert_eq!(bursts[0].close_reason, CloseReason::AiResolution);
    assert_eq!(bursts[1].close_reason, CloseReason::AiResolution);
    assert_eq!(bursts[1].del_ins_ratio, None);
}

#[test]
fn friction_math_null_ratio_rewrite_window_edges_stall_and_high_friction() {
    let cfg = BurstConfig::default();

    // 1. chars_ins == 0 => del_ins_ratio is None (SQL NULL) and does not falsely trigger ratio high_friction.
    let pure_big_del = vec![ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Delete, 0, 50, "")];
    let b_del = &chunk(&pure_big_del, &cfg, 1_000)[0];
    assert_eq!(b_del.chars_ins, 0);
    assert_eq!(b_del.chars_del, 50);
    assert_eq!(b_del.del_ins_ratio, None);
    assert!(!b_del.high_friction);

    // 2. High-friction clause 1 (`chars_ins >= 40 && del_ins_ratio >= 0.5`) and near-misses.
    let ratio_near_chars = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 39, 0, &"a".repeat(39)),
        ev(2, 1_100, "n_aaaaaaaaaaaa", OpType::Delete, 0, 25, ""),
    ];
    assert!(!chunk(&ratio_near_chars, &cfg, 1_100)[0].high_friction, "chars_ins=39 < 40 must not be high_friction");

    let ratio_near_frac = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 50, 0, &"a".repeat(50)),
        ev(2, 1_100, "n_aaaaaaaaaaaa", OpType::Delete, 0, 24, ""),
    ];
    let b_frac = &chunk(&ratio_near_frac, &cfg, 1_100)[0];
    assert_eq!(b_frac.del_ins_ratio, Some(24.0 / 50.0));
    assert!(!b_frac.high_friction, "24/50 = 0.48 < 0.5 must not be high_friction");

    let ratio_hit = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 40, 0, &"a".repeat(40)),
        ev(2, 1_100, "n_aaaaaaaaaaaa", OpType::Replace, 0, 20, ""),
    ];
    let b_hit = &chunk(&ratio_hit, &cfg, 6_000)[0];
    assert_eq!(b_hit.del_ins_ratio, Some(0.5));
    assert!(b_hit.high_friction, "chars_ins=40 and ratio=0.5 must be high_friction");

    // 3. `rewrite_count` window edges (600_000 ms inclusive, 600_001 ms outside; other nodes ignored).
    let window_events = vec![
        // Burst 0 on node A: ends at t = 1_000 -> rewrite_count = 0
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Paste, 5, 0, "p0"),
        // Noise burst on node B: must NOT count toward node A
        ev(2, 2_000, "n_bbbbbbbbbbbb", OpType::Paste, 5, 0, "other"),
        // Burst 2 on node A at t = 100_000 -> rewrite_count = 1
        ev(3, 100_000, "n_aaaaaaaaaaaa", OpType::Paste, 5, 0, "p1"),
        // Burst 3 on node A at t = 200_000 -> rewrite_count = 2 (near-miss for high_friction >= 3)
        ev(4, 200_000, "n_aaaaaaaaaaaa", OpType::Paste, 5, 0, "p2"),
        // Burst 4 on node A at t = 601_000 -> 601_000 - 1_000 == 600_000 (EXACT inclusive edge!) -> rewrite_count = 3 -> high_friction!
        ev(5, 601_000, "n_aaaaaaaaaaaa", OpType::Paste, 5, 0, "p3"),
        // Burst 5 on node A at t = 700_001 -> burst at 1_000 (diff 699_001) and 100_000 (diff 600_001 > 600_000) drop out;
        // bursts at 200_000 (diff 500_001) and 601_000 (diff 99_001) remain -> rewrite_count = 2!
        ev(6, 700_001, "n_aaaaaaaaaaaa", OpType::Paste, 5, 0, "p4"),
    ];
    let wb = chunk(&window_events, &cfg, 700_001);
    assert_eq!(wb.len(), 6);
    assert_eq!(wb[0].rewrite_count, 0);
    assert_eq!(wb[2].rewrite_count, 1);
    assert_eq!(wb[3].rewrite_count, 2);
    assert!(!wb[3].high_friction);
    assert_eq!(wb[4].rewrite_count, 3, "exact 600_000 ms boundary is inside trailing window");
    assert!(wb[4].high_friction);
    assert_eq!(wb[5].rewrite_count, 2, "600_001 ms falls outside trailing window");
    assert!(!wb[5].high_friction);

    // 4. `stall_ms` max intra-burst gap and `high_friction_stall_ms` threshold (19_999 near-miss vs 20_000 hit).
    let long_pause_cfg = BurstConfig { pause_ms: 25_000, ..BurstConfig::default() };
    let stall_near = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 2, 0, "ab"),
        ev(2, 4_500, "n_aaaaaaaaaaaa", OpType::Insert, 2, 0, "cd"),   // gap 3_500
        ev(3, 24_499, "n_aaaaaaaaaaaa", OpType::Split, 2, 0, "\n\n"), // gap 19_999
    ];
    let b_stall_near = &chunk(&stall_near, &long_pause_cfg, 24_499)[0];
    assert_eq!(b_stall_near.stall_ms, 19_999);
    assert!(!b_stall_near.high_friction);

    let stall_hit = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 2, 0, "ab"),
        ev(2, 2_200, "n_aaaaaaaaaaaa", OpType::Insert, 2, 0, "cd"),   // gap 1_200
        ev(3, 22_200, "n_aaaaaaaaaaaa", OpType::Split, 2, 0, "\n\n"), // gap 20_000
    ];
    let b_stall_hit = &chunk(&stall_hit, &long_pause_cfg, 22_200)[0];
    assert_eq!(b_stall_hit.stall_ms, 20_000);
    assert!(b_stall_hit.high_friction);
    let parsed_cfg: BurstConfig = serde_json::from_str(&b_stall_hit.config_json).unwrap();
    assert_eq!(parsed_cfg, long_pause_cfg);
}

#[test]
fn determinism_and_open_tail_isolation() {
    let cfg = BurstConfig::default();
    let events = vec![
        ev(1, 1_000, "n_aaaaaaaaaaaa", OpType::Insert, 5, 0, "hello"),
        ev(2, 1_400, "n_aaaaaaaaaaaa", OpType::Split, 2, 0, "\n\n"),
        ev(3, 2_000, "n_bbbbbbbbbbbb", OpType::Insert, 6, 0, "world!"),
        ev(4, 7_000, "n_bbbbbbbbbbbb", OpType::Insert, 4, 0, "tail"),
    ];

    // Identical inputs => identical vectors.
    let r1 = chunk(&events, &cfg, 8_000);
    let r2 = chunk(&events, &cfg, 8_000);
    assert_eq!(r1, r2);
    assert_eq!(r1.len(), 2, "bursts [1..=2] (enter) and [3..=3] (pause) closed; [4] stays open");

    // Different `now_ms` values that keep the tail open (`7000 + 4000 = 11000`) yield identical output.
    let r_early = chunk(&events, &cfg, 7_001);
    let r_edge = chunk(&events, &cfg, 11_000);
    assert_eq!(r_early, r1);
    assert_eq!(r_edge, r1);

    // Even when `now_ms` advances enough to close the open tail (`11_001`), the already-closed prefix is unchanged.
    let r_closed = chunk(&events, &cfg, 11_001);
    assert_eq!(r_closed.len(), 3);
    assert_eq!(&r_closed[..2], &r1[..]);
    assert_eq!(r_closed[2].close_reason, CloseReason::Pause);
    assert_eq!(r_closed[2].t_end_ms, 7_000);
}

#[test]
fn golden_session_fixture_matches_expected_bursts() {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct GoldenSession {
        doc_id: String,
        now_ms: i64,
        config: BurstConfig,
        events: Vec<L1Event>,
        expected_bursts: Vec<Burst>,
    }

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../contract/fixtures/l2_session.json");
    let raw = std::fs::read_to_string(&path).expect("read contract/fixtures/l2_session.json");
    let fixture: GoldenSession = serde_json::from_str(&raw).expect("deserialize golden session");
    assert_eq!(fixture.doc_id.len(), 32);

    let got = chunk(&fixture.events, &fixture.config, fixture.now_ms);
    assert_eq!(got, fixture.expected_bursts);

    // Also verify incremental `chunk_with_history` across every split point equals the full pass.
    for split_idx in 1..fixture.expected_bursts.len() {
        let prefix = &fixture.expected_bursts[..split_idx];
        let watermark = prefix.last().unwrap().tx_last;
        let prior: Vec<PriorBurst> = prefix
            .iter()
            .map(|b| PriorBurst { node_id: b.node_id.clone(), t_end_ms: b.t_end_ms })
            .collect();
        let remaining: Vec<L1Event> = fixture.events.iter().filter(|e| e.tx_id > watermark).cloned().collect();
        let tail_bursts = chunk_with_history(&prior, &remaining, &fixture.config, fixture.now_ms);
        assert_eq!(tail_bursts.as_slice(), &fixture.expected_bursts[split_idx..]);
    }
}
