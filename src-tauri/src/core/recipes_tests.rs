// Included into `core::recipes` by `include!`, so these tests are addressable as `core::recipes::<name>` and see the
// module's private items (the prompt template, the clip limits).
//
// Written from the spec, not from the code: every expectation below is a sentence of `docs/active-mode.md` (§4 the five
// recipes and their NO_OP columns, §5 the output schema and its refusals, §6 cooldowns, §7 the exit criteria).
//
// The preserved module survived that reading without a change. What did NOT survive were four of my own fixture
// assumptions — each one was corrected above, and each is worth knowing because it is the sort of thing a runner would
// otherwise get wrong: a precedence walk has to skip winners CUMULATIVELY (skipping only `cut_check` still leaves
// `undo_fork` firing); the Drafting stall case needs `high_friction = false` to be about `high_friction` at all; a muted
// trait "predicts" a drift only when the text carries 60 % of the trait's own words; and a card quiets its paragraph for
// 20 minutes from CREATION, so testing the "for the session" rule means moving both timestamps back.
//
// §7 names a `modes::` and a `whole_work::` namespace. Neither exists: the runner (`workers::agent`) and the sweep are
// not built, so the gate, the precedence and the cooldowns are exercised where they actually live — `evaluate`, the
// predicates and `hold`. The two criteria that genuinely need a runner (a 200-op script, and a sweep capped at five)
// are listed at the bottom as NOT covered rather than faked here.

use crate::core::burst::{DEFAULT_BIG_DELETE_CHARS, DEFAULT_REWRITE_WINDOW_MS};
use crate::core::taste::{EffectiveRule, EffectiveTrait, NegativeTrait};

// ---------------------------------------------------------------------------------------------------------------------
// rig: facts without an IO handle

const A: &str = "n_aaaaaaaaaaaa";
const B: &str = "n_bbbbbbbbbbbb";
const C: &str = "n_cccccccccccc";

/// The rows a predicate reads, owned here so `Facts` can borrow them for one call.
struct Rig {
    doc: Vec<Para>,
    bursts: Vec<BurstRow>,
    lineage: Vec<LineageRow>,
    nodes: Vec<NodeRow>,
    cards: Vec<CardRecord>,
    turns: Vec<TurnRecord>,
    traits: Vec<TraitRow>,
    now_ms: i64,
    session_start_ms: i64,
    profile_readable: bool,
    big_delete_chars: i64,
}

impl Rig {
    fn new() -> Self {
        Rig {
            doc: vec![para(A, "the quick brown fox"), para(B, "a second paragraph to bridge into")],
            bursts: vec![],
            lineage: vec![],
            nodes: vec![],
            cards: vec![],
            turns: vec![],
            traits: vec![],
            now_ms: 1_000_000,
            session_start_ms: 500_000,
            profile_readable: true,
            big_delete_chars: DEFAULT_BIG_DELETE_CHARS,
        }
    }

    fn facts(&self) -> Facts<'_> {
        Facts {
            now_ms: self.now_ms,
            session_start_ms: self.session_start_ms,
            doc: &self.doc,
            bursts: &self.bursts,
            lineage: &self.lineage,
            nodes: &self.nodes,
            cards: &self.cards,
            turns: &self.turns,
            traits: &self.traits,
            profile_readable: self.profile_readable,
            big_delete_chars: self.big_delete_chars,
            last_edit_ms: self.bursts.iter().map(|b| b.t_end_ms).max(),
        }
    }

    /// Every predicate armed on `A` at once: the burst is a pause-stall and a big delete and a rewrite loop, the
    /// lineage holds an abandoned branch the later edits moved back toward and three tone shifts. `evaluate` must then
    /// give exactly one fire, and it must be the highest-precedence one.
    fn all_five_armed(&mut self) -> &mut Self {
        self.bursts.push(BurstRow {
            burst_id: 5,
            node_id: A.into(),
            tx_first: 8,
            tx_last: 10,
            t_start_ms: self.now_ms - 3_000,
            t_end_ms: self.now_ms - 1_000,
            close_reason: "pause".into(),
            chars_ins: 0,
            chars_del: 30,
            rewrite_count: 6,
            stall_ms: 45_000,
            high_friction: true,
        });
        // One abandoned branch, then three tone shifts whose text moved back toward it (undo_fork's predicate).
        let abandoned = "the river carried the boat downstream";
        self.lineage.push(LineageRow {
            lineage_id: "lin_abandoned".into(),
            node_id: A.into(),
            tx_first: 1,
            tx_last: 2,
            classification: "abandoned_branch".into(),
            before_state: "a lake held the raft".into(),
            after_state: abandoned.into(),
            inferred_intent: "wanted motion".into(),
            ai_involvement: "none".into(),
        });
        for (i, tx) in [(1, 3), (2, 5), (3, 7)] {
            self.lineage.push(LineageRow {
                lineage_id: format!("lin_shift{i}"),
                node_id: A.into(),
                tx_first: tx,
                tx_last: tx,
                classification: "tone_shift".into(),
                before_state: "a lake held a raft at dawn".into(),
                // Same words as the abandoned branch plus one: 5/6 overlap, and no length ordering (so loop_breaker
                // does not mistake this for a converging rewrite).
                after_state: format!("{abandoned} quietly"),
                inferred_intent: "drifted".into(),
                ai_involvement: "none".into(),
            });
        }
        self
    }
}

fn para(node_id: &str, text: &str) -> Para {
    Para { node_id: node_id.into(), text: text.into() }
}

fn burst(id: i64, node: &str, tx_last: i64, close: &str, ins: i64, del: i64, rewrites: i64, stall: i64, hf: bool) -> BurstRow {
    BurstRow {
        burst_id: id,
        node_id: node.into(),
        tx_first: tx_last.saturating_sub(2),
        tx_last,
        t_start_ms: 899_000,
        t_end_ms: 900_000,
        close_reason: close.into(),
        chars_ins: ins,
        chars_del: del,
        rewrite_count: rewrites,
        stall_ms: stall,
        high_friction: hf,
    }
}

fn lineage(id: &str, node: &str, tx: i64, class: &str, before: &str, after: &str) -> LineageRow {
    LineageRow {
        lineage_id: id.into(),
        node_id: node.into(),
        tx_first: tx,
        tx_last: tx,
        classification: class.into(),
        before_state: before.into(),
        after_state: after.into(),
        inferred_intent: String::new(),
        ai_involvement: "none".into(),
    }
}

fn card(node: &str, recipe: Recipe, created_ms: i64, resolution: Option<&str>, resolved_ms: Option<i64>) -> CardRecord {
    CardRecord { node_id: node.into(), recipe, created_ms, resolution: resolution.map(str::to_owned), resolved_ms }
}

fn standard() -> Thresholds {
    Thresholds::standard(&BurstConfig::default())
}

// ---------------------------------------------------------------------------------------------------------------------
// §2 the gate, and §4 the precedence

#[test]
fn the_gate_is_a_table_and_summoned_runs_no_automatic_recipe() {
    assert!(allowed_recipes(Mode::Summoned).is_empty(), "Summoned interrupts never");
    assert_eq!(allowed_recipes(Mode::ActiveDrafting), [Recipe::StallBridge, Recipe::LoopBreaker]);
    assert_eq!(allowed_recipes(Mode::ActiveRevising), &PRECEDENCE[..]);
    for r in PRECEDENCE {
        assert!(!recipe_allowed(Mode::Summoned, r), "{} must not be reachable when summoned", r.as_str());
    }
    for r in [Recipe::UndoFork, Recipe::CutCheck, Recipe::VoiceDrift] {
        assert!(!recipe_allowed(Mode::ActiveDrafting, r), "Drafting must never reach {}", r.as_str());
        assert!(recipe_allowed(Mode::ActiveRevising, r));
    }
}

#[test]
fn precedence_is_undo_cut_voice_loop_stall_and_declaration_order_is_that_order() {
    assert_eq!(
        PRECEDENCE.map(Recipe::as_str),
        ["undo_fork", "cut_check", "voice_drift", "loop_breaker", "stall_bridge"]
    );
    // The derived `Ord` is the precedence: `evaluate` and any sort rely on it.
    let mut sorted = PRECEDENCE;
    sorted.sort();
    assert_eq!(sorted, PRECEDENCE);
    assert!(Recipe::UndoFork < Recipe::CutCheck && Recipe::LoopBreaker < Recipe::StallBridge);
}

#[test]
fn profile_gates_recipes_by_name_not_by_prompt() {
    let mut rig = Rig::new();
    rig.all_five_armed();
    let f = rig.facts();
    let th = standard();

    // All five predicates fire on A. This is the arm that makes the gate mean something.
    assert!(!undo_fork(&f, &th).is_empty());
    assert!(!cut_check(&f, &th).is_empty());
    assert!(!voice_drift(&f, &th).is_empty());
    assert!(!loop_breaker(&f, &th).is_empty());
    assert!(!stall_bridge(&f, &th).is_empty());

    // Revising reaches all five, and precedence leaves exactly one card on exactly one paragraph.
    let revising = evaluate(allowed_recipes(Mode::ActiveRevising), &f, &th, &|_| true);
    assert_eq!(revising.len(), 1, "one card per pass: {revising:?}");
    assert_eq!(revising[0].recipe, Recipe::UndoFork);

    // Drafting never evaluates the three it does not list — the facts are identical, only the table changes.
    let drafting_th = Thresholds::drafting(&BurstConfig::default());
    let drafting = evaluate(allowed_recipes(Mode::ActiveDrafting), &f, &drafting_th, &|_| true);
    assert_eq!(drafting.len(), 1, "{drafting:?}");
    for forbidden in [Recipe::UndoFork, Recipe::CutCheck, Recipe::VoiceDrift] {
        assert!(
            !drafting.iter().any(|x| x.recipe == forbidden),
            "Drafting produced {}: {}",
            forbidden.as_str(),
            "the gate is a table lookup, so no prompt can reach it"
        );
    }
    // What it does reach is the highest-precedence recipe it is allowed: loop_breaker outranks stall_bridge.
    assert_eq!(drafting[0].recipe, Recipe::LoopBreaker);
}

#[test]
fn one_card_per_pass_and_precedence_walks_down_the_list() {
    let mut rig = Rig::new();
    rig.all_five_armed();
    let f = rig.facts();
    let th = standard();
    let allowed = allowed_recipes(Mode::ActiveRevising);

    let all = evaluate(allowed, &f, &th, &|_| true);
    assert_eq!(all.len(), 1, "five predicates on one paragraph are still one card");
    assert_eq!(all[0].node_id, A);

    // Block the winners one at a time, cumulatively: the next one down must take the pass, on the same paragraph.
    for (i, expected) in [Recipe::CutCheck, Recipe::VoiceDrift, Recipe::LoopBreaker, Recipe::StallBridge].into_iter().enumerate() {
        let skipped = PRECEDENCE[..=i].to_vec();
        let fires = evaluate(allowed, &f, &th, &|x| !skipped.contains(&x.recipe));
        assert_eq!(fires.len(), 1, "skipping {skipped:?}: {fires:?}");
        assert_eq!(fires[0].recipe, expected, "after skipping {skipped:?}");
    }

    // A mute (or a hold) is applied before the per-paragraph choice, so a blocked top recipe does not hide the one
    // below it — the same closure the runner passes as `eligible`.
    let muted = [Recipe::UndoFork];
    let after_mute = evaluate(allowed, &f, &th, &|x| !muted.contains(&x.recipe));
    assert_eq!(after_mute[0].recipe, Recipe::CutCheck);
}

#[test]
fn no_op_is_the_default_in_a_lively_session() {
    let mut rig = Rig::new();
    rig.doc = vec![para(A, "a first paragraph that is still being written"), para(B, "and a second"), para(C, "and a third")];
    rig.bursts = vec![burst(1, A, 4, "pause", 60, 5, 1, 900, false), burst(2, B, 8, "pause", 40, 2, 0, 300, false)];
    // Lively means the author is still here: five seconds after the last burst, not a hundred (a `pause` burst followed by
    // 100 s of silence IS a stall, and `stall_bridge` is right to say so — see the stall tests).
    rig.now_ms = 905_000;
    rig.lineage = vec![
        lineage("lin_a", A, 3, "refinement", "a first", "a first paragraph that is being"),
        lineage("lin_b", A, 4, "refinement", "a first paragraph that is being", "a first paragraph that is still being written"),
        lineage("lin_c", B, 7, "refinement", "and a second", "and a second"),
    ];
    let f = rig.facts();
    let th = standard();

    for (name, fires) in [
        ("undo_fork", undo_fork(&f, &th)),
        ("cut_check", cut_check(&f, &th)),
        ("voice_drift", voice_drift(&f, &th)),
        ("loop_breaker", loop_breaker(&f, &th)),
        ("stall_bridge", stall_bridge(&f, &th)),
    ] {
        assert!(fires.is_empty(), "{name} interrupted a session it should have left alone: {fires:?}");
    }
    assert!(evaluate(&PRECEDENCE, &f, &th, &|_| true).is_empty());
}

// ---------------------------------------------------------------------------------------------------------------------
// §4 one test per recipe: it fires on its predicate and stays silent on its NO_OP column

#[test]
fn stall_bridge_fires_on_a_pause_then_silences_itself() {
    let mut rig = Rig::new();
    rig.bursts = vec![burst(5, A, 10, "pause", 12, 0, 0, 25_000, false)];
    let th = standard();
    let fires = stall_bridge(&rig.facts(), &th);
    assert_eq!(fires.len(), 1);
    assert_eq!((fires[0].node_id.as_str(), fires[0].burst_id, fires[0].key().as_str()), (A, Some(5), "burst:5"));

    // NO_OP: the stall is at the end of the document — there is no next paragraph to bridge into.
    rig.doc = vec![para(A, "the quick brown fox")];
    assert!(stall_bridge(&rig.facts(), &th).is_empty(), "nothing follows the last paragraph");
    rig.doc = vec![para(A, "the quick brown fox"), para(B, "a second paragraph")];

    // NO_OP: the previous card on this paragraph was dismissed.
    rig.cards = vec![card(A, Recipe::CutCheck, 600_000, Some("dismissed"), Some(600_000))];
    assert!(stall_bridge(&rig.facts(), &th).is_empty(), "a dismissal is a refusal");
    rig.cards.clear();

    // NO_OP: a stall_bridge card already exists on this paragraph this session.
    rig.cards = vec![card(A, Recipe::StallBridge, rig.session_start_ms + 1, None, None)];
    assert!(stall_bridge(&rig.facts(), &th).is_empty());
    // …and one from before this session does not silence it.
    rig.cards = vec![card(A, Recipe::StallBridge, rig.session_start_ms - 1, None, None)];
    assert_eq!(stall_bridge(&rig.facts(), &th).len(), 1);
    rig.cards.clear();

    // NO_OP: the pause is not a pause, and a stale stall is not a stall.
    rig.bursts = vec![burst(5, A, 10, "jump", 12, 0, 0, 25_000, false)];
    assert!(stall_bridge(&rig.facts(), &th).is_empty(), "a jump is not a stall");
    rig.bursts = vec![burst(5, A, 10, "pause", 12, 0, 0, 25_000, false)];
    rig.now_ms += DEFAULT_REWRITE_WINDOW_MS + 1;
    assert!(stall_bridge(&rig.facts(), &th).is_empty(), "a stall from outside the window is history");
    // Drafting asks for twice the pause AND Layer 2's own flag.
    let mut rig = Rig::new();
    rig.bursts = vec![burst(5, A, 10, "pause", 12, 0, 0, 25_000, true)];
    // The author stopped just now: the real stall is 1 s, so only the burst's own 25 s is in play. (The default fixture
    // puts the burst 100 s ago, which since `stopped_for` is a 100 s stall and a different question.)
    rig.bursts[0].t_end_ms = rig.now_ms - 1_000;
    assert!(stall_bridge(&rig.facts(), &Thresholds::drafting(&BurstConfig::default())).is_empty(), "25 s < 40 s in Drafting");
    rig.bursts[0].stall_ms = 40_000;
    rig.bursts[0].high_friction = false;
    assert!(stall_bridge(&rig.facts(), &Thresholds::drafting(&BurstConfig::default())).is_empty(), "high_friction is required in Drafting");
    rig.bursts[0].high_friction = true;
    assert_eq!(stall_bridge(&rig.facts(), &Thresholds::drafting(&BurstConfig::default())).len(), 1);
}

#[test]
fn stall_bridge_reads_the_silence_after_the_burst_because_layer_two_cannot_report_one() {
    // A burst as Layer 2 really writes it: a gap longer than `pause_ms` closes the burst BEFORE it is counted, so
    // `stall_ms` is at most ~4 s whatever the author did next. With the old reading (`stall_ms >= 20 s`) this recipe
    // could never fire on a real vault; it only ever fired on synthetic fixtures.
    let cfg = BurstConfig::default();
    assert!(cfg.pause_ms < cfg.high_friction_stall_ms, "the premise: an in-burst gap cannot reach the stall threshold");
    let mut rig = Rig::new();
    rig.bursts = vec![burst(5, A, 10, "pause", 12, 0, 0, cfg.pause_ms, false)];
    let th = standard();

    rig.bursts[0].t_end_ms = rig.now_ms - 30_000;
    assert_eq!(stall_bridge(&rig.facts(), &th).len(), 1, "30 s of silence after the burst is a stall");
    rig.bursts[0].t_end_ms = rig.now_ms - 10_000;
    assert!(stall_bridge(&rig.facts(), &th).is_empty(), "10 s is thinking, not stuck");

    // …and the author is still stopped: an edit whose burst is still OPEN (so not in `bursts`) is an edit since.
    rig.bursts[0].t_end_ms = rig.now_ms - 30_000;
    let mut facts = rig.facts();
    facts.last_edit_ms = Some(rig.now_ms - 2_000);
    assert!(stall_bridge(&facts, &th).is_empty(), "the author is typing somewhere; no card lands beside them");
    facts.last_edit_ms = Some(rig.now_ms - 30_000);
    assert_eq!(stall_bridge(&facts, &th).len(), 1);

    // Drafting: twice the silence, and the burst itself must have been Layer 2 high-friction.
    let drafting = Thresholds::drafting(&cfg);
    assert!(stall_bridge(&rig.facts(), &drafting).is_empty(), "30 s < 40 s, and not high_friction");
    rig.bursts[0].t_end_ms = rig.now_ms - 45_000;
    assert!(stall_bridge(&rig.facts(), &drafting).is_empty(), "40 s of silence is not enough without high_friction");
    rig.bursts[0].high_friction = true;
    assert_eq!(stall_bridge(&rig.facts(), &drafting).len(), 1);
}

#[test]
fn a_sweep_measures_the_stall_as_the_gap_before_the_author_came_back() {
    let cfg = BurstConfig::default();
    let sweep = Thresholds::sweep(Mode::ActiveRevising, &cfg);
    let mut rig = Rig::new();
    // A paused at 100 s; the next burst anywhere (on B) began at 130 s: a 30 s stall. Then a second case, 5 s.
    let mut a = burst(5, A, 10, "pause", 12, 0, 0, cfg.pause_ms, false);
    a.t_end_ms = 100_000;
    let mut b = burst(6, B, 20, "jump", 10, 0, 0, 0, false);
    b.t_start_ms = 130_000;
    rig.bursts = vec![a, b];
    assert_eq!(rig.facts().stopped_for(&rig.bursts[0]), 30_000);
    assert_eq!(stall_bridge(&rig.facts(), &sweep).len(), 1);
    rig.bursts[1].t_start_ms = 105_000;
    assert_eq!(rig.facts().stopped_for(&rig.bursts[0]), 5_000);
    assert!(stall_bridge(&rig.facts(), &sweep).is_empty(), "the author came straight back: not a stall");
}

#[test]
fn loop_breaker_fires_on_rewrites_and_stands_down_when_they_converge() {
    let mut rig = Rig::new();
    rig.doc = vec![para(A, "the sentence the author keeps rewriting, at about eighty characters long here"), para(B, "next")];
    rig.bursts = vec![burst(7, A, 10, "pause", 20, 20, 3, 0, true)];
    rig.lineage = vec![
        lineage("l1", A, 6, "refinement", "", "the sentence the author keeps rewriting, at about ninety"),
        lineage("l2", A, 8, "refinement", "", "the sentence the author keeps rewriting"),
        lineage("l3", A, 9, "refinement", "", "the sentence the author"),
    ];
    let th = standard();
    let fires = loop_breaker(&rig.facts(), &th);
    assert_eq!(fires.len(), 1, "three rewrites on one paragraph is a loop");
    assert_eq!(fires[0].key(), "burst:7");

    // NO_OP: the rewrites are converging — strictly shorter each time, latest within 15 % of the current text.
    let current = "the sentence the author keeps revising now";
    rig.doc = vec![para(A, current), para(B, "next")];
    let len = current.chars().count() as i64;
    let near = "x".repeat((len as usize) - 1);
    rig.lineage = vec![
        lineage("l1", A, 6, "refinement", "", &"x".repeat(len as usize + 40)),
        lineage("l2", A, 8, "refinement", "", &"x".repeat(len as usize + 10)),
        lineage("l3", A, 9, "refinement", "", &near),
    ];
    assert!(rewrites_are_converging(&rig.lineage, A, 3, current), "strictly shorter and within 15 %");
    assert!(loop_breaker(&rig.facts(), &th).is_empty(), "a converging rewrite is silence");

    // Two versions are needed to say anything about convergence.
    assert!(!rewrites_are_converging(&rig.lineage[..1], A, 3, current));
}

#[test]
fn undo_fork_fires_on_a_branch_the_author_moved_back_toward() {
    let mut rig = Rig::new();
    rig.all_five_armed();
    let th = standard();
    let fires = undo_fork(&rig.facts(), &th);
    assert_eq!(fires.len(), 1);
    assert_eq!(fires[0].lineage_id.as_deref(), Some("lin_abandoned"));
    assert_eq!(fires[0].key(), "lineage:lin_abandoned");

    // NO_OP: the author cut it deliberately — a structural_cut on the same walk.
    rig.lineage.push(lineage("lin_cut", A, 2, "structural_cut", "", ""));
    assert!(undo_fork(&rig.facts(), &th).is_empty(), "a deliberate cut is not a fork to undo");

    // NO_OP: the phrasing is already back in the paragraph.
    let mut rig = Rig::new();
    rig.all_five_armed();
    rig.doc[0].text = "the river carried the boat downstream".into();
    assert!(undo_fork(&rig.facts(), &th).is_empty(), "already restored");
}

#[test]
fn cut_check_fires_on_a_big_delete_and_silences_when_restored() {
    let mut rig = Rig::new();
    rig.bursts = vec![burst(9, A, 10, "big_delete", 0, 31, 0, 0, true)];
    let th = standard();
    let fires = cut_check(&rig.facts(), &th);
    assert_eq!(fires.len(), 1);
    assert_eq!(fires[0].key(), "burst:9");

    // NO_OP: something was written after it.
    rig.bursts.push(burst(10, A, 12, "pause", 5, 0, 0, 100, false));
    assert!(cut_check(&rig.facts(), &th).is_empty(), "the author moved on");
    rig.bursts.pop();

    // NO_OP: the author restored from the cut (a move born after it, naming this paragraph).
    rig.nodes = vec![NodeRow {
        node_id: "n_restored".into(),
        born_kind: "move".into(),
        born_tx: 11,
        parent_id: Some(A.into()),
        end_kind: None,
    }];
    assert!(cut_check(&rig.facts(), &th).is_empty(), "already restored");
    rig.nodes.clear();

    // NO_OP: the paragraph itself is gone (it is also not a paragraph of the document).
    rig.nodes = vec![NodeRow { node_id: A.into(), born_kind: "init".into(), born_tx: 1, parent_id: None, end_kind: Some("deleted".into()) }];
    assert!(cut_check(&rig.facts(), &th).is_empty());
}

#[test]
fn voice_drift_fires_on_a_tone_shift_and_defers_to_pinned_traits() {
    let mut rig = Rig::new();
    rig.lineage = vec![
        lineage("l1", A, 1, "tone_shift", "plain", "ornate latinate clauses"),
        lineage("l2", A, 2, "tone_shift", "plain", "more ornate still"),
        lineage("l3", A, 3, "tone_shift", "plain", "ornate latinate clauses everywhere"),
    ];
    let th = standard();
    assert_eq!(voice_drift(&rig.facts(), &th).len(), 1);
    assert_eq!(voice_drift(&rig.facts(), &th)[0].lineage_id.as_deref(), Some("l3"));

    // NO_OP: the profile cannot be read.
    rig.profile_readable = false;
    assert!(voice_drift(&rig.facts(), &th).is_empty(), "no profile, nothing to drift from");
    rig.profile_readable = true;

    // NO_OP: the drift is toward a PINNED trait — pinned wins.
    rig.traits = vec![TraitRow { statement: "ornate latinate clauses".into(), kind: TraitKind::Pinned }];
    assert!(voice_drift(&rig.facts(), &th).is_empty(), "the author asked for this voice");
    rig.traits.clear();

    // A MUTED trait predicts the drift: one tone shift is enough, and the trait is not in the agent's context anywhere.
    rig.lineage.truncate(1);
    rig.traits = vec![TraitRow { statement: "ornate latinate clauses".into(), kind: TraitKind::Muted }];
    assert_eq!(voice_drift(&rig.facts(), &th).len(), 1, "a muted trait is a refusal the text is ignoring");
    rig.traits = vec![TraitRow { statement: "ornate latinate clauses".into(), kind: TraitKind::Active }];
    assert!(voice_drift(&rig.facts(), &th).is_empty(), "an active trait is not a drift signal on its own");
}

// ---------------------------------------------------------------------------------------------------------------------
// §6 cooldowns: derived from rows, never reset by a profile switch

#[test]
fn a_dismissal_silences_the_paragraph_and_two_silence_the_document() {
    let mut rig = Rig::new();
    rig.cards = vec![card(A, Recipe::StallBridge, rig.session_start_ms + 5, Some("dismissed"), Some(rig.session_start_ms + 5))];
    let cd = Cooldowns::default();
    let f = rig.facts();
    let fire = Fire { recipe: Recipe::StallBridge, node_id: A.into(), burst_id: Some(1), lineage_id: None };
    let other = Fire { recipe: Recipe::StallBridge, node_id: B.into(), burst_id: Some(2), lineage_id: None };
    assert_eq!(hold(&fire, &f, &BTreeSet::new(), &cd), Some(Hold::NodeSilenced));
    assert_eq!(hold(&other, &f, &BTreeSet::new(), &cd), None, "one dismissal is not the whole document");

    // A dismissal from BEFORE this session does not count: "for the session" is literal. (The card must also be
    // older than the paragraph's own 20-minute quiet, which applies to any card, resolved or not.)
    rig.cards[0].created_ms = rig.now_ms - cd.node_quiet_ms - 1;
    rig.cards[0].resolved_ms = Some(rig.session_start_ms - 1);
    assert_eq!(hold(&fire, &rig.facts(), &BTreeSet::new(), &cd), None);

    // Two this session and the document is silent for the rest of it.
    rig.cards = vec![
        card(A, Recipe::StallBridge, rig.session_start_ms + 1, Some("dismissed"), Some(rig.session_start_ms + 1)),
        card(B, Recipe::LoopBreaker, rig.session_start_ms + 2, Some("dismissed"), Some(rig.session_start_ms + 2)),
    ];
    assert_eq!(doc_hold(&rig.facts(), &cd), Some(Hold::DocSilenced));
    assert_eq!(hold(&other, &rig.facts(), &BTreeSet::new(), &cd), Some(Hold::DocSilenced));
}

#[test]
fn cooldowns_survive_a_profile_switch_and_a_mute_is_one_lookup() {
    let mut rig = Rig::new();
    rig.cards = vec![card(A, Recipe::UndoFork, rig.now_ms - 1_000, None, None)];
    let cd = Cooldowns::default();
    let f = rig.facts();
    let undo = Fire { recipe: Recipe::UndoFork, node_id: A.into(), burst_id: None, lineage_id: Some("l1".into()) };
    let stall = Fire { recipe: Recipe::StallBridge, node_id: A.into(), burst_id: Some(1), lineage_id: None };

    // `hold` takes no mode: switching Drafting -> Revising cannot reopen a paragraph, whatever the runner passes.
    for mode in [Mode::Summoned, Mode::ActiveDrafting, Mode::ActiveRevising] {
        assert_eq!(hold(&undo, &f, &BTreeSet::new(), &cd), Some(Hold::NodeQuiet), "{mode:?} must not reopen it");
        // …and the recipe gate does not change the cooldown either: a Drafting pass simply never evaluates undo_fork.
        if !recipe_allowed(mode, undo.recipe) {
            continue;
        }
        assert_eq!(hold(&undo, &f, &BTreeSet::new(), &cd), Some(Hold::NodeQuiet));
    }

    // A mute is a set membership check, checked before the document budget (silence is the cheapest answer).
    let mut muted = BTreeSet::new();
    muted.insert(Recipe::StallBridge);
    assert_eq!(hold(&stall, &f, &muted, &cd), Some(Hold::RecipeMuted));
    muted.clear();
    assert_eq!(hold(&stall, &f, &muted, &cd), Some(Hold::NodeQuiet), "the card quiets the paragraph for any recipe");

    // A different paragraph with no cards is free … until the hourly budget is spent (six cards, any node).
    rig.cards.clear();
    assert_eq!(hold(&stall, &rig.facts(), &muted, &cd), None);
    for i in 0..cd.doc_budget as i64 {
        rig.cards.push(card(B, Recipe::CutCheck, rig.now_ms - 10_000 + i, None, None));
    }
    assert_eq!(hold(&stall, &rig.facts(), &muted, &cd), Some(Hold::BudgetSpent));
    assert_eq!(doc_hold(&rig.facts(), &cd), Some(Hold::BudgetSpent));
}

#[test]
fn a_question_already_asked_is_not_asked_again() {
    let mut rig = Rig::new();
    let cd = Cooldowns::default();
    let fire = Fire { recipe: Recipe::LoopBreaker, node_id: A.into(), burst_id: Some(7), lineage_id: None };
    rig.turns = vec![TurnRecord { node_id: A.into(), recipe: Recipe::LoopBreaker, trigger_key: "burst:7".into(), created_ms: rig.now_ms - 1 }];
    assert_eq!(hold(&fire, &rig.facts(), &BTreeSet::new(), &cd), Some(Hold::AlreadyAsked), "the same trigger is not re-bought");

    // A DIFFERENT trigger on the same paragraph, inside the ask window, is also held — a NO_OP was already paid for.
    let other = Fire { recipe: Recipe::LoopBreaker, node_id: A.into(), burst_id: Some(8), lineage_id: None };
    assert_eq!(hold(&other, &rig.facts(), &BTreeSet::new(), &cd), Some(Hold::AlreadyAsked));

    // Outside the window a new trigger is fair game again.
    rig.turns[0].created_ms = rig.now_ms - cd.ask_quiet_ms - 1;
    assert_eq!(hold(&other, &rig.facts(), &BTreeSet::new(), &cd), None);
}

// ---------------------------------------------------------------------------------------------------------------------
// the small surfaces the runner will lean on

#[test]
fn modes_and_recipes_round_trip_through_their_names() {
    for m in [Mode::Summoned, Mode::ActiveDrafting, Mode::ActiveRevising] {
        assert_eq!(Mode::from_str(m.as_str()), Some(m));
    }
    for r in PRECEDENCE {
        assert_eq!(Recipe::from_str(r.as_str()), Some(r));
    }
    assert_eq!(Mode::from_str("active"), None, "no aliases: the profile is a table, not a guess");
    assert_eq!(Recipe::from_str("undo_fork "), None);
}

#[test]
fn fires_can_be_walked_in_document_order() {
    let mut rig = Rig::new();
    rig.all_five_armed();
    rig.bursts.push(burst(12, B, 20, "big_delete", 0, 40, 0, 0, true));
    let f = rig.facts();
    let th = standard();
    // `evaluate` is precedence-first; a sweep walks the document instead.
    let fires = evaluate(&PRECEDENCE, &f, &th, &|_| true);
    assert_eq!(fires[0].node_id, A, "precedence first");
    let ordered = in_document_order(vec![
        Fire { recipe: Recipe::StallBridge, node_id: B.into(), burst_id: Some(12), lineage_id: None },
        Fire { recipe: Recipe::CutCheck, node_id: A.into(), burst_id: Some(5), lineage_id: None },
    ], &f.doc);
    assert_eq!(ordered.iter().map(|x| x.node_id.as_str()).collect::<Vec<_>>(), vec![A, B]);
}

#[test]
fn a_trigger_serialises_the_friction_it_names() {
    let fire = Fire { recipe: Recipe::VoiceDrift, node_id: A.into(), burst_id: None, lineage_id: Some("lin_1".into()) };
    let json = serde_json::to_value(Trigger::of(&fire, "active")).unwrap();
    assert_eq!(json["recipe"], "voice_drift");
    assert_eq!(json["nodeId"], A);
    assert_eq!(json["lineageId"], "lin_1");
    assert_eq!(json["origin"], "active");
    assert!(json.get("burstId").is_none(), "an absent id is absent, not null");

    let bursted = Trigger::of(&Fire { recipe: Recipe::CutCheck, node_id: A.into(), burst_id: Some(7), lineage_id: None }, "whole_work");
    assert_eq!(serde_json::to_value(bursted).unwrap()["burstId"], 7);
}

#[test]
fn a_sweep_reads_the_whole_history_and_judges_paragraphs_on_their_own() {
    let cfg = BurstConfig::default();
    let sweep = Thresholds::sweep(Mode::ActiveRevising, &cfg);
    assert_eq!(sweep.max_age_ms, i64::MAX, "a cut from last week is still a cut in a manual sweep");
    assert!(!sweep.doc_idle, "another paragraph's edit does not make this one current");
    assert_eq!(Thresholds::sweep(Mode::ActiveDrafting, &cfg).stall_ms, cfg.high_friction_stall_ms * 2, "the profile still binds");

    // Same facts, different reading: the idle-document rule silences Active Mode but not a sweep.
    let mut rig = Rig::new();
    rig.bursts = vec![burst(5, A, 10, "pause", 0, 25, 0, 30_000, true), burst(6, B, 20, "jump", 10, 0, 0, 0, false)];
    assert!(stall_bridge(&rig.facts(), &standard()).is_empty(), "the author moved on (doc_idle)");
    assert_eq!(stall_bridge(&rig.facts(), &Thresholds::sweep(Mode::ActiveRevising, &cfg)).len(), 1);
}

// ---------------------------------------------------------------------------------------------------------------------
// §5 the output schema: the validator, not the prompt, is the contract

fn ctx(node: &str) -> TriggerCtx {
    let mut shown_lineage_ids = HashSet::new();
    shown_lineage_ids.insert("lin_1".to_string());
    let mut shown_burst_ids = HashSet::new();
    shown_burst_ids.insert(7i64);
    TriggerCtx {
        recipe: Recipe::CutCheck,
        node_id: node.into(),
        burst_id: Some(7),
        lineage_id: None,
        shown_lineage_ids,
        shown_burst_ids,
    }
}

fn doc() -> Vec<Para> {
    vec![para(A, "the quick brown fox"), para(B, "a second paragraph")]
}

#[test]
fn the_validator_accepts_the_two_legal_shapes() {
    let d = doc();
    assert_eq!(
        validate_card(r#"{"action":"NO_OP","reason":"the author is drafting"}"#, &ctx(A), &d).unwrap(),
        Verdict::NoOp { reason: "the author is drafting".into() }
    );
    // A fenced reply is the same JSON: the fence is stripped, not punished.
    assert!(matches!(
        validate_card("```json\n{\"action\":\"NO_OP\",\"reason\":\"momentum\"}\n```", &ctx(A), &d).unwrap(),
        Verdict::NoOp { .. }
    ));
    let card = validate_card(
        r#"{"action":"CARD","card":{"kind":"comment","target_node_id":"n_aaaaaaaaaaaa","body":"The setup is gone. A reader will not know who 'he' is.","rationale":"restores the referent","evidence":{"lineage_ids":["lin_1"],"burst_ids":[7]}}}"#,
        &ctx(A),
        &d,
    )
    .unwrap();
    let Verdict::Card(card) = card else { panic!("expected a card") };
    assert_eq!(card.kind, CardKind::Comment);
    assert_eq!(card.evidence.lineage_ids, ["lin_1"]);
    assert_eq!(card.evidence.burst_ids, [7]);

    // An inline edit must quote the paragraph exactly.
    let edit = validate_card(
        r#"{"action":"CARD","card":{"kind":"inline_edit","target_node_id":"n_aaaaaaaaaaaa","body":"","diff":{"from":"the quick brown fox","to":"the quick brown fox, mid-stride"},"rationale":"tightens the opening","evidence":{}}}"#,
        &ctx(A),
        &d,
    )
    .unwrap();
    assert!(matches!(edit, Verdict::Card(Card { kind: CardKind::InlineEdit, .. })));
}

#[test]
fn validator_rejects_every_illegal_shape_by_name() {
    let d = doc();
    let cases: Vec<(&str, &str, CardError)> = vec![
        (r#"{"action":"SUGGEST"}"#, "an unknown action", CardError::UnknownAction("SUGGEST".into())),
        (r#"{"action":"NO_OP"}"#, "NO_OP without a reason", CardError::NoOpWithoutReason),
        (
            r#"{"action":"CARD","card":{"kind":"post","target_node_id":"n_aaaaaaaaaaaa","body":"x","rationale":"y"}}"#,
            "an unknown kind",
            CardError::UnknownKind("post".into()),
        ),
        (
            r#"{"action":"CARD","card":{"kind":"comment","target_node_id":"n_zzzzzzzzzzzz","body":"x","rationale":"y"}}"#,
            "a target that is not a paragraph",
            CardError::TargetNotInDocument("n_zzzzzzzzzzzz".into()),
        ),
        (
            r#"{"action":"CARD","card":{"kind":"comment","target_node_id":"n_bbbbbbbbbbbb","body":"x","rationale":"y"}}"#,
            "a target that is not the trigger's paragraph",
            CardError::TargetNotTriggerNode { expected: A.into(), got: B.into() },
        ),
        (
            r#"{"action":"CARD","card":{"kind":"inline_edit","target_node_id":"n_aaaaaaaaaaaa","body":"","rationale":"y"}}"#,
            "an inline edit with no diff",
            CardError::InlineEditWithoutDiff,
        ),
        (
            r#"{"action":"CARD","card":{"kind":"inline_edit","target_node_id":"n_aaaaaaaaaaaa","body":"","diff":{"from":"a different paragraph","to":"x"},"rationale":"y"}}"#,
            "a diff.from that is not the current text",
            CardError::DiffFromNotCurrentText,
        ),
        (
            r#"{"action":"CARD","card":{"kind":"comment","target_node_id":"n_aaaaaaaaaaaa","body":"One. Two. Three.","rationale":"y"}}"#,
            "a body over two sentences",
            CardError::BodyTooLong(3),
        ),
        (
            r#"{"action":"CARD","card":{"kind":"comment","target_node_id":"n_aaaaaaaaaaaa","body":"","rationale":"y"}}"#,
            "an empty comment",
            CardError::EmptyBody,
        ),
        (
            r#"{"action":"CARD","card":{"kind":"comment","target_node_id":"n_aaaaaaaaaaaa","body":"x","rationale":"   "}}"#,
            "an empty rationale",
            CardError::EmptyRationale,
        ),
        (
            r#"{"action":"CARD","card":{"kind":"comment","target_node_id":"n_aaaaaaaaaaaa","body":"x","rationale":"y","evidence":{"lineage_ids":["lin_404"]}}}"#,
            "evidence the app cannot show",
            CardError::UnverifiableEvidence { kind: "lineage_id", id: "lin_404".into() },
        ),
        (r#"not json at all"#, "a malformed reply", CardError::Malformed(String::new())),
        (
            r#"{"action":"NO_OP","reason":"a"}{"action":"NO_OP","reason":"b"}"#,
            "two replies in one",
            CardError::SecondCard,
        ),
    ];
    for (reply, what, expected) in cases {
        match validate_card(reply, &ctx(A), &d) {
            Ok(v) => panic!("{what} was accepted: {v:?}"),
            Err(err) => assert_eq!(
                std::mem::discriminant(&err),
                std::mem::discriminant(&expected),
                "{what}: got {err:?}, wanted {expected:?}"
            ),
        }
    }
}

#[test]
fn sentence_count_is_deliberately_conservative() {
    assert_eq!(sentence_count(""), 0);
    assert_eq!(sentence_count("   "), 0);
    assert_eq!(sentence_count("one sentence"), 1);
    assert_eq!(sentence_count("One. Two."), 2);
    assert_eq!(sentence_count("Pi is 3.5 exactly."), 1, "\"3.5\" is not a boundary");
    assert_eq!(sentence_count("e.g. this"), 2, "an abbreviation errs toward refusing: the retry says why");
    assert_eq!(sentence_count("Really? Yes!"), 2);
}

// ---------------------------------------------------------------------------------------------------------------------
// §3 the prompt: muted traits are not in it, and the target paragraph always is

fn profile() -> EffectiveProfile {
    EffectiveProfile {
        traits: vec![
            EffectiveTrait { trait_id: 1, statement: "prefers short declaratives".into(), pinned: false },
            EffectiveTrait { trait_id: 2, statement: "keeps metaphors concrete".into(), pinned: true },
        ],
        rules: vec![EffectiveRule { rule_id: 1, text: "never use the word 'delve'".into(), priority: 1 }],
        negative: vec![NegativeTrait { trait_id: 3, statement: "writes ornate latinate clauses".into() }],
        omitted: 0,
        omitted_ids: vec![],
    }
}

#[test]
fn taste_lines_carry_the_positive_profile_and_never_a_muted_trait() {
    let lines = taste_lines(&profile());
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "prefers short declaratives");
    assert_eq!(lines[1], "keeps metaphors concrete (pinned by the author)");
    assert_eq!(lines[2], "Author rule: never use the word 'delve'");
    assert!(
        !lines.iter().any(|l| l.contains("ornate")),
        "a muted trait is a refusal, not an instruction to the agent: {lines:?}"
    );
}

#[test]
fn build_prompt_names_the_target_and_counts_what_it_dropped() {
    let d = vec![PromptPara { node_id: A.into(), text: "the quick brown fox".into(), origin: Origin::Human }];
    let taste = taste_lines(&profile());
    let fire = Fire { recipe: Recipe::CutCheck, node_id: A.into(), burst_id: Some(7), lineage_id: None };
    let bursts = vec![burst(7, A, 10, "big_delete", 0, 31, 0, 0, true)];
    let input = PromptInput { fire: &fire, doc: &d, taste: &taste, lineage: &[], bursts: &bursts };
    let prompt = build_prompt(&input);

    let system = &prompt.messages[0].content;
    assert!(system.contains("You are Stet's private margin collaborator"), "the shared base prompt");
    assert!(system.contains(Recipe::CutCheck.instructions()), "the winning recipe is injected");
    assert!(system.contains("ONE JSON object"), "the output contract is appended");
    assert!(!system.contains("ornate"), "muted traits never reach the agent");

    let user = &prompt.messages[1].content;
    assert!(user.contains("\"target_node_id\""), "{user}");
    assert!(user.contains("the quick brown fox"), "the target block's text is in the turn");
    assert!(user.contains("\"recipe\": \"cut_check\""));
    assert!(user.contains("\"chars_deleted\": 31"), "the friction rows are the evidence");
    assert!(user.contains("whole_document_paragraphs_omitted"), "what was dropped is stated, not silent");
}

#[test]
fn build_prompt_keeps_the_target_even_past_the_budget() {
    // One paragraph larger than the whole budget: it is the target, so it stays; the others are counted as omitted.
    let huge = "x".repeat(MAX_DOC_CHARS + 100);
    let d = vec![
        PromptPara { node_id: A.into(), text: huge.clone(), origin: Origin::Human },
        PromptPara { node_id: B.into(), text: "a second paragraph".into(), origin: Origin::AcceptedAi },
    ];
    let fire = Fire { recipe: Recipe::StallBridge, node_id: A.into(), burst_id: Some(1), lineage_id: None };
    let input = PromptInput { fire: &fire, doc: &d, taste: &[], lineage: &[], bursts: &[] };
    let prompt = build_prompt(&input);
    let user = &prompt.messages[1].content;
    assert!(user.contains(&huge), "the paragraph under discussion is never the one dropped");
    assert!(user.contains("\"whole_document_paragraphs_omitted\": 1"), "{user}");
}

#[test]
fn with_card_feedback_appends_the_refusal_without_touching_the_original() {
    let original = Prompt::system_user("sys", "user");
    let next = with_card_feedback(&original, "body is 3 sentences: the limit is 2");
    assert_eq!(original.messages[1].content, "user", "the original prompt is unchanged");
    assert!(next.messages[1].content.starts_with("user"));
    assert!(next.messages[1].content.contains("Your previous reply was rejected"));
    assert!(next.messages[1].content.contains("the limit is 2"));
    // A long refusal is clipped: the retry prompt is not a channel for a model's essay.
    let clipped = with_card_feedback(&original, &"e".repeat(5_000));
    assert!(clipped.messages[1].content.chars().count() < 700);
}

// ---------------------------------------------------------------------------------------------------------------------
// Not covered here, and where they are (docs/active-mode.md §7)
//
// `modes::no_op_is_the_default` as a 200-op script and `whole_work::caps_at_five_and_is_cancellable` both need the
// runner: the first needs a session replayed through `l1_events → l2_bursts → triggers` over time, the second needs an
// actual sweep that walks paragraphs and can be cancelled mid-flight. They live in `workers::agent` (`agent_tests.rs`),
// next to the rest of the runner-level §7 tests: `profile_gates_recipes_by_name`, `one_card_per_pass_and_precedence`,
// `cooldowns_survive_profile_switch`, `dismissal_silences_the_recipe_for_the_document`.
