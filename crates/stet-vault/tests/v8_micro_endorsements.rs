//! Unit and integration tests for micro-turn stance classification, substantive assistant
//! proposal filtering/compaction, human-signed `preference.prefers` / `preference.rejects` arrow
//! minting in `Vault::ingest_turns_batch_atomic`, Author Taste Profile isolation, fail-closed
//! privacy (`off_the_record` / `shredded` / `vault_only`), and `Vault::densify_graph` inclusion of
//! stance-anchored `TurnAssistant` proposals.

use std::collections::BTreeSet;

use serde_json::{json, Value};

use stet_vault::store::Key;
use stet_vault::v8::densify::{
    DensifyGraphRequest, DEFAULT_KNN_SIM_THRESHOLD, DEFAULT_MEME_SIM_THRESHOLD,
    PRED_SEMANTIC_BRIDGE,
};
use stet_vault::v8::embedding::EMBEDDING_DIM;
use stet_vault::v8::signing::{verify_arrow_signature, verify_node_signature};
use stet_vault::v8::{
    classify_micro_turn_stance, compact_assistant_proposal_excerpt,
    is_substantive_assistant_proposal, ArrowRole, ArrowStatus, ArrowType, AuthorRole,
    MicroTurnStance, NewArrow, NewNode, NodeKind, PreparedTurnNode, ReanalyzeTasteRequest,
    RootEntropy, SetOffTheRecordRequest, Vault, Visibility,
};

const KEY: [u8; 32] = [0x67; 32];
const ENTROPY: [u8; 32] = [0x4c; 32];
const TEST_EMBED_MODEL: &str = "test-embed-384";

fn open_mem() -> Vault {
    Vault::open_in_memory_with_entropy(Key::from_bytes(KEY), RootEntropy::from_bytes(ENTROPY))
        .expect("open in-memory v8 vault")
}

fn unit_axis(axis: usize) -> Vec<f32> {
    let mut v = vec![0.0_f32; EMBEDDING_DIM];
    v[axis] = 1.0;
    v
}

#[allow(clippy::too_many_arguments)]
fn make_user_turn(
    author_pubkey: &str,
    session_id: &str,
    turn_index: i64,
    source_ref: &str,
    content: &str,
    visibility: Visibility,
    created_at: i64,
    local_meta: Value,
) -> PreparedTurnNode {
    PreparedTurnNode {
        node: NewNode {
            id: String::new(),
            kind: NodeKind::TurnUser,
            author_pubkey: author_pubkey.to_owned(),
            parent_id: None,
            span: None,
            content: content.to_owned(),
            visibility,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": source_ref,
                    "session_id": session_id,
                    "turn_index": turn_index,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at,
        },
        local_meta_json: local_meta.to_string(),
        replies_to_prev_in_session: true,
        session_key: session_id.to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
fn make_assistant_turn(
    bot_pubkey: &str,
    session_id: &str,
    turn_index: i64,
    source_ref: &str,
    content: &str,
    visibility: Visibility,
    created_at: i64,
    local_meta: Value,
) -> PreparedTurnNode {
    PreparedTurnNode {
        node: NewNode {
            id: String::new(),
            kind: NodeKind::TurnAssistant,
            author_pubkey: bot_pubkey.to_owned(),
            parent_id: None,
            span: None,
            content: content.to_owned(),
            visibility,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": source_ref,
                    "session_id": session_id,
                    "turn_index": turn_index,
                    "host": "antigravity",
                    "provenance_role": "bot",
                    "provenance_source": "assistant_proposal",
                })
                .to_string(),
            ),
            created_at,
        },
        local_meta_json: local_meta.to_string(),
        replies_to_prev_in_session: true,
        session_key: session_id.to_owned(),
    }
}

#[test]
fn classify_micro_turn_stance_handles_endorse_reject_questions_and_negatives() {
    assert_eq!(MicroTurnStance::Endorse.as_str(), "endorse");
    assert_eq!(MicroTurnStance::Reject.as_str(), "reject");
    assert_eq!(
        MicroTurnStance::parse("endorse"),
        Some(MicroTurnStance::Endorse)
    );
    assert_eq!(
        MicroTurnStance::parse("  REJECT "),
        Some(MicroTurnStance::Reject)
    );
    assert_eq!(MicroTurnStance::parse("neutral"), None);
    assert_eq!(
        serde_json::to_string(&MicroTurnStance::Endorse).unwrap(),
        "\"endorse\""
    );
    assert_eq!(
        serde_json::from_str::<MicroTurnStance>("\"reject\"").unwrap(),
        MicroTurnStance::Reject
    );

    let endorse_cases = [
        "yes",
        "Yes!",
        "yeah.",
        "yep",
        "yup",
        "y",
        "ok",
        "okay",
        "sure",
        "agreed",
        "agree",
        "I agree!",
        "proceed",
        "prcoeed",
        "continue",
        "go",
        "go ahead",
        "go for it",
        "do it",
        "run it",
        "ship it",
        "LGTM!",
        "approved",
        "approve",
        "sounds good",
        "looks good.",
        "make it so",
        "sgtm",
        "go with your rec",
        "go with you r rec",
        "go with your recommendation",
        "follow your rec",
        "follow your recommendation",
        "yes please",
        "yes, please",
        "yes do it",
        "yes proceed",
        "Yes,   proceed!",
        "ok proceed",
        "ok, proceed",
        "sure proceed",
        "sure, proceed",
        "yep do it",
        "yep, do it",
        "let's do it",
        "let\u{2019}s do it",
        "lets do it",
        "let's do that",
        "lets do that",
        "do that",
        "parallelize",
        "both",
        "yes both",
        "yes, both",
        "do both",
        "run both",
        "all",
        "all of them",
        "all 2",
        "all 3",
        "all 4",
        "1",
        "2",
        "3",
        "4",
        "a",
        "b",
        "c",
        "option 1",
        "option 2",
        "option 3",
        "option a",
        "option b",
        "option c",
        "do 1",
        "do 2",
        "do 3",
        "do a",
        "do b",
        "pick 1",
        "pick 2",
        "let's do 1",
        "lets do 1",
        "let's do 2",
        "lets do 2",
        "let's do a",
        "let's do b",
        "actually 1",
        "actually 2",
        "actually 3",
        "act ually 3",
        "proceed with 1",
        "proceed with 2",
        "proceed with 3",
        "proceed with a",
        "proceed with b",
        "can we proceed with 1",
        "can we proceed with 2",
        "can we proceed with 1?",
        "can we proceed with both?",
        "can we do 1?",
        "can we do both?",
        "let's do 2?",
    ];
    for text in endorse_cases {
        assert_eq!(
            classify_micro_turn_stance(text),
            Some(MicroTurnStance::Endorse),
            "expected Endorse for {text:?}"
        );
    }

    let reject_cases = [
        "no",
        "No!",
        "nope",
        "nah",
        "n",
        "drop it",
        "drop",
        "drop that",
        "cancel",
        "cancel it",
        "skip",
        "skip it",
        "skip that",
        "never mind",
        "nevermind",
        "nvm",
        "stop",
        "abort",
        "revert",
        "revert it",
        "don't",
        "dont",
        "don't do that",
        "don\u{2019}t do that",
        "dont do that",
        "don't do it",
        "dont do it",
        "pass",
        "no thanks",
        "no, drop it",
        "no drop it",
        "no, skip it",
        "no skip it",
        "reject",
        "reject it",
        "scratch that",
        "forget it.",
    ];
    for text in reject_cases {
        assert_eq!(
            classify_micro_turn_stance(text),
            Some(MicroTurnStance::Reject),
            "expected Reject for {text:?}"
        );
    }

    let long_81_chars = "a".repeat(81);
    let long_utf8_81_chars = "é".repeat(81);
    let negative_cases = [
        "",
        "   ",
        "?",
        "yes?",
        "no?",
        "ok?",
        "proceed?",
        "what? yes",
        "should we refactor the parser?",
        "status",
        "report",
        "thanks",
        "thank you",
        "done",
        "commit",
        "push",
        "what changed",
        "explain",
        "how does it work",
        "how does it work?",
        long_81_chars.as_str(),
        long_utf8_81_chars.as_str(),
    ];
    for text in negative_cases {
        assert_eq!(
            classify_micro_turn_stance(text),
            None,
            "expected None for {text:?}"
        );
    }
}

#[test]
fn assistant_proposal_filter_and_compactor_handle_code_fences_logs_and_utf8() {
    // Short replies and host/system wrappers are rejected.
    assert!(!is_substantive_assistant_proposal(
        "Done! Updated the module and ran the tests."
    ));
    for prefix in [
        "<SYSTEM_MESSAGE> Long wrapper payload with plenty of English words and more than sixty characters in total.",
        "<CONTEXT_SUMMARY> Long wrapper payload with plenty of English words and more than sixty characters in total.",
        "[OUT-OF-BAND USER MESSAGE] Long wrapper payload with plenty of English words and more than sixty characters in total.",
        "<permissions instructions> Long wrapper payload with plenty of English words and more than sixty characters in total.",
        "<recommended_plugins> Long wrapper payload with plenty of English words and more than sixty characters in total.",
        "Command exited with status 1 after running the full workspace verification harness across several crates.",
    ] {
        assert!(
            !is_substantive_assistant_proposal(prefix),
            "wrapper must be rejected: {prefix:?}"
        );
    }

    // Pure fenced code block with minimal intro is rejected.
    let pure_fence = "Here you go:\n```rust\nfn main() {\n    println!(\"hello world\");\n}\n```";
    assert!(!is_substantive_assistant_proposal(pure_fence));

    // Unfenced compiler error / code dump (>= 55% code/error lines) is rejected.
    let error_dump = "\
Here is the exact compiler failure observed when compiling the workspace right now across all crates:
error[E0308]: mismatched types
 --> crates/stet-vault/src/v8/credo_prompts.rs:42:12
  |
42 |     let x: usize = foo::bar(a, b);
  |                    ^^^^^^^^^^^^^^ expected usize, found String
error: could not compile stet-vault due to previous error";
    assert!(!is_substantive_assistant_proposal(error_dump));

    // Substantive proposal with inline backtick Rust paths AND a 10-line fenced snippet passes.
    let mut ten_line_code = String::from("```rust\n");
    for i in 1..=10 {
        ten_line_code.push_str(&format!("let step_{i} = {i};\n"));
    }
    ten_line_code.push_str("```");
    let proposal = format!(
        "I recommend introducing `MicroTurnStance` and minting human-signed `ArrowRole::Preference` arrows in `Vault::ingest_turns_batch_atomic`.\n\n\n\n{ten_line_code}\n\n\nOption 1 preserves strict provenance while keeping unendorsed assistant chatter out of the graph."
    );
    assert!(is_substantive_assistant_proposal(&proposal));

    // Compactor replaces >8-line fenced blocks, keeps <=8-line blocks, and collapses 3+ newlines.
    let compacted = compact_assistant_proposal_excerpt(&proposal, 500);
    assert!(
        compacted.contains("[code block omitted]"),
        "expected >8-line fence omitted: {compacted}"
    );
    assert!(
        !compacted.contains("let step_1 = 1;"),
        "long code body should be removed: {compacted}"
    );
    assert!(
        !compacted.contains("\n\n\n"),
        "excessive blank lines should collapse to 2 newlines: {compacted:?}"
    );

    let short_fence = "Short example illustrating the two enum variants clearly for review:\n\n```rust\nline1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\n```\n\nLet me know if this looks right.";
    let compacted_short = compact_assistant_proposal_excerpt(short_fence, 500);
    assert!(
        compacted_short.contains("line8") && !compacted_short.contains("[code block omitted]"),
        "<=8-line fence must be preserved: {compacted_short}"
    );

    // UTF-8 multibyte truncation honors `max_chars.max(64)` floor and never splits codepoints.
    let utf8_long = format!(
        "Café architecture résumé proposal {} with naïve boundary handling across multilingual streams.",
        "🧠🚀日本語".repeat(20)
    );
    let trunc_floor = compact_assistant_proposal_excerpt(&utf8_long, 12);
    assert!(trunc_floor.ends_with('…'));
    assert!(
        trunc_floor.chars().count() <= 64,
        "floor cap 64 exceeded: {} chars",
        trunc_floor.chars().count()
    );
    assert!(
        trunc_floor.chars().count() >= 32,
        "truncation should keep substantial prefix: {trunc_floor:?}"
    );

    let trunc_word = compact_assistant_proposal_excerpt(
        "Option one isolates assistant proposals behind human-signed preference arrows so unendorsed model output never pollutes taste metrics or semantic links.",
        90,
    );
    assert!(trunc_word.ends_with('…'));
    assert!(trunc_word.chars().count() <= 90);
    assert!(
        !trunc_word.ends_with(" …"),
        "ellipsis should attach cleanly without trailing space: {trunc_word:?}"
    );
}

#[test]
fn ingest_turns_batch_atomic_mints_human_signed_preference_arrows_and_is_idempotent() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot_pk = vault
        .ensure_derived_actor(AuthorRole::Bot, "assistant:claude")
        .unwrap()
        .pubkey;
    let base_ts = 1_766_900_000_000i64;

    let proposal_endorse = "I recommend separating the stance classifier into a pure deterministic function and minting human-signed preference arrows only onto substantive assistant proposals.";
    let proposal_reject = "Alternatively we could drop TurnAssistant storage completely and run an LLM pass over raw logs after each session closes.";

    // 1. Batch with Endorse (`"yes, proceed"`) and Reject (`"drop it"`) after `TurnAssistant`s.
    let batch = vec![
        make_user_turn(
            &root_pk,
            "s-stance-1",
            1,
            "antigravity:/tmp/t1",
            "How should we wire micro-endorsements into the v8 vault?",
            Visibility::Staged,
            base_ts,
            json!({"ui_state": "canon", "prompt_signal": "substantive"}),
        ),
        make_assistant_turn(
            &bot_pk,
            "s-stance-1",
            2,
            "antigravity:/tmp/t1",
            proposal_endorse,
            Visibility::Staged,
            base_ts + 2_000,
            json!({"ui_state": "canon"}),
        ),
        make_user_turn(
            &root_pk,
            "s-stance-1",
            3,
            "antigravity:/tmp/t1",
            "yes, proceed",
            Visibility::Staged,
            base_ts + 4_000,
            json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "endorse"}),
        ),
        make_assistant_turn(
            &bot_pk,
            "s-stance-1",
            4,
            "antigravity:/tmp/t1",
            proposal_reject,
            Visibility::Staged,
            base_ts + 6_000,
            json!({"ui_state": "canon"}),
        ),
        make_user_turn(
            &root_pk,
            "s-stance-1",
            5,
            "antigravity:/tmp/t1",
            "drop it",
            Visibility::Staged,
            base_ts + 8_000,
            json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "reject"}),
        ),
    ];

    let (_, n_ins, a_ins, dup, _, _) = vault.ingest_turns_batch_atomic(batch.clone()).unwrap();
    assert_eq!(n_ins, 5);
    assert_eq!(
        a_ins, 6,
        "expected 4 sequential replies_to + 1 prefers + 1 rejects"
    );
    assert_eq!(dup, 0);

    let nodes = vault.list_nodes().unwrap();
    let find_id = |needle: &str| {
        nodes
            .iter()
            .find(|n| n.content == needle)
            .map(|n| n.id.clone())
            .expect("node present")
    };
    let asst_end_id = find_id(proposal_endorse);
    let user_end_id = find_id("yes, proceed");
    let asst_rej_id = find_id(proposal_reject);
    let user_rej_id = find_id("drop it");

    let pref_arrows: Vec<_> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.role == ArrowRole::Preference)
        .collect();
    assert_eq!(pref_arrows.len(), 2, "pref_arrows={pref_arrows:?}");

    let endorse_arrow = pref_arrows
        .iter()
        .find(|a| a.source_id == user_end_id && a.target_id == asst_end_id)
        .expect("prefers arrow present");
    assert_eq!(endorse_arrow.arrow_type, ArrowType::Prefers);
    assert_eq!(endorse_arrow.status, ArrowStatus::Canon);
    assert_eq!(endorse_arrow.author_pubkey, root_pk);
    assert!(verify_arrow_signature(endorse_arrow));
    let e_meta: Value = serde_json::from_str(&endorse_arrow.meta_json).unwrap();
    assert_eq!(
        e_meta.get("rationale").and_then(Value::as_str),
        Some("human micro-endorse: yes, proceed")
    );
    assert_eq!(
        e_meta.get("micro_stance").and_then(Value::as_str),
        Some("endorse")
    );
    assert_eq!(
        e_meta.get("trigger_text").and_then(Value::as_str),
        Some("yes, proceed")
    );

    let reject_arrow = pref_arrows
        .iter()
        .find(|a| a.source_id == user_rej_id && a.target_id == asst_rej_id)
        .expect("rejects arrow present");
    assert_eq!(reject_arrow.arrow_type, ArrowType::Rejects);
    assert_eq!(reject_arrow.status, ArrowStatus::Canon);
    assert_eq!(reject_arrow.author_pubkey, root_pk);
    assert!(verify_arrow_signature(reject_arrow));
    let r_meta: Value = serde_json::from_str(&reject_arrow.meta_json).unwrap();
    assert_eq!(
        r_meta.get("rationale").and_then(Value::as_str),
        Some("human micro-reject: drop it")
    );
    assert_eq!(
        r_meta.get("micro_stance").and_then(Value::as_str),
        Some("reject")
    );
    assert_eq!(
        r_meta.get("trigger_text").and_then(Value::as_str),
        Some("drop it")
    );

    // 2. Strict idempotency on re-ingest.
    let (_, n_rep, a_rep, dup_rep, _, _) = vault.ingest_turns_batch_atomic(batch).unwrap();
    assert_eq!(n_rep, 0);
    assert_eq!(a_rep, 0);
    assert!(dup_rep >= 5);
    assert_eq!(
        vault
            .list_arrows()
            .unwrap()
            .into_iter()
            .filter(|a| a.role == ArrowRole::Preference)
            .count(),
        2
    );

    // 3. NEVER mint a prefers/rejects arrow onto another `TurnUser`!
    let (_, u_only_n, u_only_a, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_user_turn(
                &root_pk,
                "s-user-only",
                1,
                "antigravity:/tmp/t2",
                "First user prompt with no intervening assistant proposal.",
                Visibility::Staged,
                base_ts + 20_000,
                json!({"ui_state": "canon", "prompt_signal": "substantive"}),
            ),
            make_user_turn(
                &root_pk,
                "s-user-only",
                2,
                "antigravity:/tmp/t2",
                "proceed",
                Visibility::Staged,
                base_ts + 22_000,
                json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "endorse"}),
            ),
        ])
        .unwrap();
    assert_eq!(u_only_n, 2);
    assert_eq!(
        u_only_a, 1,
        "only causal.replies_to should be minted between TurnUsers, never preference.prefers"
    );
    assert_eq!(
        vault
            .list_arrows()
            .unwrap()
            .into_iter()
            .filter(|a| a.role == ArrowRole::Preference)
            .count(),
        2
    );

    // 4. Live single-turn hook fallback: assistant ingested in prior call within 15 min -> mints,
    //    whereas assistant >15 min old -> does NOT mint.
    let live_proposal = "Proposal for live single-turn hook: persist assistant proposal first so a subsequent micro-turn hook attaches a human preference edge.";
    let (r_asst_live, _, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_assistant_turn(
            &bot_pk,
            "s-live-ok",
            1,
            "antigravity",
            live_proposal,
            Visibility::Staged,
            base_ts + 50_000,
            json!({"ui_state": "canon"}),
        )])
        .unwrap();
    let live_asst_id = r_asst_live[0].clone();
    let (r_user_live, _, live_a_ins, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_user_turn(
            &root_pk,
            "s-live-ok",
            2,
            "antigravity",
            "lgtm",
            Visibility::Staged,
            base_ts + 50_000 + 2 * 60 * 1_000,
            json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "endorse"}),
        )])
        .unwrap();
    assert_eq!(live_a_ins, 1);
    assert!(vault.list_arrows().unwrap().iter().any(|a| {
        a.source_id == r_user_live[0]
            && a.target_id == live_asst_id
            && a.role == ArrowRole::Preference
            && a.arrow_type == ArrowType::Prefers
            && a.status == ArrowStatus::Canon
    }));

    // Stale (>15 min) assistant in separate session must NOT match live fallback.
    vault
        .ingest_turns_batch_atomic(vec![make_assistant_turn(
            &bot_pk,
            "s-live-stale",
            1,
            "antigravity",
            "An old assistant proposal from twenty minutes earlier that should not be bound by the fifteen-minute live hook window.",
            Visibility::Staged,
            base_ts,
            json!({"ui_state": "canon"}),
        )])
        .unwrap();
    let (_, _, stale_a_ins, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_user_turn(
            &root_pk,
            "s-live-stale",
            2,
            "antigravity",
            "yes",
            Visibility::Staged,
            base_ts + 20 * 60 * 1_000,
            json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "endorse"}),
        )])
        .unwrap();
    assert_eq!(stale_a_ins, 0);

    // 5. Retroactive backfill matching an ALREADY-INGESTED `TurnUser` by exact JCS ID AND another
    //    by fuzzy hook-vs-backfill dedup: links `replies_to` (DAG, no cycle) + `prefers`/`rejects`
    //    and non-destructively preserves existing `local_meta_json` keys!
    let pre_u0 = make_user_turn(
        &root_pk,
        "s-retro",
        1,
        "antigravity:/tmp/retro",
        "Initial human prompt captured before assistant turns were enabled.",
        Visibility::Staged,
        base_ts + 100_000,
        json!({"ui_state": "canon", "prompt_signal": "substantive"}),
    );
    let pre_u1 = make_user_turn(
        &root_pk,
        "s-retro",
        3,
        "antigravity:/tmp/retro",
        "option 1",
        Visibility::Staged,
        base_ts + 106_000,
        json!({
            "ui_state": "canon",
            "prompt_signal": "micro",
            "custom_preserved_key": "keep-exact",
        }),
    );
    let pre_u2_hook = make_user_turn(
        &root_pk,
        "s-retro",
        0,
        "antigravity",
        "skip it",
        Visibility::Staged,
        base_ts + 112_500,
        json!({
            "ui_state": "canon",
            "prompt_signal": "micro",
            "custom_fuzzy_key": "keep-fuzzy",
        }),
    );
    let (_, pre_n, pre_a, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![pre_u0.clone(), pre_u1.clone(), pre_u2_hook])
        .unwrap();
    assert_eq!(pre_n, 3);
    assert_eq!(pre_a, 2);

    let pre_u1_node = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .find(|n| n.content == "option 1")
        .unwrap();
    let pre_u2_node = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .find(|n| n.content == "skip it")
        .unwrap();

    let retro_asst_1 = make_assistant_turn(
        &bot_pk,
        "s-retro",
        2,
        "antigravity:/tmp/retro",
        "Option 1: emit human-signed canon preference arrows linking micro-endorsements to the immediately preceding assistant proposal.",
        Visibility::Staged,
        base_ts + 103_000,
        json!({"ui_state": "canon"}),
    );
    let retro_u1_with_stance = make_user_turn(
        &root_pk,
        "s-retro",
        3,
        "antigravity:/tmp/retro",
        "option 1",
        Visibility::Staged,
        base_ts + 106_000,
        json!({
            "ui_state": "canon",
            "prompt_signal": "micro",
            "micro_stance": "endorse",
        }),
    );
    let retro_asst_2 = make_assistant_turn(
        &bot_pk,
        "s-retro",
        4,
        "antigravity:/tmp/retro",
        "Option 2: rewrite existing node meta_json columns in place during transcript backfill runs.",
        Visibility::Staged,
        base_ts + 109_000,
        json!({"ui_state": "canon"}),
    );
    let retro_u2_backfill = make_user_turn(
        &root_pk,
        "s-retro",
        5,
        "antigravity:/tmp/retro",
        "skip it",
        Visibility::Staged,
        base_ts + 112_000,
        json!({
            "ui_state": "canon",
            "prompt_signal": "micro",
            "micro_stance": "reject",
        }),
    );

    let retro_batch = vec![
        pre_u0,
        retro_asst_1,
        retro_u1_with_stance,
        retro_asst_2,
        retro_u2_backfill,
    ];
    let (_, retro_n, retro_a, _, _, _) = vault
        .ingest_turns_batch_atomic(retro_batch.clone())
        .unwrap();
    assert_eq!(retro_n, 2, "only the 2 new TurnAssistant nodes inserted");
    assert_eq!(
        retro_a, 6,
        "expected 2 assistant replies_to + 2 user->assistant replies_to + 1 prefers + 1 rejects"
    );

    // Exact-ID matched `pre_u1` preserved its immutable node ID/signature and merged `micro_stance`.
    let updated_u1 = vault.node(&pre_u1_node.id).unwrap().unwrap();
    assert!(verify_node_signature(&updated_u1));
    let u1_lm: Value = serde_json::from_str(&updated_u1.local_meta_json).unwrap();
    assert_eq!(
        u1_lm.get("micro_stance").and_then(Value::as_str),
        Some("endorse")
    );
    assert_eq!(
        u1_lm.get("custom_preserved_key").and_then(Value::as_str),
        Some("keep-exact")
    );

    // Fuzzy-matched `pre_u2` preserved its custom key AND merged `micro_stance: "reject"`.
    let updated_u2 = vault.node(&pre_u2_node.id).unwrap().unwrap();
    assert!(verify_node_signature(&updated_u2));
    let u2_lm: Value = serde_json::from_str(&updated_u2.local_meta_json).unwrap();
    assert_eq!(
        u2_lm.get("micro_stance").and_then(Value::as_str),
        Some("reject")
    );
    assert_eq!(
        u2_lm.get("custom_fuzzy_key").and_then(Value::as_str),
        Some("keep-fuzzy")
    );
    assert_eq!(
        u2_lm.get("resolved_turn_index").and_then(Value::as_i64),
        Some(5)
    );

    let all_nodes = vault.list_nodes().unwrap();
    let asst1_id = all_nodes
        .iter()
        .find(|n| n.content.starts_with("Option 1: emit human-signed"))
        .unwrap()
        .id
        .clone();
    let asst2_id = all_nodes
        .iter()
        .find(|n| n.content.starts_with("Option 2: rewrite existing"))
        .unwrap()
        .id
        .clone();
    let all_arrows = vault.list_arrows().unwrap();
    assert!(all_arrows.iter().any(|a| {
        a.source_id == pre_u1_node.id
            && a.target_id == asst1_id
            && a.role == ArrowRole::Causal
            && a.arrow_type == ArrowType::RepliesTo
    }));
    assert!(all_arrows.iter().any(|a| {
        a.source_id == pre_u1_node.id
            && a.target_id == asst1_id
            && a.role == ArrowRole::Preference
            && a.arrow_type == ArrowType::Prefers
            && a.status == ArrowStatus::Canon
    }));
    assert!(all_arrows.iter().any(|a| {
        a.source_id == pre_u2_node.id
            && a.target_id == asst2_id
            && a.role == ArrowRole::Causal
            && a.arrow_type == ArrowType::RepliesTo
    }));
    assert!(all_arrows.iter().any(|a| {
        a.source_id == pre_u2_node.id
            && a.target_id == asst2_id
            && a.role == ArrowRole::Preference
            && a.arrow_type == ArrowType::Rejects
            && a.status == ArrowStatus::Canon
    }));

    // Re-running the retroactive backfill is strictly idempotent.
    let (_, rep_n, rep_a, _, _, _) = vault.ingest_turns_batch_atomic(retro_batch).unwrap();
    assert_eq!(rep_n, 0);
    assert_eq!(rep_a, 0);

    vault.close().unwrap();
}

#[test]
fn taste_profile_isolates_bot_authored_endorsed_turn_assistant() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot_pk = vault
        .ensure_derived_actor(AuthorRole::Bot, "assistant:model")
        .unwrap()
        .pubkey;
    let base_ts = 1_766_910_000_000i64;

    let user_prose = make_user_turn(
        &root_pk,
        "s-taste",
        1,
        "antigravity:/tmp/taste",
        "Keep prose crisp, direct, and grounded in concrete empirical evidence.",
        Visibility::Public,
        base_ts,
        json!({"ui_state": "canon", "prompt_signal": "substantive"}),
    );
    let user_endorse = make_user_turn(
        &root_pk,
        "s-taste",
        3,
        "antigravity:/tmp/taste",
        "yes, proceed",
        Visibility::Public,
        base_ts + 4_000,
        json!({"ui_state": "canon", "prompt_signal": "micro"}),
    );

    // 1. Baseline taste snapshot from all human turns BEFORE the bot TurnAssistant + preference
    //    arrow are introduced (keeping the human corpus identical before and after).
    vault
        .ingest_turns_batch_atomic(vec![user_prose.clone(), user_endorse])
        .unwrap();

    let baseline = vault
        .reanalyze_taste(ReanalyzeTasteRequest {
            scope: Some("global".into()),
            scope_ref: None,
            manual: true,
        })
        .unwrap();
    assert!(baseline.analyzed);
    let baseline_watermark = baseline
        .snapshot
        .as_ref()
        .expect("baseline taste snapshot")
        .corpus_watermark
        .clone();

    // 2. Retroactively backfill a bot-authored `TurnAssistant` proposal endorsed by the already-
    //    ingested human micro-turn `"yes, proceed"`, minting a human-signed `preference.prefers`
    //    arrow without adding any new human prose nodes.
    let bot_sentinel = "quasar-kaleidoscope-bot-only-phrase";
    let assistant_text = format!(
        "We should introduce {bot_sentinel} across the verification harness and keep every preference arrow cryptographically signed by the human root key."
    );
    let (_, retro_n, retro_a, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            user_prose,
            make_assistant_turn(
                &bot_pk,
                "s-taste",
                2,
                "antigravity:/tmp/taste",
                &assistant_text,
                Visibility::Public,
                base_ts + 2_000,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-taste",
                3,
                "antigravity:/tmp/taste",
                "yes, proceed",
                Visibility::Public,
                base_ts + 4_000,
                json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "endorse"}),
            ),
        ])
        .unwrap();
    assert_eq!(
        retro_n, 1,
        "only the bot TurnAssistant should be newly inserted"
    );
    assert_eq!(
        retro_a, 3,
        "expected assistant replies_to + user->assistant replies_to + human-signed prefers"
    );

    let asst_node = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .find(|n| n.kind == NodeKind::TurnAssistant)
        .expect("TurnAssistant ingested");
    assert_eq!(asst_node.author_role, AuthorRole::Bot);
    assert!(vault.list_arrows().unwrap().iter().any(|a| {
        a.target_id == asst_node.id
            && a.role == ArrowRole::Preference
            && a.arrow_type == ArrowType::Prefers
            && a.status == ArrowStatus::Canon
    }));

    // 3. Reanalyzing taste must observe the exact same human-only corpus watermark (`analyzed == false`)
    //    and never leak any TurnAssistant words or node ID into the Author Taste Profile.
    let after = vault
        .reanalyze_taste(ReanalyzeTasteRequest {
            scope: Some("global".into()),
            scope_ref: None,
            manual: true,
        })
        .unwrap();
    assert!(
        !after.analyzed,
        "endorsing a Bot TurnAssistant must not alter the human taste corpus watermark"
    );
    assert_eq!(
        after
            .snapshot
            .as_ref()
            .expect("taste snapshot")
            .corpus_watermark,
        baseline_watermark
    );

    let taste = vault.get_taste_profile().unwrap();
    assert!(taste.available);
    let after_json = serde_json::to_string(&after).unwrap();
    let taste_json = serde_json::to_string(&taste).unwrap();
    assert!(
        !after_json.contains(bot_sentinel)
            && !taste_json.contains(bot_sentinel)
            && !taste_json.contains(&asst_node.id),
        "endorsed TurnAssistant words must never enter Author Taste Profile: {taste_json}"
    );

    vault.close().unwrap();
}

#[test]
fn fail_closed_privacy_for_otr_shredded_and_vault_only_micro_turns() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot_pk = vault
        .ensure_derived_actor(AuthorRole::Bot, "assistant:claude")
        .unwrap()
        .pubkey;
    let base_ts = 1_766_920_000_000i64;
    let proposal = "Substantive assistant proposal outlining two privacy-preserving indexing architectures for local graph search.";

    // 1. `off_the_record` micro-turn NEVER mints `prefers`/`rejects`.
    vault
        .ingest_turns_batch_atomic(vec![
            make_assistant_turn(
                &bot_pk,
                "s-otr",
                1,
                "antigravity:/tmp/otr",
                proposal,
                Visibility::Staged,
                base_ts,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-otr",
                2,
                "antigravity:/tmp/otr",
                "yes, proceed",
                Visibility::Staged,
                base_ts + 2_000,
                json!({
                    "ui_state": "canon",
                    "prompt_signal": "micro",
                    "micro_stance": "endorse",
                    "off_the_record": true,
                }),
            ),
        ])
        .unwrap();

    // 2. `shredded` micro-turn NEVER mints `prefers`/`rejects`.
    vault
        .ingest_turns_batch_atomic(vec![
            make_assistant_turn(
                &bot_pk,
                "s-shred",
                1,
                "antigravity:/tmp/shred",
                proposal,
                Visibility::Staged,
                base_ts + 10_000,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-shred",
                2,
                "antigravity:/tmp/shred",
                "drop it",
                Visibility::Staged,
                base_ts + 12_000,
                json!({
                    "ui_state": "canon",
                    "prompt_signal": "micro",
                    "micro_stance": "reject",
                    "shredded": true,
                }),
            ),
        ])
        .unwrap();

    // 3. `Staged` micro-turn replying to an `off_the_record` `TurnAssistant` NEVER mints `prefers`.
    let (r_otr_asst, _, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_assistant_turn(
            &bot_pk,
            "s-asst-otr",
            1,
            "antigravity:/tmp/asst-otr",
            proposal,
            Visibility::Staged,
            base_ts + 20_000,
            json!({"ui_state": "canon"}),
        )])
        .unwrap();
    vault
        .set_off_the_record(SetOffTheRecordRequest {
            doc_id: r_otr_asst[0].clone(),
            enabled: true,
        })
        .unwrap();
    vault
        .ingest_turns_batch_atomic(vec![make_user_turn(
            &root_pk,
            "s-asst-otr",
            2,
            "antigravity:/tmp/asst-otr",
            "yes",
            Visibility::Staged,
            base_ts + 22_000,
            json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "endorse"}),
        )])
        .unwrap();

    // 4. Cross-visibility (`VaultOnly` <-> `Staged`) NEVER mints cross-partition preference arrows.
    vault
        .ingest_turns_batch_atomic(vec![
            make_assistant_turn(
                &bot_pk,
                "s-vis-cross-a",
                1,
                "antigravity:/tmp/va",
                proposal,
                Visibility::VaultOnly,
                base_ts + 30_000,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-vis-cross-a",
                2,
                "antigravity:/tmp/va",
                "yes, proceed",
                Visibility::Staged,
                base_ts + 32_000,
                json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "endorse"}),
            ),
            make_assistant_turn(
                &bot_pk,
                "s-vis-cross-b",
                1,
                "antigravity:/tmp/vb",
                proposal,
                Visibility::Staged,
                base_ts + 40_000,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-vis-cross-b",
                2,
                "antigravity:/tmp/vb",
                "drop it",
                Visibility::VaultOnly,
                base_ts + 42_000,
                json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "reject"}),
            ),
        ])
        .unwrap();

    assert!(
        vault
            .list_arrows()
            .unwrap()
            .into_iter()
            .all(|a| a.role != ArrowRole::Preference),
        "OTR, shredded, and cross-visibility micro-turns must mint zero preference arrows"
    );

    // 5. Same-partition `VaultOnly` -> `VaultOnly` stays strictly inside `VaultOnly`.
    vault
        .ingest_turns_batch_atomic(vec![
            make_assistant_turn(
                &bot_pk,
                "s-vis-vo-only",
                1,
                "antigravity:/tmp/vo",
                proposal,
                Visibility::VaultOnly,
                base_ts + 50_000,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-vis-vo-only",
                2,
                "antigravity:/tmp/vo",
                "yes, proceed",
                Visibility::VaultOnly,
                base_ts + 52_000,
                json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "endorse"}),
            ),
        ])
        .unwrap();

    let pref_arrows: Vec<_> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.role == ArrowRole::Preference)
        .collect();
    assert_eq!(pref_arrows.len(), 1);
    assert_eq!(
        vault
            .effective_visibility(&pref_arrows[0].source_id)
            .unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_eq!(
        vault
            .effective_visibility(&pref_arrows[0].target_id)
            .unwrap(),
        Some(Visibility::VaultOnly)
    );

    vault.close().unwrap();
}

#[test]
fn densify_graph_includes_stance_anchored_turn_assistant_and_excludes_unendorsed() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot_pk = vault
        .ensure_derived_actor(AuthorRole::Bot, "assistant:claude")
        .unwrap()
        .pubkey;
    let base_ts = 1_766_930_000_000i64;
    let e0 = unit_axis(0);
    let e1 = unit_axis(1);

    // Endorsed `TurnAssistant` (`sess:s-alpha`, axis `e0`) via `ingest_turns_batch_atomic`.
    let endorsed_text = "I propose anchoring epistemic architecture decisions through human-signed canon preference arrows so concise approvals retain exact provenance.";
    vault
        .ingest_turns_batch_atomic(vec![
            make_assistant_turn(
                &bot_pk,
                "s-alpha",
                1,
                "antigravity:/tmp/d1",
                endorsed_text,
                Visibility::Staged,
                base_ts + 1_000,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-alpha",
                2,
                "antigravity:/tmp/d1",
                "yes, proceed",
                Visibility::Staged,
                base_ts + 2_000,
                json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "endorse"}),
            ),
        ])
        .unwrap();

    // Rejected `TurnAssistant` (`sess:s-alpha`, axis `e1`) via `ingest_turns_batch_atomic`.
    let rejected_text = "Alternative rejected architecture: bypass deterministic classifiers and run unconstrained online clustering over every unverified model completion.";
    vault
        .ingest_turns_batch_atomic(vec![
            make_assistant_turn(
                &bot_pk,
                "s-alpha",
                3,
                "antigravity:/tmp/d1",
                rejected_text,
                Visibility::Staged,
                base_ts + 3_000,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-alpha",
                4,
                "antigravity:/tmp/d1",
                "drop it",
                Visibility::Staged,
                base_ts + 4_000,
                json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "reject"}),
            ),
        ])
        .unwrap();

    // Clean `#meme` hub on axis `e0` (inserted after batch ingest so Pass 3 creates `tagged_with`).
    vault
        .insert_node(NewNode {
            id: "meme-epistemic".into(),
            kind: NodeKind::Meme,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "structural epistemology".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: base_ts,
        })
        .unwrap();
    vault
        .upsert_semantic_embedding("meme-epistemic", &e0, TEST_EMBED_MODEL)
        .unwrap();

    // Unendorsed `TurnAssistant` (`sess:s-unendorsed`, axis `e0`) — MUST stay excluded!
    vault
        .insert_node(NewNode {
            id: "asst-unendorsed".into(),
            kind: NodeKind::TurnAssistant,
            author_pubkey: bot_pk.clone(),
            parent_id: None,
            span: None,
            content: "Unendorsed assistant chatter discussing epistemic architecture that was never approved or rejected by the human author.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(json!({"session_id": "s-unendorsed"}).to_string()),
            created_at: base_ts + 5_000,
        })
        .unwrap();

    // Bot-proposed (non-canon, non-human) preference target — MUST stay excluded!
    vault
        .insert_node(NewNode {
            id: "asst-bot-proposed".into(),
            kind: NodeKind::TurnAssistant,
            author_pubkey: bot_pk.clone(),
            parent_id: None,
            span: None,
            content: "Assistant message whose only incoming preference edge is a bot-proposed edge rather than a human-signed canon stance.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(json!({"session_id": "s-bot-prop"}).to_string()),
            created_at: base_ts + 6_000,
        })
        .unwrap();
    vault
        .insert_arrow(NewArrow {
            id: String::new(),
            source_id: "asst-unendorsed".into(),
            target_id: "asst-bot-proposed".into(),
            role: ArrowRole::Preference,
            arrow_type: ArrowType::Prefers,
            author_pubkey: bot_pk,
            status: ArrowStatus::Proposed,
            rationale: Some("bot self-preference must not qualify".into()),
            meta_json: None,
            valid_from: base_ts + 6_000,
            valid_until: None,
            created_at: base_ts + 6_000,
        })
        .unwrap();

    // Same-session `TurnUser` in `s-alpha` (`e0`) -> MUST NOT mutual-kNN bridge to `asst-endorsed`.
    vault
        .insert_node(NewNode {
            id: "user-same-alpha".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Let us double-check our epistemic architecture invariants inside the same alpha session thread.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(json!({"session_id": "s-alpha"}).to_string()),
            created_at: base_ts + 7_000,
        })
        .unwrap();

    // Cross-session `TurnUser` in `s-beta` (`e0`) -> SHOULD bridge to `asst-endorsed`.
    vault
        .insert_node(NewNode {
            id: "user-cross-beta".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Revisiting epistemic architecture in a fresh beta session one day later to compare tradeoffs.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(json!({"session_id": "s-beta"}).to_string()),
            created_at: base_ts + 86_400_000,
        })
        .unwrap();

    // Cross-session `TurnUser` in `s-gamma` (`e1`) -> SHOULD bridge to `asst-rejected`.
    vault
        .insert_node(NewNode {
            id: "user-cross-gamma".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk,
            parent_id: None,
            span: None,
            content: "Evaluating why unconstrained online clustering over raw completions fails determinism guarantees in gamma.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(json!({"session_id": "s-gamma"}).to_string()),
            created_at: base_ts + 90_000_000,
        })
        .unwrap();

    let all_nodes = vault.list_nodes().unwrap();
    let endorsed_id = all_nodes
        .iter()
        .find(|n| n.content == endorsed_text)
        .unwrap()
        .id
        .clone();
    let rejected_id = all_nodes
        .iter()
        .find(|n| n.content == rejected_text)
        .unwrap()
        .id
        .clone();

    for id in [
        endorsed_id.as_str(),
        "asst-unendorsed",
        "asst-bot-proposed",
        "user-same-alpha",
        "user-cross-beta",
    ] {
        vault
            .upsert_semantic_embedding(id, &e0, TEST_EMBED_MODEL)
            .unwrap();
    }
    for id in [rejected_id.as_str(), "user-cross-gamma"] {
        vault
            .upsert_semantic_embedding(id, &e1, TEST_EMBED_MODEL)
            .unwrap();
    }

    assert!(
        vault
            .list_arrows()
            .unwrap()
            .into_iter()
            .all(|a| a.arrow_type != ArrowType::TaggedWith),
        "no tagged_with arrows should exist before Pass 3"
    );

    let out = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: true,
            prune_wrappers: false,
            dry_run: false,
            meme_sim_threshold: Some(DEFAULT_MEME_SIM_THRESHOLD),
            knn_sim_threshold: Some(DEFAULT_KNN_SIM_THRESHOLD),
            max_memes_per_node: Some(2),
            max_knn_per_anchor: Some(2),
            limit: None,
        })
        .unwrap();
    assert_eq!(
        out.active_embedding_space.as_deref(),
        Some(TEST_EMBED_MODEL)
    );
    assert!(
        out.semantic_meme_arrows >= 1,
        "Pass 3 must emit semantic meme arrows for stance-anchored TurnAssistant"
    );

    let arrows = vault.list_arrows().unwrap();
    let tagged_sources: BTreeSet<String> = arrows
        .iter()
        .filter(|a| a.arrow_type == ArrowType::TaggedWith && a.target_id == "meme-epistemic")
        .map(|a| a.source_id.clone())
        .collect();
    assert!(
        tagged_sources.contains(&endorsed_id),
        "endorsed TurnAssistant must link to matching #meme in Pass 3: {tagged_sources:?}"
    );
    assert!(
        !tagged_sources.contains("asst-unendorsed")
            && !tagged_sources.contains("asst-bot-proposed"),
        "unendorsed / bot-proposed TurnAssistant must stay excluded from Pass 3: {tagged_sources:?}"
    );

    let bridge_pairs: BTreeSet<(String, String)> = arrows
        .iter()
        .filter(|a| a.arrow_type.as_str() == PRED_SEMANTIC_BRIDGE)
        .map(|a| {
            if a.source_id <= a.target_id {
                (a.source_id.clone(), a.target_id.clone())
            } else {
                (a.target_id.clone(), a.source_id.clone())
            }
        })
        .collect();
    let norm_pair = |x: &str, y: &str| {
        if x <= y {
            (x.to_owned(), y.to_owned())
        } else {
            (y.to_owned(), x.to_owned())
        }
    };
    assert!(
        bridge_pairs.contains(&norm_pair(&endorsed_id, "user-cross-beta")),
        "endorsed TurnAssistant must bridge cross-session in Pass 4: {bridge_pairs:?}"
    );
    assert!(
        bridge_pairs.contains(&norm_pair(&rejected_id, "user-cross-gamma")),
        "rejected TurnAssistant must bridge cross-session in Pass 4: {bridge_pairs:?}"
    );
    assert!(
        !bridge_pairs.contains(&norm_pair(&endorsed_id, "user-same-alpha")),
        "stance-anchored TurnAssistant shares sess:<session_id> scope and must not bridge intra-session"
    );
    assert!(
        !arrows.iter().any(|a| {
            a.arrow_type.as_str() == PRED_SEMANTIC_BRIDGE
                && (a.source_id == "asst-unendorsed"
                    || a.target_id == "asst-unendorsed"
                    || a.source_id == "asst-bot-proposed"
                    || a.target_id == "asst-bot-proposed")
        }),
        "unendorsed and bot-proposed TurnAssistant nodes must never enter Pass 4 bridges"
    );

    // Re-running densify_graph is strictly idempotent.
    let rerun = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: true,
            prune_wrappers: false,
            dry_run: false,
            meme_sim_threshold: Some(DEFAULT_MEME_SIM_THRESHOLD),
            knn_sim_threshold: Some(DEFAULT_KNN_SIM_THRESHOLD),
            max_memes_per_node: Some(2),
            max_knn_per_anchor: Some(2),
            limit: None,
        })
        .unwrap();
    assert_eq!(rerun.semantic_meme_arrows, 0);
    assert_eq!(rerun.mutual_knn_arrows, 0);

    vault.close().unwrap();
}

#[test]
fn pruned_and_tombstoned_micro_turns_do_not_mutate_link_or_admit_assistant() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot_pk = vault
        .ensure_derived_actor(AuthorRole::Bot, "assistant:claude")
        .unwrap()
        .pubkey;
    let base_ts = 1_766_940_000_000i64;
    let e0 = unit_axis(0);

    // 1. Pre-ingest turns where `u1_ui` is subsequently pruned via `local_meta_json.ui_state = "pruned"`.
    let u0_ui = make_user_turn(
        &root_pk,
        "s-retro-ui-pruned",
        1,
        "antigravity:/tmp/ui-pruned",
        "Initial human prompt before pruning the micro-turn via ui_state.",
        Visibility::Staged,
        base_ts,
        json!({"ui_state": "canon", "prompt_signal": "substantive"}),
    );
    let u1_ui = make_user_turn(
        &root_pk,
        "s-retro-ui-pruned",
        3,
        "antigravity:/tmp/ui-pruned",
        "yes, proceed",
        Visibility::Staged,
        base_ts + 6_000,
        json!({
            "ui_state": "canon",
            "prompt_signal": "micro",
            "custom_ui_key": "keep-ui-pruned",
        }),
    );
    vault
        .ingest_turns_batch_atomic(vec![u0_ui.clone(), u1_ui])
        .unwrap();

    let u1_ui_id = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .find(|n| n.content == "yes, proceed")
        .expect("u1_ui present")
        .id;
    vault
        .update_local_meta(&u1_ui_id, json!({"ui_state": "pruned"}))
        .unwrap();
    let u1_ui_before_lm = vault.node(&u1_ui_id).unwrap().unwrap().local_meta_json;

    let asst_ui_text = "Substantive proposal for ui_state pruned regression: do not admit this assistant turn when the endorsing micro-turn was already pruned.";
    let u2_ui_after_text =
        "Follow-up turn after pruned micro-turn that must never chain onto the pruned node.";
    vault
        .ingest_turns_batch_atomic(vec![
            u0_ui,
            make_assistant_turn(
                &bot_pk,
                "s-retro-ui-pruned",
                2,
                "antigravity:/tmp/ui-pruned",
                asst_ui_text,
                Visibility::Staged,
                base_ts + 3_000,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-retro-ui-pruned",
                3,
                "antigravity:/tmp/ui-pruned",
                "yes, proceed",
                Visibility::Staged,
                base_ts + 6_000,
                json!({
                    "ui_state": "canon",
                    "prompt_signal": "micro",
                    "micro_stance": "endorse",
                }),
            ),
            make_user_turn(
                &root_pk,
                "s-retro-ui-pruned",
                4,
                "antigravity:/tmp/ui-pruned",
                u2_ui_after_text,
                Visibility::Staged,
                base_ts + 9_000,
                json!({"ui_state": "canon", "prompt_signal": "substantive"}),
            ),
        ])
        .unwrap();

    let u1_ui_after_lm = vault.node(&u1_ui_id).unwrap().unwrap().local_meta_json;
    assert_eq!(
        u1_ui_after_lm, u1_ui_before_lm,
        "pruned TurnUser matched on retroactive backfill must not mutate local_meta_json"
    );
    let nodes_after_ui = vault.list_nodes().unwrap();
    let asst_ui_id = nodes_after_ui
        .iter()
        .find(|n| n.content == asst_ui_text)
        .expect("asst_ui inserted")
        .id
        .clone();
    let u2_ui_after_id = nodes_after_ui
        .iter()
        .find(|n| n.content == u2_ui_after_text)
        .expect("u2_ui_after inserted")
        .id
        .clone();

    let arrows_after_ui = vault.list_arrows().unwrap();
    assert!(
        arrows_after_ui
            .iter()
            .all(|a| a.role != ArrowRole::Preference),
        "pruned TurnUser must never mint preference arrows: {arrows_after_ui:?}"
    );
    assert!(
        !arrows_after_ui.iter().any(|a| {
            a.source_id == u1_ui_id
                && a.target_id == asst_ui_id
                && a.role == ArrowRole::Causal
                && a.arrow_type == ArrowType::RepliesTo
        }),
        "pruned TurnUser must never mint a new replies_to edge onto TurnAssistant"
    );
    assert!(
        arrows_after_ui.iter().any(|a| {
            a.source_id == u2_ui_after_id
                && a.target_id == asst_ui_id
                && a.role == ArrowRole::Causal
                && a.arrow_type == ArrowType::RepliesTo
        }) && !arrows_after_ui.iter().any(|a| {
            a.source_id == u2_ui_after_id
                && a.target_id == u1_ui_id
                && a.role == ArrowRole::Causal
                && a.arrow_type == ArrowType::RepliesTo
        }),
        "pruned TurnUser must not hijack session_tails from subsequent turns"
    );

    // 2. Pre-ingest turns where `t1` is tombstoned via a human-authored pruned `causal.replies_to`
    //    arrow (without changing `ui_state`).
    let t0 = make_user_turn(
        &root_pk,
        "s-retro-tombstone",
        1,
        "antigravity:/tmp/tomb",
        "Initial human prompt before tombstoning the micro-turn via causal.replies_to.",
        Visibility::Staged,
        base_ts + 20_000,
        json!({"ui_state": "canon", "prompt_signal": "substantive"}),
    );
    let t1 = make_user_turn(
        &root_pk,
        "s-retro-tombstone",
        3,
        "antigravity:/tmp/tomb",
        "drop it",
        Visibility::Staged,
        base_ts + 26_000,
        json!({
            "ui_state": "canon",
            "prompt_signal": "micro",
            "custom_tomb_key": "keep-tomb",
        }),
    );
    vault
        .ingest_turns_batch_atomic(vec![t0.clone(), t1])
        .unwrap();

    let nodes_tomb = vault.list_nodes().unwrap();
    let t0_id = nodes_tomb
        .iter()
        .find(|n| {
            n.content
                .starts_with("Initial human prompt before tombstoning")
        })
        .expect("t0 present")
        .id
        .clone();
    let t1_id = nodes_tomb
        .iter()
        .find(|n| n.content == "drop it")
        .expect("t1 present")
        .id
        .clone();
    vault
        .insert_arrow(NewArrow {
            id: "a-t1-pruned-tombstone".into(),
            source_id: t1_id.clone(),
            target_id: t0_id,
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            author_pubkey: root_pk.clone(),
            status: ArrowStatus::Pruned,
            rationale: Some("human pruned reply branch".into()),
            meta_json: None,
            valid_from: base_ts + 26_000,
            valid_until: None,
            created_at: base_ts + 26_000,
        })
        .unwrap();
    let t1_before_lm = vault.node(&t1_id).unwrap().unwrap().local_meta_json;

    let asst_tomb_text = "Substantive proposal for tombstone regression: do not admit this assistant turn when the rejecting micro-turn has a pruned replies_to tombstone.";
    let t2_after_text =
        "Follow-up turn after tombstoned micro-turn that must never chain onto the tombstoned node.";
    vault
        .ingest_turns_batch_atomic(vec![
            t0,
            make_assistant_turn(
                &bot_pk,
                "s-retro-tombstone",
                2,
                "antigravity:/tmp/tomb",
                asst_tomb_text,
                Visibility::Staged,
                base_ts + 23_000,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-retro-tombstone",
                3,
                "antigravity:/tmp/tomb",
                "drop it",
                Visibility::Staged,
                base_ts + 26_000,
                json!({
                    "ui_state": "canon",
                    "prompt_signal": "micro",
                    "micro_stance": "reject",
                }),
            ),
            make_user_turn(
                &root_pk,
                "s-retro-tombstone",
                4,
                "antigravity:/tmp/tomb",
                t2_after_text,
                Visibility::Staged,
                base_ts + 29_000,
                json!({"ui_state": "canon", "prompt_signal": "substantive"}),
            ),
        ])
        .unwrap();

    let t1_after_lm = vault.node(&t1_id).unwrap().unwrap().local_meta_json;
    assert_eq!(
        t1_after_lm, t1_before_lm,
        "tombstoned TurnUser matched on retroactive backfill must not mutate local_meta_json"
    );
    let nodes_after_tomb = vault.list_nodes().unwrap();
    let asst_tomb_id = nodes_after_tomb
        .iter()
        .find(|n| n.content == asst_tomb_text)
        .expect("asst_tomb inserted")
        .id
        .clone();
    let t2_after_id = nodes_after_tomb
        .iter()
        .find(|n| n.content == t2_after_text)
        .expect("t2_after inserted")
        .id
        .clone();

    let arrows_after_tomb = vault.list_arrows().unwrap();
    assert!(
        arrows_after_tomb
            .iter()
            .all(|a| a.role != ArrowRole::Preference),
        "tombstoned TurnUser must never mint preference arrows: {arrows_after_tomb:?}"
    );
    assert!(
        !arrows_after_tomb.iter().any(|a| {
            a.source_id == t1_id
                && a.target_id == asst_tomb_id
                && a.role == ArrowRole::Causal
                && a.arrow_type == ArrowType::RepliesTo
        }),
        "tombstoned TurnUser must never mint a new replies_to edge onto TurnAssistant"
    );
    assert!(
        arrows_after_tomb.iter().any(|a| {
            a.source_id == t2_after_id
                && a.target_id == asst_tomb_id
                && a.role == ArrowRole::Causal
                && a.arrow_type == ArrowType::RepliesTo
        }) && !arrows_after_tomb.iter().any(|a| {
            a.source_id == t2_after_id
                && a.target_id == t1_id
                && a.role == ArrowRole::Causal
                && a.arrow_type == ArrowType::RepliesTo
        }),
        "tombstoned TurnUser must not hijack session_tails from subsequent turns"
    );

    // 3. Exact-ID match against an OTR or VaultOnly-demoted TurnUser must also not mutate
    //    `local_meta_json` or mint cross-partition preference arrows.
    let (otr_roots, _, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_user_turn(
            &root_pk,
            "s-retro-otr-guard",
            2,
            "antigravity:/tmp/otr-guard",
            "ship it",
            Visibility::Staged,
            base_ts + 42_000,
            json!({"ui_state": "canon", "prompt_signal": "micro"}),
        )])
        .unwrap();
    let otr_u_id = otr_roots[0].clone();
    vault
        .set_off_the_record(SetOffTheRecordRequest {
            doc_id: otr_u_id.clone(),
            enabled: true,
        })
        .unwrap();
    let otr_u_before_lm = vault.node(&otr_u_id).unwrap().unwrap().local_meta_json;

    let (vo_roots, _, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_user_turn(
            &root_pk,
            "s-retro-vo-guard",
            2,
            "antigravity:/tmp/vo-guard",
            "approved",
            Visibility::Staged,
            base_ts + 52_000,
            json!({"ui_state": "canon", "prompt_signal": "micro"}),
        )])
        .unwrap();
    let vo_u_id = vo_roots[0].clone();
    vault
        .set_visibility(&vo_u_id, Visibility::VaultOnly)
        .unwrap();
    let vo_u_before_lm = vault.node(&vo_u_id).unwrap().unwrap().local_meta_json;

    vault
        .ingest_turns_batch_atomic(vec![
            make_assistant_turn(
                &bot_pk,
                "s-retro-otr-guard",
                1,
                "antigravity:/tmp/otr-guard",
                "Proposal preceding an off_the_record micro-turn matched by exact JCS ID during backfill.",
                Visibility::Staged,
                base_ts + 40_000,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-retro-otr-guard",
                2,
                "antigravity:/tmp/otr-guard",
                "ship it",
                Visibility::Staged,
                base_ts + 42_000,
                json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "endorse"}),
            ),
            make_assistant_turn(
                &bot_pk,
                "s-retro-vo-guard",
                1,
                "antigravity:/tmp/vo-guard",
                "Proposal preceding a VaultOnly-demoted micro-turn matched by exact JCS ID during backfill.",
                Visibility::Staged,
                base_ts + 50_000,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-retro-vo-guard",
                2,
                "antigravity:/tmp/vo-guard",
                "approved",
                Visibility::Staged,
                base_ts + 52_000,
                json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "endorse"}),
            ),
        ])
        .unwrap();

    assert_eq!(
        vault.node(&otr_u_id).unwrap().unwrap().local_meta_json,
        otr_u_before_lm,
        "OTR TurnUser matched by exact ID must not merge micro_stance"
    );
    assert_eq!(
        vault.node(&vo_u_id).unwrap().unwrap().local_meta_json,
        vo_u_before_lm,
        "VaultOnly-demoted TurnUser matched by exact Staged backfill must not merge micro_stance"
    );
    assert!(
        vault
            .list_arrows()
            .unwrap()
            .into_iter()
            .all(|a| a.role != ArrowRole::Preference),
        "none of the pruned, tombstoned, OTR, or visibility-mismatched nodes may mint preference arrows"
    );

    // 4. `densify_graph` must NOT admit `asst_ui_id` or `asst_tomb_id`.
    vault
        .insert_node(NewNode {
            id: "meme-pruned-backfill".into(),
            kind: NodeKind::Meme,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "pruned backfill isolation".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: base_ts,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "user-cross-pruned-backfill".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk,
            parent_id: None,
            span: None,
            content: "Cross-session human prompt checking whether pruned backfill assistants stay excluded from densify.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(json!({"session_id": "s-cross-pruned"}).to_string()),
            created_at: base_ts + 86_400_000,
        })
        .unwrap();
    for id in [
        "meme-pruned-backfill",
        "user-cross-pruned-backfill",
        asst_ui_id.as_str(),
        asst_tomb_id.as_str(),
    ] {
        vault
            .upsert_semantic_embedding(id, &e0, TEST_EMBED_MODEL)
            .unwrap();
    }

    vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: true,
            prune_wrappers: false,
            dry_run: false,
            meme_sim_threshold: Some(DEFAULT_MEME_SIM_THRESHOLD),
            knn_sim_threshold: Some(DEFAULT_KNN_SIM_THRESHOLD),
            max_memes_per_node: Some(2),
            max_knn_per_anchor: Some(2),
            limit: None,
        })
        .unwrap();

    let final_arrows = vault.list_arrows().unwrap();
    for forbidden_asst in [&asst_ui_id, &asst_tomb_id] {
        assert!(
            !final_arrows.iter().any(|a| {
                (a.arrow_type == ArrowType::TaggedWith || a.arrow_type.as_str() == PRED_SEMANTIC_BRIDGE)
                    && (a.source_id == *forbidden_asst || a.target_id == *forbidden_asst)
            }),
            "TurnAssistant `{forbidden_asst}` from pruned/tombstoned backfill must stay excluded from densify_graph"
        );
    }

    vault.close().unwrap();
}

#[test]
fn densify_graph_excludes_turn_assistant_when_endorsing_user_is_pruned_or_tombstoned() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot_pk = vault
        .ensure_derived_actor(AuthorRole::Bot, "assistant:claude")
        .unwrap()
        .pubkey;
    let base_ts = 1_766_950_000_000i64;
    let e0 = unit_axis(0);

    let asst_ui_text = "Endorsed proposal whose endorsing human TurnUser will subsequently be soft-pruned via local_meta_json.ui_state.";
    let asst_tomb_text = "Rejected proposal whose rejecting human TurnUser will subsequently receive a pruned causal.replies_to tombstone.";
    let asst_live_text = "Positive control proposal whose endorsing human TurnUser remains active and unpruned for densify admission.";

    // Pair 1: initially endorsed cleanly, then endorsing user gets `ui_state = "pruned"`.
    vault
        .ingest_turns_batch_atomic(vec![
            make_assistant_turn(
                &bot_pk,
                "s-post-prune-ui",
                1,
                "antigravity:/tmp/pp-ui",
                asst_ui_text,
                Visibility::Staged,
                base_ts + 1_000,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-post-prune-ui",
                2,
                "antigravity:/tmp/pp-ui",
                "yes, proceed",
                Visibility::Staged,
                base_ts + 2_000,
                json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "endorse"}),
            ),
        ])
        .unwrap();

    // Pair 2: initially rejected cleanly, then rejecting user gets a pruned `causal.replies_to` tombstone.
    vault
        .ingest_turns_batch_atomic(vec![
            make_user_turn(
                &root_pk,
                "s-post-prune-tomb",
                1,
                "antigravity:/tmp/pp-tomb",
                "Anchor prompt before rejected proposal and subsequent reply-tombstone pruning.",
                Visibility::Staged,
                base_ts + 10_000,
                json!({"ui_state": "canon", "prompt_signal": "substantive"}),
            ),
            make_assistant_turn(
                &bot_pk,
                "s-post-prune-tomb",
                2,
                "antigravity:/tmp/pp-tomb",
                asst_tomb_text,
                Visibility::Staged,
                base_ts + 11_000,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-post-prune-tomb",
                3,
                "antigravity:/tmp/pp-tomb",
                "drop it",
                Visibility::Staged,
                base_ts + 12_000,
                json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "reject"}),
            ),
        ])
        .unwrap();

    // Pair 3: live positive control (stays unpruned).
    vault
        .ingest_turns_batch_atomic(vec![
            make_assistant_turn(
                &bot_pk,
                "s-post-prune-live",
                1,
                "antigravity:/tmp/pp-live",
                asst_live_text,
                Visibility::Staged,
                base_ts + 20_000,
                json!({"ui_state": "canon"}),
            ),
            make_user_turn(
                &root_pk,
                "s-post-prune-live",
                2,
                "antigravity:/tmp/pp-live",
                "lgtm",
                Visibility::Staged,
                base_ts + 21_000,
                json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "endorse"}),
            ),
        ])
        .unwrap();

    let all_nodes = vault.list_nodes().unwrap();
    let find_id = |needle: &str| {
        all_nodes
            .iter()
            .find(|n| n.content == needle)
            .expect("node present")
            .id
            .clone()
    };
    let asst_ui_id = find_id(asst_ui_text);
    let user_ui_id = find_id("yes, proceed");
    let anchor_tomb_id =
        find_id("Anchor prompt before rejected proposal and subsequent reply-tombstone pruning.");
    let asst_tomb_id = find_id(asst_tomb_text);
    let user_tomb_id = find_id("drop it");
    let asst_live_id = find_id(asst_live_text);

    assert_eq!(
        vault
            .list_arrows()
            .unwrap()
            .into_iter()
            .filter(|a| a.role == ArrowRole::Preference && a.status == ArrowStatus::Canon)
            .count(),
        3,
        "all 3 preference arrows should exist prior to post-endorsement pruning"
    );

    // Subsequently prune `user_ui_id` via `ui_state = "pruned"` and `user_tomb_id` via tombstone.
    vault
        .update_local_meta(&user_ui_id, json!({"ui_state": "pruned"}))
        .unwrap();
    vault
        .insert_arrow(NewArrow {
            id: "a-post-prune-tombstone".into(),
            source_id: user_tomb_id,
            target_id: anchor_tomb_id,
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            author_pubkey: root_pk.clone(),
            status: ArrowStatus::Pruned,
            rationale: Some("human pruned branch after initial rejection".into()),
            meta_json: None,
            valid_from: base_ts + 12_500,
            valid_until: None,
            created_at: base_ts + 12_500,
        })
        .unwrap();

    vault
        .insert_node(NewNode {
            id: "meme-post-prune".into(),
            kind: NodeKind::Meme,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "fail closed densify admission".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: base_ts,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "user-cross-post-prune".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk,
            parent_id: None,
            span: None,
            content: "Cross-session prompt verifying that post-pruned endorsing TurnUsers revoke TurnAssistant densify admission.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(json!({"session_id": "s-cross-post-prune"}).to_string()),
            created_at: base_ts + 86_400_000,
        })
        .unwrap();

    for id in [
        "meme-post-prune",
        "user-cross-post-prune",
        asst_ui_id.as_str(),
        asst_tomb_id.as_str(),
        asst_live_id.as_str(),
    ] {
        vault
            .upsert_semantic_embedding(id, &e0, TEST_EMBED_MODEL)
            .unwrap();
    }

    vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: true,
            prune_wrappers: false,
            dry_run: false,
            meme_sim_threshold: Some(DEFAULT_MEME_SIM_THRESHOLD),
            knn_sim_threshold: Some(DEFAULT_KNN_SIM_THRESHOLD),
            max_memes_per_node: Some(2),
            max_knn_per_anchor: Some(2),
            limit: None,
        })
        .unwrap();

    let arrows = vault.list_arrows().unwrap();
    let tagged_sources: BTreeSet<String> = arrows
        .iter()
        .filter(|a| a.arrow_type == ArrowType::TaggedWith && a.target_id == "meme-post-prune")
        .map(|a| a.source_id.clone())
        .collect();
    assert!(
        tagged_sources.contains(&asst_live_id),
        "positive control TurnAssistant must still be admitted to Pass 3: {tagged_sources:?}"
    );
    assert!(
        !tagged_sources.contains(&asst_ui_id) && !tagged_sources.contains(&asst_tomb_id),
        "TurnAssistants whose endorsing TurnUsers were pruned/tombstoned must stay excluded from Pass 3: {tagged_sources:?}"
    );

    let has_bridge_with_cross = |node_id: &str| {
        arrows.iter().any(|a| {
            a.arrow_type.as_str() == PRED_SEMANTIC_BRIDGE
                && ((a.source_id == node_id && a.target_id == "user-cross-post-prune")
                    || (a.target_id == node_id && a.source_id == "user-cross-post-prune"))
        })
    };
    assert!(
        has_bridge_with_cross(&asst_live_id),
        "positive control TurnAssistant must still bridge cross-session in Pass 4"
    );
    assert!(
        !has_bridge_with_cross(&asst_ui_id) && !has_bridge_with_cross(&asst_tomb_id),
        "TurnAssistants whose endorsing TurnUsers were pruned/tombstoned must stay excluded from Pass 4"
    );

    vault.close().unwrap();
}

#[test]
fn modality_isolation_prevents_text_and_voice_cross_binding() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot_pk = vault
        .ensure_derived_actor(AuthorRole::Bot, "assistant:claude")
        .unwrap()
        .pubkey;
    let base_ts = 1_766_960_000_000i64;
    let proposal = "Substantive proposal for modality-isolation testing between text and voice turns within the same session.";

    let make_mod_user = |session_id: &str,
                         turn_index: i64,
                         content: &str,
                         modality: Option<&str>,
                         created_at: i64,
                         stance: &str| {
        let mut meta = json!({
            "source_ref": "antigravity",
            "session_id": session_id,
            "turn_index": turn_index,
            "host": "antigravity",
            "provenance_role": "human",
            "provenance_label": "Peter Wei",
            "provenance_source": if modality == Some("voice") { "voice_transcript" } else { "prompt_capture" },
        });
        if let Some(m) = modality {
            meta["modality"] = json!(m);
        }
        PreparedTurnNode {
            node: NewNode {
                id: String::new(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: content.to_owned(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(meta.to_string()),
                created_at,
            },
            local_meta_json: json!({
                "ui_state": "canon",
                "prompt_signal": "micro",
                "micro_stance": stance,
            })
            .to_string(),
            replies_to_prev_in_session: true,
            session_key: session_id.to_owned(),
        }
    };

    let make_mod_asst =
        |session_id: &str, turn_index: i64, modality: Option<&str>, created_at: i64| {
            let mut meta = json!({
                "source_ref": "antigravity",
                "session_id": session_id,
                "turn_index": turn_index,
                "host": "antigravity",
                "provenance_role": "bot",
                "provenance_source": "assistant_proposal",
            });
            if let Some(m) = modality {
                meta["modality"] = json!(m);
            }
            PreparedTurnNode {
                node: NewNode {
                    id: String::new(),
                    kind: NodeKind::TurnAssistant,
                    author_pubkey: bot_pk.clone(),
                    parent_id: None,
                    span: None,
                    content: proposal.to_owned(),
                    visibility: Visibility::Staged,
                    publish_after: None,
                    heads: vec![],
                    meta_json: Some(meta.to_string()),
                    created_at,
                },
                local_meta_json: json!({"ui_state": "canon"}).to_string(),
                replies_to_prev_in_session: true,
                session_key: session_id.to_owned(),
            }
        };

    // 1. Cross-batch: text (omitted modality) assistant + voice user in same session -> MUST NOT bind.
    vault
        .ingest_turns_batch_atomic(vec![make_mod_asst("s-mod-t2v", 1, None, base_ts)])
        .unwrap();
    vault
        .ingest_turns_batch_atomic(vec![make_mod_user(
            "s-mod-t2v",
            2,
            "yes, proceed",
            Some("voice"),
            base_ts + 5_000,
            "endorse",
        )])
        .unwrap();

    // 2. Cross-batch: voice assistant + text (omitted modality) user in same session -> MUST NOT bind.
    vault
        .ingest_turns_batch_atomic(vec![make_mod_asst(
            "s-mod-v2t",
            1,
            Some("voice"),
            base_ts + 10_000,
        )])
        .unwrap();
    vault
        .ingest_turns_batch_atomic(vec![make_mod_user(
            "s-mod-v2t",
            2,
            "drop it",
            None,
            base_ts + 15_000,
            "reject",
        )])
        .unwrap();

    // 3. In-batch with identical session_key: text assistant + voice user -> MUST NOT bind.
    vault
        .ingest_turns_batch_atomic(vec![
            make_mod_asst("s-mod-inbatch", 1, Some("text"), base_ts + 20_000),
            make_mod_user(
                "s-mod-inbatch",
                2,
                "yes, proceed",
                Some("voice"),
                base_ts + 22_000,
                "endorse",
            ),
        ])
        .unwrap();

    assert!(
        vault
            .list_arrows()
            .unwrap()
            .into_iter()
            .all(|a| a.role != ArrowRole::Preference),
        "text and voice turns must never cross-bind preference arrows"
    );

    // 4. Positive controls: voice->voice AND explicit "text"->omitted text MUST bind.
    let (v_asst_ids, _, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_mod_asst(
            "s-mod-v2v",
            1,
            Some("voice"),
            base_ts + 30_000,
        )])
        .unwrap();
    let (v_user_ids, _, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_mod_user(
            "s-mod-v2v",
            2,
            "yes, proceed",
            Some("voice"),
            base_ts + 35_000,
            "endorse",
        )])
        .unwrap();

    let (t_asst_ids, _, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_mod_asst(
            "s-mod-t2t",
            1,
            Some("text"),
            base_ts + 40_000,
        )])
        .unwrap();
    let (t_user_ids, _, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_mod_user(
            "s-mod-t2t",
            2,
            "lgtm",
            None,
            base_ts + 45_000,
            "endorse",
        )])
        .unwrap();

    let pref_arrows: Vec<_> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.role == ArrowRole::Preference && a.status == ArrowStatus::Canon)
        .collect();
    assert_eq!(pref_arrows.len(), 2, "pref_arrows={pref_arrows:?}");
    assert!(pref_arrows
        .iter()
        .any(|a| a.source_id == v_user_ids[0] && a.target_id == v_asst_ids[0]));
    assert!(pref_arrows
        .iter()
        .any(|a| a.source_id == t_user_ids[0] && a.target_id == t_asst_ids[0]));

    vault.close().unwrap();
}

#[test]
fn prose_fences_are_preserved_while_long_code_fences_remain_omitted() {
    let songlin_dm_text_fence = concat!(
        "Even better — straight into the story, zero label:\n\n",
        "```text\n",
        "Hey Songlin —\n",
        "\n",
        "I was learning about how RoPE works when I realized we could make the positional clock\n",
        "advance based on semantic novelty rather than raw token index.\n",
        "That led to State-Gated RoPE and Kairos LM.\n",
        "Everything runs inside unmodified FlashAttention with zero custom CUDA kernels.\n",
        "At 124M scale on FineWeb-Edu and Python it beats matched RoPE GQA cleanly.\n",
        "Would love your thoughts if you have a spare moment.\n",
        "Thanks for all the work on FLA and Gated DeltaNet.\n",
        "Best,\n",
        "Peter\n",
        "```\n\n",
        "Drop the figure right after the DM."
    );
    assert!(is_substantive_assistant_proposal(songlin_dm_text_fence));
    let compacted_text = compact_assistant_proposal_excerpt(songlin_dm_text_fence, 2_400);
    assert!(
        !compacted_text.contains("[code block omitted]"),
        "```text prose draft must NEVER be replaced with [code block omitted]: {compacted_text}"
    );
    assert!(compacted_text.contains("Hey Songlin"));
    assert!(compacted_text.contains("State-Gated RoPE"));

    // Short intro + >8-line ```markdown draft must also count as substantive and preserve content!
    let md_only_draft = concat!(
        "Draft:\n\n```markdown\n",
        "Hey Songlin —\n",
        "Line two explains the relational positional clock idea clearly.\n",
        "Line three notes that everything runs inside standard FlashAttention.\n",
        "Line four summarizes the 124M FineWeb-Edu validation results.\n",
        "Line five mentions the lossless sliding-window ring eviction win.\n",
        "Line six links to the clean open-source repositories on GitHub.\n",
        "Line seven credits FLA and Gated DeltaNet as direct inspirations.\n",
        "Line eight keeps the ask light and respectful of her schedule.\n",
        "Line nine closes warmly without corporate buzzwords.\n",
        "Line ten signs off simply.\n",
        "```"
    );
    assert!(
        is_substantive_assistant_proposal(md_only_draft),
        "short intro + ```markdown prose draft must be treated as substantive"
    );
    let compacted_md = compact_assistant_proposal_excerpt(md_only_draft, 2_400);
    assert!(!compacted_md.contains("[code block omitted]"));
    assert!(compacted_md.contains("Line ten signs off simply."));

    // Unlabeled >8-line natural prose fence is preserved; unlabeled >8-line code fence is omitted.
    let unlabeled_prose = concat!(
        "Here is the tightened message for your outreach thread:\n\n```\n",
        "Hey Songlin,\n",
        "I have been studying positional encodings and sequence models from first principles.\n",
        "Instead of advancing phase mechanically on every token, we gate phase by novelty.\n",
        "This lets the model keep crisp local detail while retaining distant anchors.\n",
        "We ran controlled 124M comparisons against standard RoPE on FineWeb-Edu.\n",
        "The gains held across both language modeling and long-context needle retrieval.\n",
        "All training scripts and preregistered evals are public on GitHub.\n",
        "No pressure at all, just wanted to share since FLA inspired the direction.\n",
        "Thanks again for the great papers and open code.\n",
        "Best, Peter\n",
        "```"
    );
    let compacted_unlabeled_prose = compact_assistant_proposal_excerpt(unlabeled_prose, 2_400);
    assert!(
        !compacted_unlabeled_prose.contains("[code block omitted]"),
        "unlabeled prose fence should be preserved: {compacted_unlabeled_prose}"
    );
    assert!(compacted_unlabeled_prose.contains("Best, Peter"));

    let unlabeled_code = concat!(
        "Here is the helper function I wrote for the benchmark runner and verification harness:\n\n```\n",
        "fn compute_metric(xs: &[f64]) -> f64 {\n",
        "    let mut total = 0.0;\n",
        "    let mut count = 0usize;\n",
        "    for x in xs {\n",
        "        if x.is_finite() {\n",
        "            total += *x;\n",
        "            count += 1;\n",
        "        }\n",
        "    }\n",
        "    total / (count.max(1) as f64)\n",
        "}\n",
        "```"
    );
    let compacted_unlabeled_code = compact_assistant_proposal_excerpt(unlabeled_code, 2_400);
    assert!(
        compacted_unlabeled_code.contains("[code block omitted]"),
        "unlabeled >8-line code fence should still be omitted: {compacted_unlabeled_code}"
    );
    assert!(!compacted_unlabeled_code.contains("fn compute_metric"));
}

#[test]
fn consecutive_hook_wakeup_turn_users_deduplicate_beyond_120s_while_post_assistant_repeats_survive()
{
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot_pk = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-ingest:gemini-4-neon-xhigh")
        .unwrap()
        .pubkey;
    let base_ts = 1_798_630_000_000i64;

    let make_hook_user = |content: &str, ts: i64| PreparedTurnNode {
        node: NewNode {
            id: String::new(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: content.to_owned(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "sess-wakeup-dedup",
                    "turn_index": 0,
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                    "host": "antigravity",
                })
                .to_string(),
            ),
            created_at: ts,
        },
        local_meta_json: r#"{"ui_state":"canon","prompt_signal":"substantive"}"#.to_owned(),
        replies_to_prev_in_session: true,
        session_key: "sess-wakeup-dedup".to_owned(),
    };

    // 1. Initial user prompt + 3 hook wakeups 300s, 700s, and 1100s later (>120s apart!) with NO
    //    intervening TurnAssistant -> must collapse to ONE single TurnUser node!
    let (ids1, ins1, _, dup1, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_hook_user("proceed with recs", base_ts)])
        .unwrap();
    assert_eq!(ins1, 1);
    assert_eq!(dup1, 0);

    for offset_ms in [300_000i64, 700_000, 1_100_000] {
        let (ids_w, ins_w, _, dup_w, _, _) = vault
            .ingest_turns_batch_atomic(vec![make_hook_user(
                "  Proceed   with Recs ",
                base_ts + offset_ms,
            )])
            .unwrap();
        assert_eq!(
            ins_w, 0,
            "wakeup at +{offset_ms}ms must deduplicate against consecutive TurnUser"
        );
        assert_eq!(dup_w, 1);
        assert_eq!(ids_w[0], ids1[0]);
    }

    // 2. Intervening TurnAssistant finishes the turn at +1_200s.
    let (_, ins_asst, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![PreparedTurnNode {
            node: NewNode {
                id: String::new(),
                kind: NodeKind::TurnAssistant,
                author_pubkey: bot_pk,
                parent_id: None,
                span: None,
                content: "Completed all five verification steps and prepared the next batch of recommendations.".to_owned(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "source_ref": "antigravity:transcript",
                        "session_id": "sess-wakeup-dedup",
                        "turn_index": 1,
                        "provenance_role": "bot",
                        "provenance_label": "stet-ingest:gemini-4-neon-xhigh",
                        "provenance_source": "actor_signature",
                        "model": "gemini-4-neon-xhigh",
                        "host": "antigravity",
                    })
                    .to_string(),
                ),
                created_at: base_ts + 1_200_000,
            },
            local_meta_json: r#"{"ui_state":"canon","context_only":true}"#.to_owned(),
            replies_to_prev_in_session: true,
            session_key: "sess-wakeup-dedup".to_owned(),
        }])
        .unwrap();
    assert_eq!(ins_asst, 1);

    // 3. Legitimate repeated prompt `"proceed with recs"` AFTER the intervening assistant reply
    //    MUST be ingested as a brand-new TurnUser!
    let (ids2, ins2, _, dup2, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_hook_user(
            "proceed with recs",
            base_ts + 1_500_000,
        )])
        .unwrap();
    assert_eq!(
        ins2, 1,
        "repeated prompt separated by an intervening TurnAssistant must be kept"
    );
    assert_eq!(dup2, 0);
    assert_ne!(ids2[0], ids1[0]);

    let turn_users: Vec<_> = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .filter(|n| n.kind == NodeKind::TurnUser)
        .collect();
    assert_eq!(turn_users.len(), 2);

    vault.close().unwrap();
}
