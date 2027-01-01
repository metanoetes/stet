//! Unit tests for `stet ingest`.

use super::sources::{
    extract_antigravity_voice_call_context, pair_hermes_message_rows,
    parse_antigravity_voice_chat_file, HermesMessageRow,
};
use super::turns::{
    is_substantive_prompt, parse_iso8601_ms, parse_turns, prepare_normalized_turns,
};
use super::{
    IngestOptions, NormalizedTurn, DEFAULT_PROMPTS_ONLY_MIN_CHARS,
    SELECTIVE_ASSISTANT_PROPOSAL_MAX_CHARS,
};
use serde_json::{json, Value};
use stet_vault::v8::credo_prompts::is_context_only_local_meta;
use stet_vault::v8::signing::compute_node_id;
use stet_vault::v8::{prompt_signal_class, AuthorRole, NodeKind, Visibility};

#[test]
fn default_prompts_only_min_chars_is_lossless_zero() {
    assert_eq!(DEFAULT_PROMPTS_ONLY_MIN_CHARS, 0);
    // Lossless capture keeps every non-empty human utterance, including short commands.
    assert!(is_substantive_prompt("y", DEFAULT_PROMPTS_ONLY_MIN_CHARS));
    assert!(is_substantive_prompt("go", DEFAULT_PROMPTS_ONLY_MIN_CHARS));
    assert!(is_substantive_prompt(
        "why?",
        DEFAULT_PROMPTS_ONLY_MIN_CHARS
    ));
    assert!(is_substantive_prompt(
        "is stet recording this?",
        DEFAULT_PROMPTS_ONLY_MIN_CHARS
    ));
    // Harness wrappers and empty strings are still rejected.
    assert!(!is_substantive_prompt(
        "   ",
        DEFAULT_PROMPTS_ONLY_MIN_CHARS
    ));
    assert!(!is_substantive_prompt(
        "<SYSTEM_MESSAGE>internal",
        DEFAULT_PROMPTS_ONLY_MIN_CHARS
    ));
    // Opt-in `--min-chars 10` still filters short/ack chatter when explicitly requested.
    assert!(!is_substantive_prompt("123456789", 10));
    assert!(is_substantive_prompt("1234567890", 10));
    assert!(!is_substantive_prompt("proceed", 10));
    assert!(!is_substantive_prompt("actually 3", 10));
    assert!(!is_substantive_prompt("commit, then proceed", 10));
    // Downstream read/taste/embed gating classifies micro vs substantive cleanly.
    assert_eq!(prompt_signal_class("go"), "micro");
    assert_eq!(prompt_signal_class("proceed"), "micro");
    assert_eq!(prompt_signal_class("commit, then proceed"), "micro");
    assert_eq!(
        prompt_signal_class("is stet recording this?"),
        "substantive"
    );
}

#[test]
fn parse_iso8601_ms_handles_non_ascii_without_panicking() {
    assert_eq!(parse_iso8601_ms("éé-12-25T00:00:00Z"), None);
    assert_eq!(parse_iso8601_ms("2026-12-25T12:00:00+0é:00"), None);
    assert_eq!(
        parse_iso8601_ms("2026-12-25T00:00:00Z"),
        Some(1_798_156_800_000)
    );
}

#[test]
fn parses_antigravity_voice_chat_json_and_excludes_ai_summary() {
    let raw = r#"{
            "chats": [
                {
                    "startedAt": "2026-12-25T18:49:00.909813246Z",
                    "stoppedAt": "2026-12-25T18:51:00.100791182Z",
                    "lines": [
                        {"role": "ROLE_USER", "text": "Chinese characters require upfront study.", "time": "2026-12-25T18:49:05.200432955Z"},
                        {"role": "ROLE_VOICE", "text": "Distinct from phonetic systems.", "time": "2026-12-25T18:49:45.632623710Z"},
                        {"role": "ROLE_USER", "text": "Yeah, that's right.", "time": "2026-12-25T18:50:16.996303105Z"},
                        {"role": "ROLE_VOICE", "text": "Your audio is processed.", "time": "2026-12-25T18:50:29.872580735Z", "spokenChars": 4}
                    ],
                    "summary": "AI generated summary must never become a user turn."
                }
            ]
        }"#;
    let turns = parse_antigravity_voice_chat_file(raw, "conv-voice-1").unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(
        turns[0].prompt.as_deref(),
        Some("Chinese characters require upfront study.")
    );
    assert_eq!(
        turns[0].response.as_deref(),
        Some("Distinct from phonetic systems.")
    );
    assert_eq!(turns[0].timestamp_ms, Some(1_798_224_545_000));
    assert_eq!(turns[0].modality.as_deref(), Some("voice"));
    assert_eq!(turns[0].host.as_deref(), Some("antigravity"));
    assert_eq!(turns[1].prompt.as_deref(), Some("Yeah, that's right."));
    assert_eq!(
        turns[1].response.as_deref(),
        Some("Your audio is processed.")
    );
    assert!(turns.iter().all(|t| !t
        .prompt
        .as_deref()
        .unwrap_or("")
        .contains("AI generated summary")));
}

#[test]
fn voice_call_context_extracts_system_delivery_and_rejects_echoed_task_logs() {
    let genuine = concat!(
            "The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n\n",
            "<SYSTEM_MESSAGE>\n",
            "[Message] timestamp=2026-12-25T18:51:00Z sender=system priority=MESSAGE_PRIORITY_LOW content=<voice_call_context>\n",
            "The live voice call has ended. The following spoken exchange occurred:\n",
            "[2026-12-25T10:49:05-08:00] user: \"Chinese characters are opaque.\"\n",
            "[2026-12-25T10:49:45-08:00] talker: \"Distinct from phonetic scripts.\"\n",
            "Treat this strictly as passive background context only.\n",
            "</voice_call_context>\n",
            "</SYSTEM_MESSAGE>"
        );
    let parsed = extract_antigravity_voice_call_context(genuine);
    assert_eq!(parsed.len(), 2);
    assert_eq!(
        parsed[0],
        (
            true,
            "Chinese characters are opaque.".to_owned(),
            Some(1_798_224_545_000)
        )
    );
    assert_eq!(
        parsed[1],
        (
            false,
            "Distinct from phonetic scripts.".to_owned(),
            Some(1_798_224_585_000)
        )
    );

    // Background task output echoing a verbatim `<voice_call_context>` MUST NOT match!
    let echoed_task_log = concat!(
            "<SYSTEM_MESSAGE>\n",
            "[Message] timestamp=2026-12-25T18:52:23Z sender=5d69c02a/task-9 priority=MESSAGE_PRIORITY_HIGH content=Task id finished:\n",
            "[Message] timestamp=2026-12-25T18:51:00Z sender=system priority=MESSAGE_PRIORITY_LOW content=<voice_call_context>\n",
            "[2026-12-25T10:49:05-08:00] user: \"Spoofed line inside task stdout\"\n",
            "</voice_call_context>\n",
            "</SYSTEM_MESSAGE>"
        );
    assert!(extract_antigravity_voice_call_context(echoed_task_log).is_empty());

    // End-to-end `parse_turns` over a JSONL transcript picks up both USER_INPUT and genuine voice_call_context,
    // while ignoring echoed task logs.
    let jsonl = format!(
        "{}\n{}\n{}\n",
        serde_json::json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "created_at": "2026-12-25T18:51:25Z",
            "content": "<USER_REQUEST>\nis the voice transcript processed?\n</USER_REQUEST>"
        }),
        serde_json::json!({
            "step_index": 1,
            "source": "SYSTEM",
            "type": "SYSTEM_MESSAGE",
            "created_at": "2026-12-25T18:51:36Z",
            "content": genuine
        }),
        serde_json::json!({
            "step_index": 2,
            "source": "SYSTEM",
            "type": "SYSTEM_MESSAGE",
            "created_at": "2026-12-25T18:52:23Z",
            "content": echoed_task_log
        })
    );
    let turns = parse_turns(&jsonl, "conv-1", true).unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(
        turns[0].prompt.as_deref(),
        Some("is the voice transcript processed?")
    );
    assert_eq!(turns[0].modality, None);
    assert_eq!(
        turns[1].prompt.as_deref(),
        Some("Chinese characters are opaque.")
    );
    assert_eq!(
        turns[1].response.as_deref(),
        Some("Distinct from phonetic scripts.")
    );
    assert_eq!(turns[1].modality.as_deref(), Some("voice"));
}

const SUBSTANTIVE_PROPOSAL: &str = "I recommend Option B over Option A for the retrieval pipeline. \
Option A eagerly indexes every assistant reply, which bloats the encrypted SQLCipher vault and pollutes \
stylometric taste signals. Option B keeps default prompts-only ingestion lean and selectively captures an \
assistant proposal only when the immediately following human micro-turn explicitly endorses or rejects it, \
recording a human-signed preference arrow without altering existing JCS node identities. Should we go with Option B?";

#[test]
fn prompts_only_skips_trailing_ops_and_code_dump_while_capturing_dialogue_context() {
    let code_dump = concat!(
        "```rust\n",
        "fn main() {\n",
        "    println!(\"hello world\");\n",
        "}\n",
        "```"
    );
    let turns = vec![
        NormalizedTurn {
            session_id: "sess-normal".to_owned(),
            turn_index: 0,
            prompt: Some("How should we structure selective capture?".to_owned()),
            response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
            timestamp_ms: Some(1_798_300_000_000),
            response_timestamp_ms: Some(1_798_300_030_000),
            host: Some("antigravity".to_owned()),
            modality: None,
            model: None,
        },
        NormalizedTurn {
            session_id: "sess-normal".to_owned(),
            turn_index: 1,
            prompt: Some("What benchmark dataset should we evaluate next?".to_owned()),
            response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
            timestamp_ms: Some(1_798_300_060_000),
            response_timestamp_ms: Some(1_798_300_070_000),
            host: Some("antigravity".to_owned()),
            modality: None,
            model: None,
        },
        NormalizedTurn {
            session_id: "sess-normal".to_owned(),
            turn_index: 2,
            prompt: Some("status?".to_owned()),
            response: Some(code_dump.to_owned()),
            timestamp_ms: Some(1_798_300_120_000),
            response_timestamp_ms: Some(1_798_300_130_000),
            host: Some("antigravity".to_owned()),
            modality: None,
            model: None,
        },
        NormalizedTurn {
            session_id: "sess-normal".to_owned(),
            turn_index: 3,
            prompt: Some("Now compare latency budgets across datasets.".to_owned()),
            response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
            timestamp_ms: Some(1_798_300_180_000),
            response_timestamp_ms: Some(1_798_300_190_000),
            host: Some("antigravity".to_owned()),
            modality: None,
            model: None,
        },
    ];
    let opts = IngestOptions {
        prompts_only: true,
        ..Default::default()
    };
    let (prepared, filtered) = prepare_normalized_turns(
        turns,
        "antigravity",
        Visibility::Public,
        &opts,
        "root-pub",
        "bot-pub",
        "Peter Wei",
        None,
    );
    assert_eq!(filtered, 0);
    // Substantive replies to substantive prompts are captured as `context_only`:
    //   - turn 0 (`dialogue_context`),
    //   - turn 1 (`dialogue_context`, even though followed by ops-polling "status?"),
    //   - turn 3 (`trailing_context`, final substantive reply at end-of-session).
    // Turn 2's pure code dump is still skipped.
    assert_eq!(prepared.len(), 7);
    assert_eq!(prepared[0].node.kind, NodeKind::TurnUser);
    assert_eq!(prepared[1].node.kind, NodeKind::TurnAssistant);
    assert_eq!(prepared[2].node.kind, NodeKind::TurnUser);
    assert_eq!(prepared[3].node.kind, NodeKind::TurnAssistant);
    assert_eq!(prepared[4].node.kind, NodeKind::TurnUser);
    assert_eq!(prepared[5].node.kind, NodeKind::TurnUser);
    assert_eq!(prepared[6].node.kind, NodeKind::TurnAssistant);

    assert!(is_context_only_local_meta(&prepared[1].local_meta_json));
    let asst_lm: Value = serde_json::from_str(&prepared[1].local_meta_json).unwrap();
    assert_eq!(asst_lm["ui_state"], "canon");
    assert_eq!(asst_lm["context_only"], true);
    assert_eq!(asst_lm["selective_capture_reason"], "dialogue_context");
    let asst_meta: Value =
        serde_json::from_str(prepared[1].node.meta_json.as_deref().unwrap()).unwrap();
    assert!(asst_meta.get("selective_capture_reason").is_none());
    assert!(prepared[1].node.created_at <= prepared[2].node.created_at);

    let trailing_lm: Value = serde_json::from_str(&prepared[6].local_meta_json).unwrap();
    assert_eq!(trailing_lm["context_only"], true);
    assert_eq!(trailing_lm["selective_capture_reason"], "trailing_context");

    for p in prepared
        .iter()
        .filter(|p| p.node.kind == NodeKind::TurnUser)
    {
        let lm: Value = serde_json::from_str(&p.local_meta_json).unwrap();
        assert!(lm.get("micro_stance").is_none());
    }
}

#[test]
fn prompts_only_preserves_trailing_reply_up_to_6000_chars() {
    let long_reply = format!(
        "Recommendation summary: {}",
        "spectral phase coherence beats naive rotary decay under long context. ".repeat(65)
    );
    assert!(long_reply.chars().count() > 4_000);
    assert!(long_reply.chars().count() < SELECTIVE_ASSISTANT_PROPOSAL_MAX_CHARS);

    let turns = vec![NormalizedTurn {
        session_id: "sess-long-trailing".to_owned(),
        turn_index: 0,
        prompt: Some("Summarize the final architecture and ablation results.".to_owned()),
        response: Some(long_reply.clone()),
        timestamp_ms: Some(1_798_301_000_000),
        response_timestamp_ms: Some(1_798_301_015_000),
        host: Some("antigravity".to_owned()),
        modality: None,
        model: Some("gemini-4-neon-xhigh".to_owned()),
    }];
    let opts = IngestOptions {
        prompts_only: true,
        ..Default::default()
    };
    let (prepared, filtered) = prepare_normalized_turns(
        turns,
        "antigravity",
        Visibility::Public,
        &opts,
        "root-pub",
        "bot-pub",
        "Peter Wei",
        None,
    );
    assert_eq!(filtered, 0);
    assert_eq!(prepared.len(), 2);
    assert_eq!(prepared[1].node.kind, NodeKind::TurnAssistant);
    assert_eq!(
        prepared[1].node.content,
        long_reply.trim(),
        "4k+ char trailing answer must not be truncated below 6,000-char budget"
    );
    let lm: Value = serde_json::from_str(&prepared[1].local_meta_json).unwrap();
    assert_eq!(lm["context_only"], true);
    assert_eq!(lm["selective_capture_reason"], "trailing_context");
}

#[test]
fn prompts_only_captures_dialogue_context_for_anaphoric_and_medium_turns() {
    let anaphoric_prompts = [
        "it clicks; hmm harder and cooler",
        "yes, start with 1B text",
        "set it up for stet",
    ];

    for next_prompt in anaphoric_prompts {
        let same_ts = 1_798_305_000_000i64;
        let turns = vec![
            NormalizedTurn {
                session_id: "sess-dialogue-ctx".to_owned(),
                turn_index: 0,
                prompt: Some("Give me three directions for the experiment.".to_owned()),
                response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                timestamp_ms: Some(same_ts),
                response_timestamp_ms: Some(same_ts + 50_000),
                host: Some("claude".to_owned()),
                modality: None,
                model: None,
            },
            NormalizedTurn {
                session_id: "sess-dialogue-ctx".to_owned(),
                turn_index: 1,
                prompt: Some(next_prompt.to_owned()),
                response: None,
                timestamp_ms: Some(same_ts),
                response_timestamp_ms: None,
                host: Some("claude".to_owned()),
                modality: None,
                model: None,
            },
        ];
        let opts = IngestOptions {
            prompts_only: true,
            ..Default::default()
        };
        let (prepared, filtered) = prepare_normalized_turns(
            turns,
            "claude",
            Visibility::Public,
            &opts,
            "root-pub",
            "bot-pub",
            "Peter Wei",
            None,
        );
        assert_eq!(filtered, 0);
        assert_eq!(
            prepared.len(),
            3,
            "expected TurnUser -> context_only TurnAssistant -> TurnUser for `{next_prompt}`"
        );
        assert_eq!(prepared[0].node.kind, NodeKind::TurnUser);
        assert_eq!(prepared[0].node.parent_id, None);
        assert_eq!(prepared[1].node.kind, NodeKind::TurnAssistant);
        assert!(is_context_only_local_meta(&prepared[1].local_meta_json));
        let asst_lm: Value = serde_json::from_str(&prepared[1].local_meta_json).unwrap();
        assert_eq!(asst_lm["ui_state"], "canon");
        assert_eq!(asst_lm["context_only"], true);
        assert_eq!(asst_lm["selective_capture_reason"], "dialogue_context");
        let asst_meta: Value =
            serde_json::from_str(prepared[1].node.meta_json.as_deref().unwrap()).unwrap();
        assert!(asst_meta.get("selective_capture_reason").is_none());
        assert!(
            prepared[1].node.created_at <= prepared[2].node.created_at,
            "Case B assistant_ts ({}) must clamp <= next_ts ({})",
            prepared[1].node.created_at,
            prepared[2].node.created_at
        );

        // JCS parity: TurnUser keeps parent_id=None, exact turn_index, timestamp, and no micro_stance.
        assert_eq!(prepared[2].node.kind, NodeKind::TurnUser);
        assert_eq!(prepared[2].node.parent_id, None);
        assert_eq!(prepared[2].node.created_at, same_ts);
        let u_meta: Value =
            serde_json::from_str(prepared[2].node.meta_json.as_deref().unwrap()).unwrap();
        assert_eq!(u_meta["turn_index"], 1);
        assert_eq!(u_meta["provenance_source"], "prompt_capture");
        let u_lm: Value = serde_json::from_str(&prepared[2].local_meta_json).unwrap();
        assert!(u_lm.get("micro_stance").is_none());
    }
}

#[test]
fn prompts_only_skips_ops_polling_followups() {
    for ops_turn in [
        "status",
        "status?",
        "eta",
        "eta?",
        "report",
        "check",
        "ping",
        "?",
        "thanks",
        "thank you",
    ] {
        // An ops-polling turn followed by another ops-polling turn (or end-of-session)
        // must NOT capture the assistant status dump.
        let ops_only_turns = vec![
            NormalizedTurn {
                session_id: "sess-ops-only".to_owned(),
                turn_index: 0,
                prompt: Some(ops_turn.to_owned()),
                response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                timestamp_ms: Some(1_798_308_000_000),
                response_timestamp_ms: Some(1_798_308_005_000),
                host: Some("codex".to_owned()),
                modality: None,
                model: None,
            },
            NormalizedTurn {
                session_id: "sess-ops-only".to_owned(),
                turn_index: 1,
                prompt: Some("status?".to_owned()),
                response: None,
                timestamp_ms: Some(1_798_308_060_000),
                response_timestamp_ms: None,
                host: Some("codex".to_owned()),
                modality: None,
                model: None,
            },
        ];
        let opts = IngestOptions {
            prompts_only: true,
            ..Default::default()
        };
        let (prepared_ops, _) = prepare_normalized_turns(
            ops_only_turns,
            "codex",
            Visibility::Public,
            &opts,
            "root-pub",
            "bot-pub",
            "Peter Wei",
            None,
        );
        assert_eq!(
            prepared_ops.len(),
            2,
            "ops-polling turn `{ops_turn}` followed by ops polling must not capture TurnAssistant"
        );
        assert!(prepared_ops
            .iter()
            .all(|p| p.node.kind == NodeKind::TurnUser));

        // Conversely, a substantive prompt's substantive answer followed by `"thanks"` / `"status?"`
        // MUST preserve that substantive answer as `context_only` dialogue context without
        // misclassifying the ops-polling follow-up as a micro-stance!
        let substantive_then_ops = vec![
            NormalizedTurn {
                session_id: "sess-ops-after-substantive".to_owned(),
                turn_index: 0,
                prompt: Some("Start the training run on H100.".to_owned()),
                response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                timestamp_ms: Some(1_798_308_000_000),
                response_timestamp_ms: Some(1_798_308_005_000),
                host: Some("codex".to_owned()),
                modality: None,
                model: None,
            },
            NormalizedTurn {
                session_id: "sess-ops-after-substantive".to_owned(),
                turn_index: 1,
                prompt: Some(ops_turn.to_owned()),
                response: None,
                timestamp_ms: Some(1_798_308_060_000),
                response_timestamp_ms: None,
                host: Some("codex".to_owned()),
                modality: None,
                model: None,
            },
        ];
        let (prepared_sub, _) = prepare_normalized_turns(
            substantive_then_ops,
            "codex",
            Visibility::Public,
            &opts,
            "root-pub",
            "bot-pub",
            "Peter Wei",
            None,
        );
        assert_eq!(
            prepared_sub.len(),
            3,
            "substantive answer before `{ops_turn}` must be preserved as dialogue_context"
        );
        assert_eq!(prepared_sub[1].node.kind, NodeKind::TurnAssistant);
        assert!(is_context_only_local_meta(&prepared_sub[1].local_meta_json));
        let ops_lm: Value = serde_json::from_str(&prepared_sub[2].local_meta_json).unwrap();
        assert!(ops_lm.get("micro_stance").is_none());
    }
}

#[test]
fn prompts_only_selectively_captures_substantive_proposals_and_stamps_micro_stance() {
    let cases = [
        ("drop it", "reject", "micro_reject"),
        ("yes", "endorse", "micro_endorse"),
        ("go with your rec", "endorse", "micro_endorse"),
    ];

    for (micro_reply, expected_stance, expected_reason) in cases {
        let turns = vec![
            NormalizedTurn {
                session_id: "sess-decide".to_owned(),
                turn_index: 0,
                prompt: Some("Compare Option A and Option B for selective capture.".to_owned()),
                response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                timestamp_ms: Some(1_798_310_000_000),
                response_timestamp_ms: None,
                host: Some("claude".to_owned()),
                modality: None,
                model: None,
            },
            NormalizedTurn {
                session_id: "sess-decide".to_owned(),
                turn_index: 1,
                prompt: Some(micro_reply.to_owned()),
                response: None,
                timestamp_ms: Some(1_798_310_030_000),
                response_timestamp_ms: None,
                host: Some("claude".to_owned()),
                modality: None,
                model: None,
            },
        ];
        let opts = IngestOptions {
            prompts_only: true,
            // Even with an explicit min_chars floor, stance-bearing micro decision turns
            // paired with a substantive proposal must never be filtered out as noise.
            min_chars: Some(20),
            ..Default::default()
        };
        let (prepared, filtered) = prepare_normalized_turns(
            turns,
            "claude",
            Visibility::Public,
            &opts,
            "root-pub",
            "bot-pub",
            "Peter Wei",
            None,
        );
        assert_eq!(
            filtered, 0,
            "micro decision turn `{micro_reply}` must not be dropped"
        );
        assert_eq!(
            prepared.len(),
            3,
            "expected TurnUser -> TurnAssistant -> TurnUser for `{micro_reply}`"
        );
        assert_eq!(prepared[0].node.kind, NodeKind::TurnUser);
        assert_eq!(prepared[1].node.kind, NodeKind::TurnAssistant);
        assert_eq!(prepared[1].node.author_pubkey, "bot-pub");
        assert!(prepared[1].replies_to_prev_in_session);
        assert_eq!(prepared[1].node.created_at, 1_798_310_000_001);
        assert!(prepared[1].node.content.chars().count() <= SELECTIVE_ASSISTANT_PROPOSAL_MAX_CHARS);
        let asst_meta: Value =
            serde_json::from_str(prepared[1].node.meta_json.as_deref().unwrap()).unwrap();
        assert_eq!(asst_meta["provenance_role"], "bot");
        assert_eq!(asst_meta["provenance_label"], "stet-ingest");
        assert_eq!(asst_meta["provenance_source"], "actor_signature");
        assert_eq!(asst_meta["host"], "claude");
        assert!(asst_meta.get("selective_capture_reason").is_none());
        assert!(
            !is_context_only_local_meta(&prepared[1].local_meta_json),
            "Case A micro-stance TurnAssistant must NOT be marked context_only"
        );
        let asst_lm: Value = serde_json::from_str(&prepared[1].local_meta_json).unwrap();
        assert_eq!(asst_lm["ui_state"], "canon");
        assert_eq!(asst_lm["selective_capture_reason"], expected_reason);

        assert_eq!(prepared[2].node.kind, NodeKind::TurnUser);
        assert_eq!(prepared[2].node.content, micro_reply);
        let micro_lm: Value = serde_json::from_str(&prepared[2].local_meta_json).unwrap();
        assert_eq!(micro_lm["micro_stance"], expected_stance);
    }
}

#[test]
fn prompts_only_skips_trivial_and_code_dump_assistant_replies_even_when_endorsed() {
    let code_dump = concat!(
        "```rust\n",
        "fn add(a: i32, b: i32) -> i32 {\n",
        "    a + b\n",
        "}\n",
        "fn sub(a: i32, b: i32) -> i32 {\n",
        "    a - b\n",
        "}\n",
        "```"
    );
    let turns = vec![
        NormalizedTurn {
            session_id: "sess-trivial".to_owned(),
            turn_index: 0,
            prompt: Some("Run cargo check.".to_owned()),
            response: Some("Done.".to_owned()),
            timestamp_ms: Some(1_798_320_000_000),
            response_timestamp_ms: None,
            host: Some("codex".to_owned()),
            modality: None,
            model: None,
        },
        NormalizedTurn {
            session_id: "sess-trivial".to_owned(),
            turn_index: 1,
            prompt: Some("yes".to_owned()),
            response: Some(code_dump.to_owned()),
            timestamp_ms: Some(1_798_320_010_000),
            response_timestamp_ms: None,
            host: Some("codex".to_owned()),
            modality: None,
            model: None,
        },
        NormalizedTurn {
            session_id: "sess-trivial".to_owned(),
            turn_index: 2,
            prompt: Some("yes".to_owned()),
            response: None,
            timestamp_ms: Some(1_798_320_020_000),
            response_timestamp_ms: None,
            host: Some("codex".to_owned()),
            modality: None,
            model: None,
        },
    ];
    let opts = IngestOptions {
        prompts_only: true,
        ..Default::default()
    };
    let (prepared, _) = prepare_normalized_turns(
        turns,
        "codex",
        Visibility::Public,
        &opts,
        "root-pub",
        "bot-pub",
        "Peter Wei",
        None,
    );
    assert_eq!(prepared.len(), 3);
    assert!(prepared.iter().all(|p| p.node.kind == NodeKind::TurnUser));
    for p in &prepared {
        let lm: Value = serde_json::from_str(&p.local_meta_json).unwrap();
        assert!(lm.get("micro_stance").is_none());
    }
}

#[test]
fn prompts_only_handles_standalone_assistant_turn_before_micro_decision() {
    let turns = vec![
        NormalizedTurn {
            session_id: "sess-standalone".to_owned(),
            turn_index: 0,
            prompt: None,
            response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
            timestamp_ms: Some(1_798_330_000_000),
            response_timestamp_ms: None,
            host: Some("hermes".to_owned()),
            modality: None,
            model: None,
        },
        NormalizedTurn {
            session_id: "sess-standalone".to_owned(),
            turn_index: 1,
            prompt: Some("drop it".to_owned()),
            response: None,
            timestamp_ms: Some(1_798_330_015_000),
            response_timestamp_ms: None,
            host: Some("hermes".to_owned()),
            modality: None,
            model: None,
        },
    ];
    let opts = IngestOptions {
        prompts_only: true,
        ..Default::default()
    };
    let (prepared, _) = prepare_normalized_turns(
        turns,
        "hermes",
        Visibility::Public,
        &opts,
        "root-pub",
        "bot-pub",
        "Peter Wei",
        None,
    );
    assert_eq!(prepared.len(), 2);
    assert_eq!(prepared[0].node.kind, NodeKind::TurnAssistant);
    assert_eq!(prepared[0].node.created_at, 1_798_330_000_000);
    let asst_meta: Value =
        serde_json::from_str(prepared[0].node.meta_json.as_deref().unwrap()).unwrap();
    assert!(asst_meta.get("selective_capture_reason").is_none());
    let asst_lm: Value = serde_json::from_str(&prepared[0].local_meta_json).unwrap();
    assert_eq!(asst_lm["ui_state"], "canon");
    assert_eq!(asst_lm["selective_capture_reason"], "micro_reject");
    assert_eq!(prepared[1].node.kind, NodeKind::TurnUser);
    let micro_lm: Value = serde_json::from_str(&prepared[1].local_meta_json).unwrap();
    assert_eq!(micro_lm["micro_stance"], "reject");
}

#[test]
fn antigravity_planner_response_and_hermes_pairing_preserve_response_for_selective_capture() {
    let agy_jsonl = format!(
        "{}\n{}\n{}\n{}\n",
        json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "created_at": "2026-12-26T10:00:00Z",
            "content": "<USER_REQUEST>\nCompare Option A and Option B.\n</USER_REQUEST>"
        }),
        json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-26T10:00:05Z",
            "content": "Checking the codebase first..."
        }),
        json!({
            "step_index": 2,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-26T10:00:10Z",
            "content": SUBSTANTIVE_PROPOSAL
        }),
        json!({
            "step_index": 3,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "created_at": "2026-12-26T10:00:25Z",
            "content": "<USER_REQUEST>\ngo with your rec\n</USER_REQUEST>"
        }),
    );
    let agy_turns = parse_turns(&agy_jsonl, "conv-agy", true).unwrap();
    assert_eq!(agy_turns.len(), 2);
    assert_eq!(agy_turns[0].turn_index, 0);
    assert_eq!(agy_turns[0].response.as_deref(), Some(SUBSTANTIVE_PROPOSAL));
    assert_eq!(agy_turns[1].turn_index, 3);
    assert_eq!(agy_turns[1].prompt.as_deref(), Some("go with your rec"));

    // Hermes sequential pairing preserves per-user turn_index even across interleaved sessions.
    let hermes_rows = vec![
        HermesMessageRow {
            session_id: "h-1".to_owned(),
            role: "user".to_owned(),
            content: "Compare Option A and Option B.".to_owned(),
            timestamp: Some(json!(1_798_340_000.0)),
            model: None,
        },
        HermesMessageRow {
            session_id: "h-2".to_owned(),
            role: "user".to_owned(),
            content: "Unrelated session turn.".to_owned(),
            timestamp: Some(json!(1_798_340_005.0)),
            model: None,
        },
        HermesMessageRow {
            session_id: "h-1".to_owned(),
            role: "assistant".to_owned(),
            content: SUBSTANTIVE_PROPOSAL.to_owned(),
            timestamp: Some(json!(1_798_340_010.0)),
            model: None,
        },
        HermesMessageRow {
            session_id: "h-1".to_owned(),
            role: "user".to_owned(),
            content: "drop it".to_owned(),
            timestamp: Some(json!(1_798_340_020.0)),
            model: None,
        },
    ];
    let hermes_turns = pair_hermes_message_rows(hermes_rows);
    assert_eq!(hermes_turns.len(), 3);
    assert_eq!(hermes_turns[0].turn_index, 0);
    assert_eq!(
        hermes_turns[0].response.as_deref(),
        Some(SUBSTANTIVE_PROPOSAL)
    );
    assert_eq!(hermes_turns[1].turn_index, 1);
    assert_eq!(hermes_turns[2].turn_index, 2);

    let opts = IngestOptions {
        prompts_only: true,
        ..Default::default()
    };
    let (prepared, _) = prepare_normalized_turns(
        hermes_turns,
        "hermes",
        Visibility::Public,
        &opts,
        "root-pub",
        "bot-pub",
        "Peter Wei",
        None,
    );
    assert_eq!(prepared.len(), 4);
    assert_eq!(prepared[0].node.kind, NodeKind::TurnUser);
    assert_eq!(prepared[1].node.kind, NodeKind::TurnAssistant);
    assert_eq!(prepared[2].node.kind, NodeKind::TurnUser);
    assert_eq!(prepared[3].node.kind, NodeKind::TurnUser);
    let lm: Value = serde_json::from_str(&prepared[3].local_meta_json).unwrap();
    assert_eq!(lm["micro_stance"], "reject");
}

#[test]
fn equal_timestamp_turns_clamp_assistant_at_or_before_next_user_turn() {
    let same_ts = 1_798_350_000_000i64;
    for prompts_only in [true, false] {
        let turns = vec![
            NormalizedTurn {
                session_id: "sess-grok-equal".to_owned(),
                turn_index: 0,
                prompt: Some("Compare Option A and Option B for selective capture.".to_owned()),
                response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                timestamp_ms: Some(same_ts),
                response_timestamp_ms: None,
                host: Some("grok".to_owned()),
                modality: None,
                model: None,
            },
            NormalizedTurn {
                session_id: "sess-grok-equal".to_owned(),
                turn_index: 1,
                prompt: Some("yes".to_owned()),
                response: None,
                timestamp_ms: Some(same_ts),
                response_timestamp_ms: None,
                host: Some("grok".to_owned()),
                modality: None,
                model: None,
            },
        ];
        let opts = IngestOptions {
            prompts_only,
            ..Default::default()
        };
        let (prepared, _) = prepare_normalized_turns(
            turns,
            "grok",
            Visibility::Public,
            &opts,
            "root-pub",
            "bot-pub",
            "Peter Wei",
            None,
        );
        assert_eq!(prepared.len(), 3);
        assert_eq!(prepared[0].node.kind, NodeKind::TurnUser);
        assert_eq!(prepared[1].node.kind, NodeKind::TurnAssistant);
        assert_eq!(prepared[2].node.kind, NodeKind::TurnUser);
        assert_eq!(prepared[0].node.created_at, same_ts);
        assert_eq!(prepared[2].node.created_at, same_ts);
        assert!(
                prepared[1].node.created_at <= prepared[2].node.created_at,
                "prompts_only={prompts_only}: TurnAssistant ts ({}) must never exceed next TurnUser ts ({})",
                prepared[1].node.created_at,
                prepared[2].node.created_at
            );
        assert_eq!(prepared[1].node.created_at, same_ts);
    }
}

#[test]
fn planner_response_and_jsonl_preserve_real_assistant_timestamp_between_turns() {
    let u0_ts = parse_iso8601_ms("2026-12-26T10:00:00Z").unwrap();
    let resp_ts = parse_iso8601_ms("2026-12-26T10:20:00Z").unwrap();
    let u1_ts = parse_iso8601_ms("2026-12-26T10:21:00Z").unwrap();
    assert_eq!(resp_ts - u0_ts, 20 * 60 * 1_000);
    assert_eq!(u1_ts - resp_ts, 60 * 1_000);

    let agy_jsonl = format!(
        "{}\n{}\n{}\n{}\n",
        json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "created_at": "2026-12-26T10:00:00Z",
            "content": "<USER_REQUEST>\nCompare Option A and Option B.\n</USER_REQUEST>"
        }),
        json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-26T10:05:00Z",
            "content": "Checking the codebase first..."
        }),
        json!({
            "step_index": 2,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-26T10:20:00Z",
            "content": SUBSTANTIVE_PROPOSAL
        }),
        json!({
            "step_index": 3,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "created_at": "2026-12-26T10:21:00Z",
            "content": "<USER_REQUEST>\ngo with your rec\n</USER_REQUEST>"
        }),
    );
    let agy_turns = parse_turns(&agy_jsonl, "conv-long-work", true).unwrap();
    assert_eq!(agy_turns.len(), 2);
    assert_eq!(agy_turns[0].turn_index, 0);
    assert_eq!(agy_turns[0].timestamp_ms, Some(u0_ts));
    assert_eq!(agy_turns[0].response_timestamp_ms, Some(resp_ts));
    assert_eq!(agy_turns[1].turn_index, 3);
    assert_eq!(agy_turns[1].timestamp_ms, Some(u1_ts));

    let opts = IngestOptions {
        prompts_only: true,
        ..Default::default()
    };
    let (prepared, _) = prepare_normalized_turns(
        agy_turns,
        "antigravity",
        Visibility::Public,
        &opts,
        "root-pub",
        "bot-pub",
        "Peter Wei",
        None,
    );
    assert_eq!(prepared.len(), 3);
    assert_eq!(prepared[0].node.kind, NodeKind::TurnUser);
    assert_eq!(prepared[0].node.created_at, u0_ts);
    assert_eq!(prepared[1].node.kind, NodeKind::TurnAssistant);
    assert_eq!(prepared[1].node.created_at, resp_ts);
    assert_eq!(prepared[2].node.kind, NodeKind::TurnUser);
    assert_eq!(prepared[2].node.created_at, u1_ts);

    // JSONL turn records carrying `response_timestamp_ms` (from sync_all.py) also preserve it.
    let sync_jsonl = format!(
        "{}\n{}\n",
        json!({
            "session_id": "sess-sync",
            "turn_index": 0,
            "timestamp": u0_ts,
            "response_timestamp_ms": resp_ts,
            "host": "claude",
            "prompt": "Compare Option A and Option B.",
            "response": SUBSTANTIVE_PROPOSAL
        }),
        json!({
            "session_id": "sess-sync",
            "turn_index": 1,
            "timestamp": u1_ts,
            "host": "claude",
            "prompt": "yes"
        }),
    );
    let sync_turns = parse_turns(&sync_jsonl, "claude", true).unwrap();
    assert_eq!(sync_turns.len(), 2);
    assert_eq!(sync_turns[0].timestamp_ms, Some(u0_ts));
    assert_eq!(sync_turns[0].response_timestamp_ms, Some(resp_ts));
    let (sync_prepared, _) = prepare_normalized_turns(
        sync_turns,
        "claude",
        Visibility::Public,
        &opts,
        "root-pub",
        "bot-pub",
        "Peter Wei",
        None,
    );
    assert_eq!(sync_prepared.len(), 3);
    assert_eq!(sync_prepared[0].node.created_at, u0_ts);
    assert_eq!(sync_prepared[1].node.created_at, resp_ts);
    assert_eq!(sync_prepared[2].node.created_at, u1_ts);
}

#[test]
fn turn_assistant_meta_json_and_jcs_id_are_identical_between_case_a_and_case_b() {
    let base_ts = 1_798_360_000_000i64;
    let resp_ts = 1_798_360_020_000i64;
    let next_ts = 1_798_360_040_000i64;

    let make_turns = |followup: &str| {
        vec![
            NormalizedTurn {
                session_id: "sess-jcs-parity".to_owned(),
                turn_index: 7,
                prompt: Some("Compare Option A and Option B for selective capture.".to_owned()),
                response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                timestamp_ms: Some(base_ts),
                response_timestamp_ms: Some(resp_ts),
                host: Some("antigravity".to_owned()),
                modality: Some("voice".to_owned()),
                model: None,
            },
            NormalizedTurn {
                session_id: "sess-jcs-parity".to_owned(),
                turn_index: 8,
                prompt: Some(followup.to_owned()),
                response: None,
                timestamp_ms: Some(next_ts),
                response_timestamp_ms: None,
                host: Some("antigravity".to_owned()),
                modality: Some("voice".to_owned()),
                model: None,
            },
        ]
    };

    let opts = IngestOptions {
        prompts_only: true,
        ..Default::default()
    };
    let (case_a, _) = prepare_normalized_turns(
        make_turns("yes"),
        "antigravity",
        Visibility::Public,
        &opts,
        "root-pub",
        "bot-pub",
        "Peter Wei",
        None,
    );
    let (case_b, _) = prepare_normalized_turns(
        make_turns("yes, start with 1B text"),
        "antigravity",
        Visibility::Public,
        &opts,
        "root-pub",
        "bot-pub",
        "Peter Wei",
        None,
    );

    assert_eq!(case_a.len(), 3);
    assert_eq!(case_b.len(), 3);
    let asst_a = &case_a[1];
    let asst_b = &case_b[1];
    assert_eq!(asst_a.node.kind, NodeKind::TurnAssistant);
    assert_eq!(asst_b.node.kind, NodeKind::TurnAssistant);

    let meta_a_str = asst_a.node.meta_json.as_deref().unwrap();
    let meta_b_str = asst_b.node.meta_json.as_deref().unwrap();
    assert_eq!(
        meta_a_str, meta_b_str,
        "signed TurnAssistant meta_json must be identical between Case A and Case B"
    );
    let meta_a: Value = serde_json::from_str(meta_a_str).unwrap();
    assert!(meta_a.get("selective_capture_reason").is_none());
    assert_eq!(meta_a["session_id"], "sess-jcs-parity");
    assert_eq!(meta_a["turn_index"], 7);
    assert_eq!(meta_a["host"], "antigravity");
    assert_eq!(meta_a["modality"], "voice");

    let id_a = compute_node_id(&asst_a.node, AuthorRole::Bot, meta_a_str);
    let id_b = compute_node_id(&asst_b.node, AuthorRole::Bot, meta_b_str);
    assert_eq!(
        id_a, id_b,
        "TurnAssistant JCS content-addressed ID must stay 100% identical across Case A and Case B"
    );

    let lm_a: Value = serde_json::from_str(&asst_a.local_meta_json).unwrap();
    assert_eq!(lm_a["ui_state"], "canon");
    assert_eq!(lm_a["selective_capture_reason"], "micro_endorse");
    assert!(lm_a.get("context_only").is_none());

    let lm_b: Value = serde_json::from_str(&asst_b.local_meta_json).unwrap();
    assert_eq!(lm_b["ui_state"], "canon");
    assert_eq!(lm_b["context_only"], true);
    assert_eq!(lm_b["selective_capture_reason"], "dialogue_context");
}

#[test]
fn existing_vault_preserves_historical_provenance_label_without_resurrecting_vault_only_turns() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("legacy-label.db");
    let vault =
        stet_vault::v8::Vault::open(&db, stet_vault::store::Key::from_bytes([0x42u8; 32])).unwrap();

    // Seed a historical turn ingested with a prior custom author label, then mark it `vault_only`.
    let turn_json = r#"{"session_id":"sess-legacy-1","turn_index":0,"prompt":"Private journal note that must stay vault_only","timestamp":1766500000000}"#;
    let first_file = dir.path().join("turns.jsonl");
    std::fs::write(&first_file, turn_json).unwrap();

    let first_report = super::execute_ingest(
        &vault,
        Some(super::IngestFormat::Turns),
        Some("antigravity"),
        Visibility::Staged,
        Some(first_file.to_str().unwrap()),
        IngestOptions {
            prompts_only: true,
            provenance_override: Some((AuthorRole::Human, "Legacy Maintainer".into())),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(first_report.ingested_nodes, 1);
    let original_id = first_report.root_node_ids[0].clone();
    vault
        .set_visibility(&original_id, Visibility::VaultOnly)
        .unwrap();

    // Re-ingest the exact same turn with NO explicit provenance_override and NO STET_AUTHOR_NAME.
    // The vault must preserve the historical label so JCS exact-ID dedup hits the existing
    // `vault_only` node instead of minting a resurrected `staged` twin.
    assert_eq!(
        vault.default_ingest_author_label().unwrap().as_deref(),
        Some("Legacy Maintainer")
    );
    let prev = std::env::var_os("STET_AUTHOR_NAME");
    std::env::remove_var("STET_AUTHOR_NAME");
    let second_report = super::execute_ingest(
        &vault,
        Some(super::IngestFormat::Turns),
        Some("antigravity"),
        Visibility::Staged,
        Some(first_file.to_str().unwrap()),
        IngestOptions {
            prompts_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    if let Some(v) = prev {
        std::env::set_var("STET_AUTHOR_NAME", v);
    }

    assert_eq!(
        second_report.ingested_nodes, 0,
        "must not resurrect vault_only turn as a new staged node"
    );
    assert_eq!(second_report.skipped_duplicates, 1);
    let turn_users: Vec<_> = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .filter(|n| n.kind == NodeKind::TurnUser)
        .collect();
    assert_eq!(turn_users.len(), 1);
    assert_eq!(turn_users[0].id, original_id);
    assert_eq!(turn_users[0].visibility, Visibility::VaultOnly);
    vault.close().unwrap();
}

#[test]
fn antigravity_planner_response_and_hermes_attribute_model_to_derived_bot_actor_and_posture() {
    use stet_vault::store::Key;
    use stet_vault::v8::{CognitiveProfileRequest, ProfileScope, RootEntropy, Vault};

    let vault = Vault::open_in_memory_with_entropy(
        Key::from_bytes([0x5a; 32]),
        RootEntropy::from_bytes([0x3c; 32]),
    )
    .unwrap();
    let dir = std::env::temp_dir().join(format!("stet_model_attr_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let transcript_path = dir.join("transcript.jsonl");
    let raw = concat!(
        r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-30T16:40:00Z","content":"<USER_REQUEST>Draft a concise cold DM to Songlin about State-Gated RoPE.</USER_REQUEST>"}"#,
        "\n",
        r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-30T16:40:15Z","model":"gemini-4-neon-xhigh","content":"Here is a draft DM for Songlin:\n\n```text\nHey Songlin —\nI built State-Gated RoPE inspired by FLA and Gated DeltaNet.\nEverything runs inside unmodified FlashAttention at 124M scale.\nWould love your thoughts if you have a spare moment.\n```"}"#,
        "\n",
        r#"{"step_index":2,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-30T16:41:00Z","content":"<USER_REQUEST>drop it</USER_REQUEST>"}"#,
        "\n"
    );
    std::fs::write(&transcript_path, raw).unwrap();

    let report = super::execute_ingest(
        &vault,
        Some(super::IngestFormat::Turns),
        Some("antigravity:test-conv"),
        Visibility::Staged,
        Some(transcript_path.to_str().unwrap()),
        IngestOptions {
            prompts_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(report.ingested_nodes >= 3);

    let asst_nodes: Vec<_> = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .filter(|n| n.kind == NodeKind::TurnAssistant)
        .collect();
    assert_eq!(asst_nodes.len(), 1);
    let meta: serde_json::Value = serde_json::from_str(&asst_nodes[0].meta_json).unwrap();
    assert_eq!(
        meta.get("model").and_then(|v| v.as_str()),
        Some("gemini-4-neon-xhigh")
    );
    assert_eq!(
        meta.get("provenance_label").and_then(|v| v.as_str()),
        Some("stet-ingest:gemini-4-neon-xhigh")
    );

    // Because turn 2 is micro-reject ("drop it"), `gemini-4-neon-xhigh` must immediately show up
    // in `ai_posture_by_model` as `sovereign_skeptical` (1 canon reject vs 0 delegations)!
    let prof = vault
        .get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Own,
            pubkey: None,
        })
        .unwrap();
    let neon = prof
        .ai_posture_by_model
        .get("gemini-4-neon-xhigh")
        .expect("gemini-4-neon-xhigh must appear in ai_posture_by_model");
    assert_eq!(neon.stance_rejected, 1);
    assert_eq!(neon.sample_size, 1);
    assert_eq!(neon.score, 1.0);
    assert_eq!(neon.posture, "sovereign_skeptical");

    // Hermes row pairing preserves model too.
    let hermes_turns = pair_hermes_message_rows(vec![
        HermesMessageRow {
            session_id: "h-mod".to_owned(),
            role: "user".to_owned(),
            content: "Compare both designs.".to_owned(),
            timestamp: Some(json!(1_798_340_000.0)),
            model: Some("Anthropic/Claude-Opus-4-6".to_owned()),
        },
        HermesMessageRow {
            session_id: "h-mod".to_owned(),
            role: "assistant".to_owned(),
            content: SUBSTANTIVE_PROPOSAL.to_owned(),
            timestamp: Some(json!(1_798_340_010.0)),
            model: Some("Anthropic/Claude-Opus-4-6".to_owned()),
        },
    ]);
    assert_eq!(
        hermes_turns[0].model.as_deref(),
        Some("anthropic/claude-opus-4-6")
    );

    let _ = std::fs::remove_dir_all(&dir);
    vault.close().unwrap();
}

#[test]
fn parses_codex_user_prompt_submit_hook_unwraps_ide_context_and_skips_subagents() {
    let payload = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "01a2c80a-51a3-7b00-bb51-905470342f73",
        "turn_id": "01a2c80a-52dc-7ef1-95b7-8f1c2d12c649",
        "cwd": "/Users/example/repo",
        "model": "gpt-5.4",
        "permission_mode": "default",
        "transcript_path": "/Users/example/.codex/sessions/2026/12/31/rollout.jsonl",
        "prompt": "# Context from my IDE setup:\n\n## Active file: src/lib.rs\n\n## My request for Codex:\nKeep the sensor allowlist strict and never log typed letters."
    })
    .to_string();
    let turns = parse_turns(&payload, "codex", true).unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].session_id, "01a2c80a-51a3-7b00-bb51-905470342f73");
    assert_eq!(
        turns[0].prompt.as_deref(),
        Some("Keep the sensor allowlist strict and never log typed letters.")
    );
    assert!(turns[0].response.is_none());
    assert!(turns[0].host.is_none(), "defers to --source-ref fallback");
    assert!(
        turns[0].model.is_none(),
        "prompt-only hook must not trigger bot actor creation"
    );

    // Clipboard/file manifest prefix is also stripped consistently with sync_all.py.
    let manifest_payload = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-codex-2",
        "prompt": "# Files mentioned by the user:\n- foo.rs\n\nExplain why this lock happens."
    })
    .to_string();
    let turns2 = parse_turns(&manifest_payload, "codex", true).unwrap();
    assert_eq!(turns2.len(), 1);
    assert_eq!(
        turns2[0].prompt.as_deref(),
        Some("Explain why this lock happens.")
    );

    // Subagent turns carry `agent_id` and MUST be skipped in hook mode so they never pollute human
    // prompts or consume staged keystroke traces.
    let subagent_payload = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "sess-sub",
        "agent_id": "subagent-1",
        "agent_type": "explorer",
        "prompt": "Internal explorer task"
    })
    .to_string();
    assert!(parse_turns(&subagent_payload, "codex", true)
        .unwrap()
        .is_empty());

    // Non-prompt lifecycle events return empty cleanly.
    let session_start = json!({
        "hook_event_name": "SessionStart",
        "session_id": "sess-start"
    })
    .to_string();
    assert!(parse_turns(&session_start, "codex", true)
        .unwrap()
        .is_empty());
}
