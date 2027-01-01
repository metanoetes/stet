//! Integration tests for cross-batch `--prompts-only` session threading (`causal.replies_to`),
//! fail-closed `vault_only` visibility isolation, hook-vs-backfill `TurnUser` deduplication with
//! immutable BIP-340 signature preservation, and read-time `prompt_quotes` deduplication.

use serde_json::{json, Value};

use stet_vault::store::Key;
use stet_vault::v8::signing::{verify_arrow_signature, verify_node_signature};
use stet_vault::v8::{
    ArrowRole, ArrowStatus, ArrowType, AuthorRole, MemeWebQueryRequest, NewArrow, NewNode,
    NodeKind, PreparedTurnNode, RootEntropy, SessionTurnsRequest, SetOffTheRecordRequest,
    TopicBriefRequest, Vault, Visibility,
};

const KEY: [u8; 32] = [0x63; 32];
const ENTROPY: [u8; 32] = [0x47; 32];

fn open_mem() -> Vault {
    Vault::open_in_memory_with_entropy(Key::from_bytes(KEY), RootEntropy::from_bytes(ENTROPY))
        .expect("open in-memory v8 vault")
}

#[allow(clippy::too_many_arguments)]
fn make_prompt_turn(
    author_pubkey: &str,
    session_id: &str,
    turn_index: i64,
    source_ref: &str,
    content: &str,
    visibility: Visibility,
    created_at: i64,
    prompt_signal: &str,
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
        local_meta_json: json!({
            "ui_state": "canon",
            "prompt_signal": prompt_signal,
        })
        .to_string(),
        replies_to_prev_in_session: true,
        session_key: session_id.to_owned(),
    }
}

#[test]
fn sequential_single_turn_prompts_only_threads_across_calls_without_self_loops() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let base_ts = 1_766_500_000_000i64;

    // 1. First single-turn live hook capture (substantive prompt).
    let (r1, n1, a1, dup1, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-thread-1",
            0,
            "antigravity",
            "Explain how RFC 8785 sorts UTF-16 object keys.",
            Visibility::Staged,
            base_ts,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n1, 1);
    assert_eq!(a1, 0);
    assert_eq!(dup1, 0);
    let id1 = r1[0].clone();

    // 2. Second single-turn live hook capture (micro prompt `"drop it"`).
    let (r2, n2, a2, dup2, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-thread-1",
            0,
            "antigravity",
            "drop it",
            Visibility::Staged,
            base_ts + 5_000,
            "micro",
        )])
        .unwrap();
    assert_eq!(n2, 1);
    assert_eq!(a2, 1);
    assert_eq!(dup2, 0);
    let id2 = r2[0].clone();

    // 3. Interleaved turn in a different session MUST NOT link into `"s-thread-1"`.
    let (r_other, n_other, a_other, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-other",
            0,
            "antigravity",
            "Unrelated session prompt.",
            Visibility::Staged,
            base_ts + 7_000,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n_other, 1);
    assert_eq!(a_other, 0);
    let id_other = r_other[0].clone();

    // 4. Third single-turn live hook capture in `"s-thread-1"` chains onto micro turn `id2`.
    let (r3, n3, a3, dup3, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-thread-1",
            0,
            "antigravity",
            "Actually, keep the JCS test vectors.",
            Visibility::Staged,
            base_ts + 10_000,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n3, 1);
    assert_eq!(a3, 1);
    assert_eq!(dup3, 0);
    let id3 = r3[0].clone();

    // 5. Replaying turn 1 MUST remain idempotent with zero self-loops or backward arrows.
    let (_, n_rep, a_rep, dup_rep, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-thread-1",
            0,
            "antigravity",
            "Explain how RFC 8785 sorts UTF-16 object keys.",
            Visibility::Staged,
            base_ts,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n_rep, 0);
    assert_eq!(a_rep, 0);
    assert_eq!(dup_rep, 1);

    let reply_arrows: Vec<_> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.role == ArrowRole::Causal && a.arrow_type == ArrowType::RepliesTo)
        .collect();
    assert_eq!(
        reply_arrows.len(),
        2,
        "expected exact 2-hop chain: {reply_arrows:?}"
    );
    assert!(
        reply_arrows.iter().all(|a| a.source_id != a.target_id),
        "must never create self-loops"
    );
    assert!(
        reply_arrows
            .iter()
            .any(|a| a.source_id == id2 && a.target_id == id1),
        "micro prompt `drop it` must reply_to preceding substantive prompt"
    );
    assert!(
        reply_arrows
            .iter()
            .any(|a| a.source_id == id3 && a.target_id == id2),
        "turn 3 must reply_to micro prompt turn 2"
    );
    assert!(
        reply_arrows
            .iter()
            .all(|a| a.source_id != id_other && a.target_id != id_other),
        "distinct session must remain isolated"
    );

    // Every prompt capture keeps `parent_id = None` (JCS-stable across hook vs. backfill) and
    // preserves valid BIP-340 signatures.
    for nid in [&id1, &id2, &id3, &id_other] {
        let node = vault.node(nid).unwrap().expect("node exists");
        assert_eq!(node.parent_id, None);
        assert!(verify_node_signature(&node), "node {nid} signature valid");
    }
    for arrow in &reply_arrows {
        assert!(
            verify_arrow_signature(arrow),
            "arrow {} signature valid",
            arrow.id
        );
    }

    vault.close().unwrap();
}

#[test]
fn fail_closed_vault_only_boundary_blocks_staged_replies_to_and_dedup() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let base_ts = 1_766_510_000_000i64;

    // A. Cross-batch `vault_only` followed by `staged` in the same `session_id`:
    //    `staged` MUST NEVER create a `causal.replies_to` arrow to `vault_only`.
    let (r_vo, n_vo, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-priv",
            0,
            "antigravity",
            "Private vault-only reflection.",
            Visibility::VaultOnly,
            base_ts,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n_vo, 1);
    let vo_id = r_vo[0].clone();

    let (r_st, n_st, a_st, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-priv",
            0,
            "antigravity",
            "Staged follow-up in the same session_id.",
            Visibility::Staged,
            base_ts + 5_000,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n_st, 1);
    assert_eq!(a_st, 0, "staged turn must never link to vault_only turn");
    let st_id = r_st[0].clone();
    assert_eq!(
        vault.effective_visibility(&st_id).unwrap(),
        Some(Visibility::Staged),
        "staged turn must not inherit vault_only"
    );
    assert_eq!(
        vault.effective_visibility(&vo_id).unwrap(),
        Some(Visibility::VaultOnly)
    );

    // B. Interleaved `public -> vault_only -> staged -> public` across calls in `"s-mix"`:
    //    - `vault_only` does NOT link back to `public` (no `vault_only` contamination),
    //    - `staged` does NOT link back to `public` (no silent `Public -> Staged` downgrade!),
    //    - follow-up `public` skips both `vault_only` and `staged` and chains cleanly onto `pub_id`
    //      while keeping BOTH `Public`.
    let (r_pub, _, a_pub, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-mix",
            0,
            "antigravity",
            "Public opening prompt.",
            Visibility::Public,
            base_ts + 10_000,
            "substantive",
        )])
        .unwrap();
    assert_eq!(a_pub, 0);
    let pub_id = r_pub[0].clone();

    let (r_mid_vo, _, a_mid_vo, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-mix",
            0,
            "antigravity",
            "Private mid-session secret.",
            Visibility::VaultOnly,
            base_ts + 15_000,
            "substantive",
        )])
        .unwrap();
    assert_eq!(
        a_mid_vo, 0,
        "vault_only turn must not contaminate public turn"
    );
    let mid_vo_id = r_mid_vo[0].clone();

    let (r_end_st, _, a_end_st, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-mix",
            0,
            "antigravity",
            "Staged closing prompt.",
            Visibility::Staged,
            base_ts + 20_000,
            "substantive",
        )])
        .unwrap();
    assert_eq!(
        a_end_st, 0,
        "staged turn must not link back to public turn and silently downgrade it"
    );
    let end_st_id = r_end_st[0].clone();

    assert_eq!(
        vault.effective_visibility(&pub_id).unwrap(),
        Some(Visibility::Public),
        "Public -> VaultOnly -> Staged must keep pub_id strictly Visibility::Public"
    );
    assert_eq!(
        vault.effective_visibility(&mid_vo_id).unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_eq!(
        vault.effective_visibility(&end_st_id).unwrap(),
        Some(Visibility::Staged)
    );

    let (r_end_pub, _, a_end_pub, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-mix",
            0,
            "antigravity",
            "Public follow-up across vault_only and staged gaps.",
            Visibility::Public,
            base_ts + 25_000,
            "substantive",
        )])
        .unwrap();
    assert_eq!(
        a_end_pub, 1,
        "Public -> VaultOnly -> Public must chain cleanly across the VaultOnly gap"
    );
    let end_pub_id = r_end_pub[0].clone();

    assert_eq!(
        vault.effective_visibility(&pub_id).unwrap(),
        Some(Visibility::Public)
    );
    assert_eq!(
        vault.effective_visibility(&end_pub_id).unwrap(),
        Some(Visibility::Public)
    );
    assert_eq!(
        vault.effective_visibility(&mid_vo_id).unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_eq!(
        vault.effective_visibility(&end_st_id).unwrap(),
        Some(Visibility::Staged)
    );

    let mix_arrows: Vec<_> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.role == ArrowRole::Causal && a.arrow_type == ArrowType::RepliesTo)
        .collect();
    assert_eq!(mix_arrows.len(), 1);
    assert_eq!(mix_arrows[0].source_id, end_pub_id);
    assert_eq!(mix_arrows[0].target_id, pub_id);
    assert!(
        mix_arrows.iter().all(|a| {
            a.source_id != mid_vo_id
                && a.target_id != mid_vo_id
                && a.target_id != vo_id
                && a.source_id != end_st_id
                && a.target_id != end_st_id
        }),
        "no causal.replies_to arrow may cross visibility boundaries"
    );

    // C. Cross-batch `off_the_record` staged turn is also isolated fail-closed.
    let (r_otr, _, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-otr",
            0,
            "antigravity",
            "Marked off the record after capture.",
            Visibility::Staged,
            base_ts + 30_000,
            "substantive",
        )])
        .unwrap();
    let otr_id = r_otr[0].clone();
    vault
        .set_off_the_record(SetOffTheRecordRequest {
            doc_id: otr_id,
            enabled: true,
        })
        .unwrap();

    let (r_after_otr, n_after_otr, a_after_otr, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-otr",
            0,
            "antigravity",
            "Regular staged turn after off-the-record turn.",
            Visibility::Staged,
            base_ts + 35_000,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n_after_otr, 1);
    assert_eq!(
        a_after_otr, 0,
        "staged turn must not link to off_the_record turn"
    );
    assert_eq!(
        vault.effective_visibility(&r_after_otr[0]).unwrap(),
        Some(Visibility::Staged)
    );

    // D. Identical content across `vault_only` and `staged` within 120s MUST NOT silently merge.
    let (_, n_dup_vo, _, dup_vo, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-vis-dedup",
            0,
            "antigravity",
            "Identical phrase across privacy boundary.",
            Visibility::VaultOnly,
            base_ts + 40_000,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n_dup_vo, 1);
    assert_eq!(dup_vo, 0);

    let (_, n_dup_st, a_dup_st, dup_st, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-vis-dedup",
            441,
            "antigravity:/brain",
            "Identical phrase across privacy boundary.",
            Visibility::Staged,
            base_ts + 40_500,
            "substantive",
        )])
        .unwrap();
    assert_eq!(
        n_dup_st, 1,
        "staged turn must never silently merge into a vault_only turn"
    );
    assert_eq!(dup_st, 0);
    assert_eq!(a_dup_st, 0);

    // Identical content across `public` and `staged` within 120s MUST NOT silently merge either.
    let (r_dup_pub, n_dup_pub, _, dup_pub, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-vis-dedup-pub",
            0,
            "antigravity",
            "Identical phrase across public and staged tiers.",
            Visibility::Public,
            base_ts + 45_000,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n_dup_pub, 1);
    assert_eq!(dup_pub, 0);

    let (_, n_dup_pub_st, a_dup_pub_st, dup_pub_st, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-vis-dedup-pub",
            442,
            "antigravity:/brain",
            "Identical phrase across public and staged tiers.",
            Visibility::Staged,
            base_ts + 45_500,
            "substantive",
        )])
        .unwrap();
    assert_eq!(
        n_dup_pub_st, 1,
        "staged turn must never silently merge into a public turn"
    );
    assert_eq!(dup_pub_st, 0);
    assert_eq!(a_dup_pub_st, 0);
    assert_eq!(
        vault.effective_visibility(&r_dup_pub[0]).unwrap(),
        Some(Visibility::Public)
    );

    vault.close().unwrap();
}

#[test]
fn hook_then_backfill_dedups_turn_user_preserves_signature_and_merges_local_meta() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let prompt_text = "Why do consensus protocols separate safety from liveness?";

    // 1. Live `PreInvocation` hook capture (`turn_index = 0`, `source_ref = "antigravity"`, `ts = 1_000_500`).
    let (r_hook, n_hook, a_hook, dup_hook, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s1",
            0,
            "antigravity",
            prompt_text,
            Visibility::Staged,
            1_000_500,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n_hook, 1);
    assert_eq!(a_hook, 0);
    assert_eq!(dup_hook, 0);
    let hook_id = r_hook[0].clone();

    // 2. Seconds later, `Stop` hook / backfill ingests the exact same prompt with richer metadata
    //    (`turn_index = 441`, `source_ref = "antigravity:/brain"`, `ts = 1_000_000`).
    let (r_bf, n_bf, a_bf, dup_bf, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s1",
            441,
            "antigravity:/brain",
            prompt_text,
            Visibility::Staged,
            1_000_000,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n_bf, 0, "backfill must deduplicate against live hook node");
    assert_eq!(a_bf, 0);
    assert!(dup_bf >= 1);
    assert_eq!(r_bf[0], hook_id, "must reuse the existing hook node_id");

    let turn_users: Vec<_> = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .filter(|n| n.kind == NodeKind::TurnUser)
        .collect();
    assert_eq!(turn_users.len(), 1, "expected exactly 1 TurnUser node");

    let node = &turn_users[0];
    assert!(
        verify_node_signature(node),
        "BIP-340 author_sig MUST remain 100% valid after local_meta_json merge"
    );

    // Immutable `meta_json` and `created_at` were NOT mutated.
    assert_eq!(node.created_at, 1_000_500);
    let meta: Value = serde_json::from_str(&node.meta_json).unwrap();
    assert_eq!(meta["source_ref"], "antigravity");
    assert_eq!(meta["turn_index"], 0);

    // Mutable `local_meta_json` recorded the richer backfill metadata.
    let local_meta: Value = serde_json::from_str(&node.local_meta_json).unwrap();
    assert_eq!(local_meta["resolved_turn_index"], 441);
    assert_eq!(local_meta["alt_source_ref"], "antigravity:/brain");

    // 3. Multi-turn backfill containing the deduped turn 441 + a new turn 442 connects
    //    `turn_442 --replies_to--> hook_id` cleanly, and re-running backfill is idempotent!
    let (_, n_bf2, a_bf2, dup_bf2, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s1",
                441,
                "antigravity:/brain",
                prompt_text,
                Visibility::Staged,
                1_000_000,
                "substantive",
            ),
            make_prompt_turn(
                &root_pk,
                "s1",
                442,
                "antigravity:/brain",
                "Now compare Paxos and Raft leader election.",
                Visibility::Staged,
                1_005_000,
                "substantive",
            ),
        ])
        .unwrap();
    assert_eq!(n_bf2, 1);
    assert_eq!(a_bf2, 1);
    assert_eq!(dup_bf2, 1);

    let (_, n_bf3, a_bf3, dup_bf3, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s1",
                441,
                "antigravity:/brain",
                prompt_text,
                Visibility::Staged,
                1_000_000,
                "substantive",
            ),
            make_prompt_turn(
                &root_pk,
                "s1",
                442,
                "antigravity:/brain",
                "Now compare Paxos and Raft leader election.",
                Visibility::Staged,
                1_005_000,
                "substantive",
            ),
        ])
        .unwrap();
    assert_eq!(n_bf3, 0);
    assert_eq!(a_bf3, 0);
    assert_eq!(dup_bf3, 3);

    let reply_arrows: Vec<_> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.role == ArrowRole::Causal && a.arrow_type == ArrowType::RepliesTo)
        .collect();
    assert_eq!(reply_arrows.len(), 1);
    assert_eq!(reply_arrows[0].target_id, hook_id);

    // 4. Legitimate repeated turns from the same transcript (`turn_index = 10` vs `turn_index = 14`)
    //    within 120s MUST NOT be falsely collapsed.
    let (_, n_rep_distinct, _, dup_rep_distinct, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s-repeat",
                10,
                "antigravity:/brain",
                "go",
                Visibility::Staged,
                2_000_000,
                "micro",
            ),
            make_prompt_turn(
                &root_pk,
                "s-repeat",
                14,
                "antigravity:/brain",
                "go",
                Visibility::Staged,
                2_015_000,
                "micro",
            ),
        ])
        .unwrap();
    assert_eq!(n_rep_distinct, 2);
    assert_eq!(dup_rep_distinct, 0);

    vault.close().unwrap();
}

#[test]
fn read_time_prompt_quotes_deduplicates_legacy_session_duplicates_keeping_richest() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let base_ts = 1_766_520_000_000i64;

    // Directly insert pre-existing duplicate `TurnUser` rows (bypassing `ingest_turns_batch_atomic`
    // to simulate legacy duplicates already sitting in an upgraded vault).
    vault
        .insert_node(NewNode {
            id: "legacy-backfill-untraced".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "How does   RFC 8785 canonicalize keys?".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity:/Users/demo/brain",
                    "session_id": "s-legacy",
                    "turn_index": 441,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts,
        })
        .unwrap();

    vault
        .insert_node(NewNode {
            id: "legacy-hook-traced".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "How does rfc 8785\ncanonicalize keys?".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "s-legacy",
                    "turn_index": 0,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                    "trace_root_hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                })
                .to_string(),
            ),
            created_at: base_ts + 500,
        })
        .unwrap();

    // Another legacy duplicate pair (both untraced): richer `turn_index > 0` / `source_ref` wins.
    vault
        .insert_node(NewNode {
            id: "legacy-plain-hook".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "What makes a protocol truly enzymatic?".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "s-legacy",
                    "turn_index": 0,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts + 1_500,
        })
        .unwrap();

    vault
        .insert_node(NewNode {
            id: "legacy-plain-backfill".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "What makes a protocol truly enzymatic?".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity:/Users/demo/brain",
                    "session_id": "s-legacy",
                    "turn_index": 88,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts + 1_000,
        })
        .unwrap();

    // Same RFC 8785 text uttered later (> 120 s) in a DIFFERENT session MUST NOT be collapsed.
    vault
        .insert_node(NewNode {
            id: "distinct-session-rfc".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk,
            parent_id: None,
            span: None,
            content: "How does RFC 8785 canonicalize keys?".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "s-other-session",
                    "turn_index": 1,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts + 300_000,
        })
        .unwrap();

    // 1. Queried `query_meme_web` collapses the two `"s-legacy"` RFC 8785 rows into 1 (preferring
    //    the traced row), while keeping the separate `"s-other-session"` row -> 2 hits total.
    let queried = vault
        .query_meme_web(MemeWebQueryRequest {
            query: Some("RFC 8785".into()),
            include_prompt_quotes: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        queried.prompt_quotes.len(),
        2,
        "expected 1 deduplicated hit for s-legacy + 1 for s-other-session: {:?}",
        queried.prompt_quotes
    );
    let legacy_hit = queried
        .prompt_quotes
        .iter()
        .find(|q| q.session_id.as_deref() == Some("s-legacy"))
        .expect("s-legacy hit present");
    assert_eq!(legacy_hit.node_id, "legacy-hook-traced");
    assert!(legacy_hit.traced, "traced duplicate must win over untraced");

    // 2. Unqueried `query_meme_web` collapses all 5 raw rows into 3 unique `(session_id, text)` hits
    //    and keeps the richer `turn_index=88` backfill row for the untraced enzymatic pair.
    let unqueried = vault
        .query_meme_web(MemeWebQueryRequest {
            query: None,
            include_prompt_quotes: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        unqueried.prompt_quotes.len(),
        3,
        "expected 3 unique prompt quotes across 5 legacy rows: {:?}",
        unqueried.prompt_quotes
    );
    let enzymatic_hit = unqueried
        .prompt_quotes
        .iter()
        .find(|q| q.content.contains("enzymatic"))
        .expect("enzymatic hit present");
    assert_eq!(enzymatic_hit.node_id, "legacy-plain-backfill");

    vault.close().unwrap();
}

#[test]
fn out_of_order_hook_then_full_backfill_avoids_edge_conflict_and_cycles() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let ts = 1_766_530_000_000i64;

    // 1. Out-of-order hook captures Turn 2 first (`ts = T`, `turn_index = 0`).
    let (r_hook, n_hook, a_hook, dup_hook, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-ooo",
            0,
            "antigravity",
            "Turn 2 captured early by hook.",
            Visibility::Staged,
            ts,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n_hook, 1);
    assert_eq!(a_hook, 0);
    assert_eq!(dup_hook, 0);
    let hook_t2_id = r_hook[0].clone();

    // 2. Full backfill ingests `[Turn 1 (ts = T, turn_index = 1), Turn 2 (ts = T, turn_index = 2)]`.
    //    Must succeed with zero `StoreError::EdgeConflict`, zero cycles, and proper deduplication.
    let (r_bf, n_bf, _, dup_bf, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s-ooo",
                1,
                "antigravity:/brain",
                "Turn 1 from full backfill.",
                Visibility::Staged,
                ts,
                "substantive",
            ),
            make_prompt_turn(
                &root_pk,
                "s-ooo",
                2,
                "antigravity:/brain",
                "Turn 2 captured early by hook.",
                Visibility::Staged,
                ts,
                "substantive",
            ),
        ])
        .expect("out-of-order backfill must never fail with StoreError::EdgeConflict");
    assert_eq!(n_bf, 1, "only Turn 1 should be newly inserted");
    assert!(
        dup_bf >= 2,
        "Turn 2 node duplicate and cycle-avoided reverse arrow must both be skipped: {dup_bf}"
    );
    let t1_id = r_bf[0].clone();
    assert_ne!(t1_id, hook_t2_id);

    let turn_users: Vec<_> = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .filter(|n| n.kind == NodeKind::TurnUser)
        .collect();
    assert_eq!(
        turn_users.len(),
        2,
        "expected exactly 2 deduplicated TurnUser nodes"
    );
    for node in &turn_users {
        assert!(
            verify_node_signature(node),
            "node {} signature valid",
            node.id
        );
    }
    let hook_t2 = vault.node(&hook_t2_id).unwrap().unwrap();
    let hook_t2_local: Value = serde_json::from_str(&hook_t2.local_meta_json).unwrap();
    assert_eq!(hook_t2_local["resolved_turn_index"], 2);
    assert_eq!(hook_t2_local["alt_source_ref"], "antigravity:/brain");

    let reply_arrows: Vec<_> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.role == ArrowRole::Causal && a.arrow_type == ArrowType::RepliesTo)
        .collect();
    assert_eq!(
        reply_arrows.len(),
        1,
        "must never contain a 2-cycle: {reply_arrows:?}"
    );
    assert_ne!(reply_arrows[0].source_id, reply_arrows[0].target_id);
    assert!(verify_arrow_signature(&reply_arrows[0]));

    // 3. Replaying the exact same full backfill stays idempotent with zero `EdgeConflict` or extra arrows.
    let (_, n_rep, a_rep, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s-ooo",
                1,
                "antigravity:/brain",
                "Turn 1 from full backfill.",
                Visibility::Staged,
                ts,
                "substantive",
            ),
            make_prompt_turn(
                &root_pk,
                "s-ooo",
                2,
                "antigravity:/brain",
                "Turn 2 captured early by hook.",
                Visibility::Staged,
                ts,
                "substantive",
            ),
        ])
        .expect("replay of out-of-order backfill must stay idempotent");
    assert_eq!(n_rep, 0);
    assert_eq!(a_rep, 0);

    // 4. Turn-index ordering guard: once Turn 2 carries `resolved_turn_index = 2`, a later
    //    backfilled Turn 1 (`turn_index = 1`, same `ts`) never links backwards to Turn 2, so the
    //    subsequent full backfill links `Turn 2 -> Turn 1` in the true forward direction.
    let ts2 = ts + 50_000;
    let (r_h2, _, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-ooo-ord",
            0,
            "antigravity",
            "Ordered Turn 2 early hook.",
            Visibility::Staged,
            ts2,
            "substantive",
        )])
        .unwrap();
    let ord_t2_id = r_h2[0].clone();

    // Resolve `resolved_turn_index = 2` on Turn 2 first.
    let (_, n_res2, a_res2, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-ooo-ord",
            2,
            "antigravity:/brain",
            "Ordered Turn 2 early hook.",
            Visibility::Staged,
            ts2,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n_res2, 0);
    assert_eq!(a_res2, 0);

    // Ingest Turn 1 alone (`turn_index = 1`, same `ts2`): must skip candidate Turn 2 (`2 >= 1`).
    let (r_ord1, n_ord1, a_ord1, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-ooo-ord",
            1,
            "antigravity:/brain",
            "Ordered Turn 1 backfilled later.",
            Visibility::Staged,
            ts2,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n_ord1, 1);
    assert_eq!(
        a_ord1, 0,
        "Turn 1 (turn_index=1) must not link backwards to Turn 2 (resolved_turn_index=2)"
    );
    let ord_t1_id = r_ord1[0].clone();

    // Full backfill `[Turn 1, Turn 2]` now wires `Turn 2 -> Turn 1` forward cleanly, and a
    // single-turn replay of Turn 2 does not add a second outgoing `replies_to` edge.
    let (_, n_ord_bf, a_ord_bf, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s-ooo-ord",
                1,
                "antigravity:/brain",
                "Ordered Turn 1 backfilled later.",
                Visibility::Staged,
                ts2,
                "substantive",
            ),
            make_prompt_turn(
                &root_pk,
                "s-ooo-ord",
                2,
                "antigravity:/brain",
                "Ordered Turn 2 early hook.",
                Visibility::Staged,
                ts2,
                "substantive",
            ),
        ])
        .unwrap();
    assert_eq!(n_ord_bf, 0);
    assert_eq!(a_ord_bf, 1);

    let (_, n_ord_rep, a_ord_rep, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![make_prompt_turn(
            &root_pk,
            "s-ooo-ord",
            2,
            "antigravity:/brain",
            "Ordered Turn 2 early hook.",
            Visibility::Staged,
            ts2,
            "substantive",
        )])
        .unwrap();
    assert_eq!(n_ord_rep, 0);
    assert_eq!(a_ord_rep, 0);

    let ord_arrows: Vec<_> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| {
            a.role == ArrowRole::Causal
                && a.arrow_type == ArrowType::RepliesTo
                && (a.source_id == ord_t1_id
                    || a.source_id == ord_t2_id
                    || a.target_id == ord_t1_id
                    || a.target_id == ord_t2_id)
        })
        .collect();
    assert_eq!(ord_arrows.len(), 1);
    assert_eq!(ord_arrows[0].source_id, ord_t2_id);
    assert_eq!(ord_arrows[0].target_id, ord_t1_id);

    vault.close().unwrap();
}

#[test]
fn mixed_visibility_turn_user_and_turn_assistant_stay_strictly_partitioned() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot_pk = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-ingest")
        .unwrap()
        .pubkey;
    let base_ts = 1_766_540_000_000i64;

    let make_assistant_turn = |session_id: &str,
                               turn_index: i64,
                               content: &str,
                               visibility: Visibility,
                               created_at: i64,
                               local_meta_json: &str| {
        PreparedTurnNode {
            node: NewNode {
                id: String::new(),
                kind: NodeKind::TurnAssistant,
                author_pubkey: bot_pk.clone(),
                parent_id: None,
                span: None,
                content: content.to_owned(),
                visibility,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "source_ref": "antigravity:/brain",
                        "session_id": session_id,
                        "turn_index": turn_index,
                        "host": "antigravity",
                        "provenance_role": "bot",
                        "provenance_label": "stet-ingest",
                        "provenance_source": "actor_signature",
                    })
                    .to_string(),
                ),
                created_at,
            },
            local_meta_json: local_meta_json.to_owned(),
            replies_to_prev_in_session: true,
            session_key: session_id.to_owned(),
        }
    };

    // A. `TurnUser (VaultOnly)` + `TurnAssistant (Staged)` in the same session MUST NOT set
    //    `parent_id` or `replies_to` onto the `VaultOnly` user turn or contaminate `TurnAssistant`.
    let (_, n_a, a_a, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s-vo-u-st-a",
                1,
                "antigravity:/brain",
                "Private vault-only prompt before assistant reply.",
                Visibility::VaultOnly,
                base_ts,
                "substantive",
            ),
            make_assistant_turn(
                "s-vo-u-st-a",
                1,
                "Staged assistant reply must not inherit vault_only.",
                Visibility::Staged,
                base_ts + 1,
                r#"{"ui_state":"canon"}"#,
            ),
        ])
        .unwrap();
    assert_eq!(n_a, 2);
    assert_eq!(
        a_a, 0,
        "Staged TurnAssistant must not link to VaultOnly TurnUser"
    );

    let nodes_a = vault.list_nodes().unwrap();
    let vo_u = nodes_a
        .iter()
        .find(|n| n.content.contains("Private vault-only prompt"))
        .expect("vault_only TurnUser present");
    let st_a = nodes_a
        .iter()
        .find(|n| n.content.contains("Staged assistant reply"))
        .expect("staged TurnAssistant present");
    assert_eq!(
        st_a.parent_id, None,
        "VaultOnly TurnUser must never become parent_id of Staged TurnAssistant"
    );
    assert_eq!(
        vault.effective_visibility(&vo_u.id).unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_eq!(
        vault.effective_visibility(&st_a.id).unwrap(),
        Some(Visibility::Staged)
    );

    // B. `TurnUser (Staged)` + `TurnAssistant (VaultOnly)` in the same session MUST NOT ratchet
    //    the `Staged` `TurnUser` up to `VaultOnly`.
    let (_, n_b, a_b, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s-st-u-vo-a",
                1,
                "antigravity:/brain",
                "Staged human prompt that must not be ratcheted to vault_only.",
                Visibility::Staged,
                base_ts + 10_000,
                "substantive",
            ),
            make_assistant_turn(
                "s-st-u-vo-a",
                1,
                "VaultOnly assistant output isolated from staged prompt.",
                Visibility::VaultOnly,
                base_ts + 10_001,
                r#"{"ui_state":"canon"}"#,
            ),
        ])
        .unwrap();
    assert_eq!(n_b, 2);
    assert_eq!(
        a_b, 0,
        "VaultOnly TurnAssistant must not link to and ratchet Staged TurnUser"
    );

    let nodes_b = vault.list_nodes().unwrap();
    let st_u = nodes_b
        .iter()
        .find(|n| n.content.contains("must not be ratcheted"))
        .expect("staged TurnUser present");
    let vo_a = nodes_b
        .iter()
        .find(|n| n.content.contains("VaultOnly assistant output"))
        .expect("vault_only TurnAssistant present");
    assert_eq!(vo_a.parent_id, None);
    assert_eq!(
        vault.effective_visibility(&st_u.id).unwrap(),
        Some(Visibility::Staged)
    );
    assert_eq!(
        vault.effective_visibility(&vo_a.id).unwrap(),
        Some(Visibility::VaultOnly)
    );

    // C. Interleaved `Staged TurnUser -> VaultOnly TurnAssistant -> Staged TurnUser -> Staged TurnAssistant`
    //    chains the `Staged` partition cleanly while keeping `VaultOnly` isolated.
    let (_, n_c, a_c, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s-interleaved",
                1,
                "antigravity:/brain",
                "Interleaved staged prompt 1.",
                Visibility::Staged,
                base_ts + 20_000,
                "substantive",
            ),
            make_assistant_turn(
                "s-interleaved",
                1,
                "Interleaved vault_only assistant 1.",
                Visibility::VaultOnly,
                base_ts + 20_001,
                r#"{"ui_state":"canon"}"#,
            ),
            make_prompt_turn(
                &root_pk,
                "s-interleaved",
                2,
                "antigravity:/brain",
                "Interleaved staged prompt 2.",
                Visibility::Staged,
                base_ts + 20_002,
                "substantive",
            ),
            make_assistant_turn(
                "s-interleaved",
                2,
                "Interleaved staged assistant 2.",
                Visibility::Staged,
                base_ts + 20_003,
                r#"{"ui_state":"canon"}"#,
            ),
        ])
        .unwrap();
    assert_eq!(n_c, 4);
    assert_eq!(a_c, 2);

    let nodes_c = vault.list_nodes().unwrap();
    let c_u1 = nodes_c
        .iter()
        .find(|n| n.content == "Interleaved staged prompt 1.")
        .unwrap();
    let c_a1_vo = nodes_c
        .iter()
        .find(|n| n.content == "Interleaved vault_only assistant 1.")
        .unwrap();
    let c_u2 = nodes_c
        .iter()
        .find(|n| n.content == "Interleaved staged prompt 2.")
        .unwrap();
    let c_a2 = nodes_c
        .iter()
        .find(|n| n.content == "Interleaved staged assistant 2.")
        .unwrap();
    assert_eq!(c_a1_vo.parent_id, None);
    assert_eq!(c_a2.parent_id.as_deref(), Some(c_u2.id.as_str()));
    assert_eq!(
        vault.effective_visibility(&c_u1.id).unwrap(),
        Some(Visibility::Staged)
    );
    assert_eq!(
        vault.effective_visibility(&c_u2.id).unwrap(),
        Some(Visibility::Staged)
    );
    assert_eq!(
        vault.effective_visibility(&c_a2.id).unwrap(),
        Some(Visibility::Staged)
    );
    assert_eq!(
        vault.effective_visibility(&c_a1_vo.id).unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert!(
        vault
            .list_arrows()
            .unwrap()
            .into_iter()
            .all(|a| a.source_id != c_a1_vo.id && a.target_id != c_a1_vo.id),
        "VaultOnly TurnAssistant must stay completely unlinked from Staged chain"
    );

    // D. Off-the-Record (including non-boolean truthy flag) and shredded `TurnUser` nodes stay
    //    isolated from normal `Staged` `TurnAssistant` nodes in the same session.
    let mut otr_u = make_prompt_turn(
        &root_pk,
        "s-otr-asst",
        1,
        "antigravity:/brain",
        "Off-the-record staged prompt with string flag.",
        Visibility::Staged,
        base_ts + 30_000,
        "substantive",
    );
    otr_u.local_meta_json = json!({"ui_state": "canon", "off_the_record": "yes"}).to_string();
    let (_, n_d, a_d, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            otr_u,
            make_assistant_turn(
                "s-otr-asst",
                1,
                "Normal staged assistant must not attach to OTR user turn.",
                Visibility::Staged,
                base_ts + 30_001,
                r#"{"ui_state":"canon"}"#,
            ),
        ])
        .unwrap();
    assert_eq!(n_d, 2);
    assert_eq!(a_d, 0);

    let mut shredded_u = make_prompt_turn(
        &root_pk,
        "s-shredded-asst",
        1,
        "antigravity:/brain",
        "Shredded staged prompt.",
        Visibility::Staged,
        base_ts + 40_000,
        "substantive",
    );
    shredded_u.local_meta_json = json!({"ui_state": "canon", "shredded": true}).to_string();
    let (_, n_e, a_e, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            shredded_u,
            make_assistant_turn(
                "s-shredded-asst",
                1,
                "Normal staged assistant must not attach to shredded user turn.",
                Visibility::Staged,
                base_ts + 40_001,
                r#"{"ui_state":"canon"}"#,
            ),
        ])
        .unwrap();
    assert_eq!(n_e, 2);
    assert_eq!(a_e, 0);

    vault.close().unwrap();
}

#[test]
fn prompt_quotes_extracts_nested_dsh_session_id_and_deduplicates() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let base_ts = 1_766_550_000_000i64;

    vault
        .insert_node(NewNode {
            id: "dsh-dup-1".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "How does nested dsh session extraction deduplicate quotes?".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "dsh": { "session_id": "dsh-sess-7" },
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts,
        })
        .unwrap();

    // Spaced > 120 s apart inside the same nested `dsh.session_id` so collapsing proves nested
    // session extraction rather than the `±120 s` cross-session broadcast window.
    vault
        .insert_node(NewNode {
            id: "dsh-dup-2".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "How does nested   DSH session extraction deduplicate quotes?".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "dsh": { "session_id": "dsh-sess-7" },
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                    "trace_root_hash": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                })
                .to_string(),
            ),
            created_at: base_ts + 200_000,
        })
        .unwrap();

    // Distinct nested `dsh.session_id` uttered > 120 s later MUST be preserved.
    vault
        .insert_node(NewNode {
            id: "dsh-other-session".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk,
            parent_id: None,
            span: None,
            content: "How does nested dsh session extraction deduplicate quotes?".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "dsh": { "session_id": "dsh-sess-8" },
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts + 500_000,
        })
        .unwrap();

    let resp = vault
        .query_meme_web(MemeWebQueryRequest {
            query: Some("nested dsh session".into()),
            include_prompt_quotes: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        resp.prompt_quotes.len(),
        2,
        "expected 1 deduplicated hit for dsh-sess-7 + 1 for dsh-sess-8: {:?}",
        resp.prompt_quotes
    );
    let sess7 = resp
        .prompt_quotes
        .iter()
        .find(|q| q.session_id.as_deref() == Some("dsh-sess-7"))
        .expect("dsh-sess-7 hit present");
    assert_eq!(sess7.node_id, "dsh-dup-2");
    assert!(sess7.traced);
    let sess8 = resp
        .prompt_quotes
        .iter()
        .find(|q| q.session_id.as_deref() == Some("dsh-sess-8"))
        .expect("dsh-sess-8 hit present");
    assert_eq!(sess8.node_id, "dsh-other-session");

    vault.close().unwrap();
}

#[test]
fn prompt_quotes_filters_english_stopwords_with_pure_stopword_fallback() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let base_ts = 1_766_560_000_000i64;

    vault
        .insert_node(NewNode {
            id: "prompt-helical".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Exploring helical rope insertion for existing transformer models.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "s-ml",
                    "turn_index": 1,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts,
        })
        .unwrap();

    vault
        .insert_node(NewNode {
            id: "prompt-sql-noise".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "INSERT INTO ghosts (id, label) VALUES (1, 'specter');".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "s-sql",
                    "turn_index": 2,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts + 1_000,
        })
        .unwrap();

    vault
        .insert_node(NewNode {
            id: "prompt-stopword-noise".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "We should check what was there with their notes for this.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "s-misc",
                    "turn_index": 3,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts + 2_000,
        })
        .unwrap();

    vault
        .insert_node(NewNode {
            id: "prompt-vault-only-helical".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk,
            parent_id: None,
            span: None,
            content: "Secret helical rope into existing models benchmark.".into(),
            visibility: Visibility::VaultOnly,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "s-secret",
                    "turn_index": 4,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts + 3_000,
        })
        .unwrap();

    // 1. Mixed query drops `"into"` so unrelated SQL prompt `"INSERT INTO ghosts..."` is excluded.
    let mixed = vault
        .query_meme_web(MemeWebQueryRequest {
            query: Some("inserting helical rope into existing models".into()),
            include_prompt_quotes: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        mixed.prompt_quotes.len(),
        1,
        "stopword `into` must not match SQL noise or vault_only prompts: {:?}",
        mixed.prompt_quotes
    );
    assert_eq!(mixed.prompt_quotes[0].node_id, "prompt-helical");

    // 2. Pure-stopword query falls back cleanly to unfiltered terms without panicking or breaking,
    //    while remaining strictly fail-closed on `vault_only`.
    let stopword_only = vault
        .query_meme_web(MemeWebQueryRequest {
            query: Some("into the from".into()),
            include_prompt_quotes: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert!(
        stopword_only
            .prompt_quotes
            .iter()
            .any(|q| q.node_id == "prompt-sql-noise"),
        "pure-stopword query must fall back to unfiltered terms: {:?}",
        stopword_only.prompt_quotes
    );
    assert!(
        stopword_only
            .prompt_quotes
            .iter()
            .all(|q| q.node_id != "prompt-vault-only-helical"),
        "pure-stopword fallback must stay fail-closed on vault_only"
    );

    let single_stopword = vault
        .query_meme_web(MemeWebQueryRequest {
            query: Some("INTO".into()),
            include_prompt_quotes: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(single_stopword.prompt_quotes.len(), 1);
    assert_eq!(single_stopword.prompt_quotes[0].node_id, "prompt-sql-noise");

    vault.close().unwrap();
}

#[test]
fn prompt_quotes_collapses_cross_session_simultaneous_broadcasts_within_window() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let base_ts = 1_766_570_000_000i64;

    // 1. Same prompt broadcast simultaneously across 3 different `session_id`s within 5 seconds:
    //    must collapse to 1 hit, keeping the traced / richest `turn_index` copy (`eee5a8fd`).
    vault
        .insert_node(NewNode {
            id: "bcast-s1".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "How do helical rotary embeddings preserve spectral coherence?".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "28731cc3",
                    "turn_index": 0,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts,
        })
        .unwrap();

    vault
        .insert_node(NewNode {
            id: "bcast-s2-richest".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "How do  helical rotary\nembeddings preserve spectral coherence?".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity:/Users/demo/brain",
                    "session_id": "eee5a8fd",
                    "turn_index": 42,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                    "trace_root_hash": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
                })
                .to_string(),
            ),
            created_at: base_ts + 2_000,
        })
        .unwrap();

    vault
        .insert_node(NewNode {
            id: "bcast-s3".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "HOW DO HELICAL ROTARY EMBEDDINGS PRESERVE SPECTRAL COHERENCE?".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "33a977f1",
                    "turn_index": 0,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts + 5_000,
        })
        .unwrap();

    // 2. Same prompt uttered again 10 minutes later (`> 120_000 ms`) in another session MUST be
    //    preserved as a separate hit.
    vault
        .insert_node(NewNode {
            id: "later-session-repeat".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "How do helical rotary embeddings preserve spectral coherence?".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "later-sess-9",
                    "turn_index": 3,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts + 600_000,
        })
        .unwrap();

    // 3. Untraced 3-way simultaneous broadcast: richer `turn_index > 0` + `source_ref` wins, and a
    //    simultaneous `vault_only` traced copy must neither leak nor suppress the staged winner.
    vault
        .insert_node(NewNode {
            id: "untraced-bcast-1".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Compare Clifford bivector gating against quaternion interpolation.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "fork-a",
                    "turn_index": 0,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts + 10_000,
        })
        .unwrap();

    vault
        .insert_node(NewNode {
            id: "untraced-bcast-2-rich".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Compare Clifford bivector gating against quaternion interpolation.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity:/Users/demo/brain",
                    "session_id": "fork-b",
                    "turn_index": 19,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts + 11_000,
        })
        .unwrap();

    vault
        .insert_node(NewNode {
            id: "untraced-bcast-3".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Compare Clifford bivector gating against quaternion interpolation.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "fork-c",
                    "turn_index": 0,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts + 14_000,
        })
        .unwrap();

    vault
        .insert_node(NewNode {
            id: "bcast-vault-only-traced".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Compare Clifford bivector gating against quaternion interpolation.".into(),
            visibility: Visibility::VaultOnly,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity:/Users/demo/brain/secret",
                    "session_id": "vo-fork",
                    "turn_index": 99,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                    "trace_root_hash": "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
                })
                .to_string(),
            ),
            created_at: base_ts + 11_500,
        })
        .unwrap();

    // 4. Exact `120_000 ms` (`-120 s`) vs `120_001 ms` (`+120.001 s`) boundary across distinct
    //    sessions, positioned on opposite sides of `boundary-base` so each boundary is independent.
    vault
        .insert_node(NewNode {
            id: "boundary-base".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Boundary window check for orthogonal symplectic coupling.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity:/Users/demo/brain",
                    "session_id": "bnd-1",
                    "turn_index": 5,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                    "trace_root_hash": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
                })
                .to_string(),
            ),
            created_at: base_ts + 1_000_000,
        })
        .unwrap();

    vault
        .insert_node(NewNode {
            id: "boundary-at-120s".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Boundary window check for orthogonal symplectic coupling.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "bnd-2",
                    "turn_index": 0,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts + 880_000,
        })
        .unwrap();

    vault
        .insert_node(NewNode {
            id: "boundary-past-120s".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk,
            parent_id: None,
            span: None,
            content: "Boundary window check for orthogonal symplectic coupling.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "bnd-3",
                    "turn_index": 0,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts + 1_120_001,
        })
        .unwrap();

    // Queried: 3-way simultaneous broadcast collapses to 1 (`bcast-s2-richest`), while the
    // 10-minute-later repeat (`later-session-repeat`) is preserved -> 2 hits total.
    let rotary = vault
        .query_meme_web(MemeWebQueryRequest {
            query: Some("helical rotary spectral coherence".into()),
            include_prompt_quotes: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        rotary.prompt_quotes.len(),
        2,
        "expected 1 collapsed broadcast + 1 later repeat (10 min later): {:?}",
        rotary.prompt_quotes
    );
    let rotary_ids: Vec<&str> = rotary
        .prompt_quotes
        .iter()
        .map(|q| q.node_id.as_str())
        .collect();
    assert!(rotary_ids.contains(&"bcast-s2-richest"));
    assert!(rotary_ids.contains(&"later-session-repeat"));
    let winner = rotary
        .prompt_quotes
        .iter()
        .find(|q| q.node_id == "bcast-s2-richest")
        .expect("richest broadcast copy present");
    assert_eq!(winner.session_id.as_deref(), Some("eee5a8fd"));
    assert!(winner.traced);

    // Queried untraced broadcast: collapses to richest `turn_index=19` copy; `vault_only` ignored.
    let bivector = vault
        .query_meme_web(MemeWebQueryRequest {
            query: Some("clifford bivector quaternion interpolation".into()),
            include_prompt_quotes: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        bivector.prompt_quotes.len(),
        1,
        "expected 1 collapsed untraced broadcast hit (excluding vault_only): {:?}",
        bivector.prompt_quotes
    );
    assert_eq!(bivector.prompt_quotes[0].node_id, "untraced-bcast-2-rich");
    assert_eq!(
        bivector.prompt_quotes[0].session_id.as_deref(),
        Some("fork-b")
    );

    // Exact boundary: `<= 120_000 ms` collapses, `120_001 ms` is preserved.
    let boundary = vault
        .query_meme_web(MemeWebQueryRequest {
            query: Some("orthogonal symplectic coupling".into()),
            include_prompt_quotes: Some(true),
            ..Default::default()
        })
        .unwrap();
    let boundary_ids: Vec<&str> = boundary
        .prompt_quotes
        .iter()
        .map(|q| q.node_id.as_str())
        .collect();
    assert_eq!(
        boundary_ids.len(),
        2,
        "expected exact 120s copy collapsed and 120_001ms copy preserved: {:?}",
        boundary.prompt_quotes
    );
    assert!(boundary_ids.contains(&"boundary-base"));
    assert!(boundary_ids.contains(&"boundary-past-120s"));

    // Unqueried browse returns the exact 5 deduplicated hits across all 11 raw rows (excluding
    // the 1 `vault_only` row and collapsing all 5 simultaneous cross-session broadcast duplicates).
    let unqueried = vault
        .query_meme_web(MemeWebQueryRequest {
            query: None,
            include_prompt_quotes: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        unqueried.prompt_quotes.len(),
        5,
        "expected 5 unique prompt quotes across 11 raw rows: {:?}",
        unqueried.prompt_quotes
    );
    assert!(
        unqueried
            .prompt_quotes
            .iter()
            .all(|q| q.node_id != "bcast-vault-only-traced"),
        "vault_only broadcast copy must never leak into unqueried prompt_quotes"
    );

    vault.close().unwrap();
}

#[test]
fn topic_brief_prompt_quotes_filters_as_of_and_excluded_session_before_broadcast_dedup() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let base_ts = 1_766_580_000_000i64;

    // Anchor block so `get_topic_brief` resolves the topic without abstaining while the prompt
    // below matches via lexical substring (`helical` inside `protohelical`).
    vault
        .insert_node(NewNode {
            id: "brief-anchor-block".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Helical geometry notes for spectral coherence.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "essay_block",
                })
                .to_string(),
            ),
            created_at: base_ts,
        })
        .unwrap();

    let prompt_text = "Testing protohelical phase coherence across long horizons.";
    vault
        .insert_node(NewNode {
            id: "brief-prompt-valid".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: prompt_text.into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "s-valid",
                    "turn_index": 0,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                })
                .to_string(),
            ),
            created_at: base_ts,
        })
        .unwrap();

    // Richer simultaneous broadcast copy in the excluded session (`+2s`, traced, `turn_index=42`).
    vault
        .insert_node(NewNode {
            id: "brief-prompt-excluded-rich".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: prompt_text.into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity:/Users/demo/brain",
                    "session_id": "s-excluded",
                    "turn_index": 42,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                    "trace_root_hash": "7777777777777777777777777777777777777777777777777777777777777777",
                })
                .to_string(),
            ),
            created_at: base_ts + 2_000,
        })
        .unwrap();

    // Richer simultaneous broadcast copy created after `as_of` (`+25s`, traced, `turn_index=99`).
    vault
        .insert_node(NewNode {
            id: "brief-prompt-future-rich".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk,
            parent_id: None,
            span: None,
            content: prompt_text.into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity:/Users/demo/brain/future",
                    "session_id": "s-future",
                    "turn_index": 99,
                    "host": "antigravity",
                    "provenance_role": "human",
                    "provenance_label": "Peter Wei",
                    "provenance_source": "prompt_capture",
                    "trace_root_hash": "8888888888888888888888888888888888888888888888888888888888888888",
                })
                .to_string(),
            ),
            created_at: base_ts + 25_000,
        })
        .unwrap();

    // 1. Both `exclude_session_id` and `as_of` active: neither richer broadcast copy may shadow
    //    `brief-prompt-valid`.
    let brief_both = vault
        .get_topic_brief(TopicBriefRequest {
            query: "helical".into(),
            as_of: Some(base_ts + 20_000),
            exclude_session_id: Some("s-excluded".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(!brief_both.abstained);
    assert!(
        brief_both
            .prompt_quotes
            .iter()
            .any(|q| q.node_id == "brief-prompt-valid"),
        "valid earlier copy must survive when richer broadcast copies are excluded or post-as_of: {:?}",
        brief_both.prompt_quotes
    );
    assert!(
        brief_both.prompt_quotes.iter().all(|q| {
            q.node_id != "brief-prompt-excluded-rich" && q.node_id != "brief-prompt-future-rich"
        }),
        "excluded/future broadcast copies must not appear: {:?}",
        brief_both.prompt_quotes
    );

    // 2. `as_of` alone (`+1s` before both richer copies): neither post-`as_of` copy may shadow
    //    `brief-prompt-valid`.
    let brief_as_of = vault
        .get_topic_brief(TopicBriefRequest {
            query: "helical".into(),
            as_of: Some(base_ts + 1_000),
            exclude_session_id: None,
            ..Default::default()
        })
        .unwrap();
    assert!(!brief_as_of.abstained);
    assert!(
        brief_as_of
            .prompt_quotes
            .iter()
            .any(|q| q.node_id == "brief-prompt-valid"),
        "valid earlier copy must survive when richer broadcast copies are post-as_of: {:?}",
        brief_as_of.prompt_quotes
    );
    assert!(
        brief_as_of.prompt_quotes.iter().all(|q| {
            q.node_id != "brief-prompt-excluded-rich" && q.node_id != "brief-prompt-future-rich"
        }),
        "post-as_of broadcast copies must not appear: {:?}",
        brief_as_of.prompt_quotes
    );

    vault.close().unwrap();
}

#[test]
fn turn_index_shift_reingest_dedups_exact_ms_turn_user_while_preserving_same_batch_repeats() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot_pk = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-ingest")
        .unwrap()
        .pubkey;
    let t0 = 1_776_450_000_000i64;

    // 1. Legacy ingest skipped short micro-turn `"train"` so `"so it generates text?"` was
    //    originally stored at `turn_index = 1` (`ts = t0 + 20_000`).
    let (r_old, n_old, _, dup_old, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s-codex-shift",
                0,
                "codex",
                "pull plato corpus from memory-engine-llm",
                Visibility::Staged,
                t0,
                "substantive",
            ),
            make_prompt_turn(
                &root_pk,
                "s-codex-shift",
                1,
                "codex",
                "so it generates text?",
                Visibility::Staged,
                t0 + 20_000,
                "substantive",
            ),
        ])
        .unwrap();
    assert_eq!(n_old, 2);
    assert_eq!(dup_old, 0);
    let old_u0 = r_old[0].clone();
    let old_session = vault
        .get_session_turns("s-codex-shift", 20)
        .expect("old session turns");
    let old_u1 = old_session["nodes"]
        .as_array()
        .expect("nodes array")
        .iter()
        .find(|n| n["content"].as_str() == Some("so it generates text?"))
        .and_then(|n| n["id"].as_str())
        .expect("old_u1 present")
        .to_owned();
    assert_ne!(old_u0, old_u1);

    // 2. Backfill re-ingests the session with newly kept micro-turn `"train"` at `turn_index = 1`
    //    plus a `context_only` `TurnAssistant` before `"so it generates text?"`, shifting its
    //    `turn_index` from `1` -> `2` while keeping exact millisecond `created_at = t0 + 20_000`.
    let asst_between = PreparedTurnNode {
        node: NewNode {
            id: String::new(),
            kind: NodeKind::TurnAssistant,
            author_pubkey: bot_pk.clone(),
            parent_id: None,
            span: None,
            content:
                "Training finished over the imported Plato corpus with whitespace tokenization."
                    .into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "codex",
                    "session_id": "s-codex-shift",
                    "turn_index": 1,
                    "host": "codex",
                    "provenance_role": "bot",
                    "provenance_label": "stet-ingest",
                    "provenance_source": "actor_signature",
                })
                .to_string(),
            ),
            created_at: t0 + 15_000,
        },
        local_meta_json: json!({
            "ui_state": "canon",
            "context_only": true,
            "selective_capture_reason": "dialogue_context",
        })
        .to_string(),
        replies_to_prev_in_session: true,
        session_key: "s-codex-shift".into(),
    };
    let (_, n_bf, a_bf, dup_bf, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s-codex-shift",
                0,
                "codex",
                "pull plato corpus from memory-engine-llm",
                Visibility::Staged,
                t0,
                "substantive",
            ),
            make_prompt_turn(
                &root_pk,
                "s-codex-shift",
                1,
                "codex",
                "train",
                Visibility::Staged,
                t0 + 10_000,
                "micro",
            ),
            asst_between,
            make_prompt_turn(
                &root_pk,
                "s-codex-shift",
                2,
                "codex",
                "so it generates text?",
                Visibility::Staged,
                t0 + 20_000,
                "substantive",
            ),
        ])
        .unwrap();
    // Only `"train"` and `asst_between` are new; both existing `TurnUser`s were reused!
    assert_eq!(n_bf, 2, "must not duplicate turn_index-shifted TurnUser");
    assert_eq!(dup_bf, 2, "both pre-existing TurnUsers must deduplicate");
    assert!(
        a_bf >= 2,
        "expected replies_to edges wired onto reused TurnUsers"
    );

    let session_json = vault
        .get_session_turns("s-codex-shift", 20)
        .expect("get_session_turns");
    let session_nodes = session_json["nodes"].as_array().expect("nodes array");
    let matching_q: Vec<_> = session_nodes
        .iter()
        .filter(|n| n["content"].as_str() == Some("so it generates text?"))
        .collect();
    assert_eq!(
        matching_q.len(),
        1,
        "must have exactly 1 node for 'so it generates text?': {matching_q:?}"
    );
    assert_eq!(matching_q[0]["id"].as_str(), Some(old_u1.as_str()));
    let asst_id = session_nodes
        .iter()
        .find(|n| n["kind"].as_str() == Some("turn_assistant"))
        .and_then(|n| n["id"].as_str())
        .expect("context_only assistant captured");
    let all_arrows = vault.list_arrows().expect("list_arrows");
    assert!(
        all_arrows.iter().any(|a| {
            a.role == ArrowRole::Causal
                && a.arrow_type == ArrowType::RepliesTo
                && a.source_id == old_u1
                && a.target_id == asst_id
        }),
        "reused TurnUser must link replies_to onto the newly inserted TurnAssistant: {all_arrows:?}"
    );

    // 3. Same-millisecond repeated turns within ONE batch (e.g., timestamp-less file fallback)
    //    must STILL both be preserved, and a later turn_index-shifted re-ingest must reuse BOTH
    //    existing nodes cleanly without duplicating either.
    let (_, n_same_ts, _, dup_same_ts, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s-timeless",
                10,
                "codex",
                "go",
                Visibility::Staged,
                t0 + 50_000,
                "micro",
            ),
            make_prompt_turn(
                &root_pk,
                "s-timeless",
                14,
                "codex",
                "go",
                Visibility::Staged,
                t0 + 50_000,
                "micro",
            ),
        ])
        .unwrap();
    assert_eq!(n_same_ts, 2);
    assert_eq!(dup_same_ts, 0);

    let (_, n_same_ts_re, a_same_ts_re, dup_same_ts_re, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s-timeless",
                11,
                "codex",
                "go",
                Visibility::Staged,
                t0 + 50_000,
                "micro",
            ),
            make_prompt_turn(
                &root_pk,
                "s-timeless",
                15,
                "codex",
                "go",
                Visibility::Staged,
                t0 + 50_000,
                "micro",
            ),
        ])
        .unwrap();
    assert_eq!(
        n_same_ts_re, 0,
        "shifted re-ingest must reuse both same-ms turns"
    );
    assert_eq!(
        a_same_ts_re, 0,
        "shifted re-ingest must reuse existing replies_to arrow"
    );
    assert_eq!(dup_same_ts_re, 3);

    vault.close().unwrap();
}

#[test]
fn fuzzy_turn_assistant_dedup_propagates_model_and_get_session_turns_surfaces_stances_and_arrows() {
    let vault = open_mem();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let generic_bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-ingest")
        .unwrap()
        .pubkey;
    let neon_bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-ingest:gemini-4-neon-xhigh")
        .unwrap()
        .pubkey;
    let clf_bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:deepseek-chat")
        .unwrap()
        .pubkey;
    let t0 = 1_776_480_000_000i64;

    let base_prefix = "Here is the revised benchmark architecture comparing Split-K Triton decode kernels against FlashDecoding across batch sizes 1 through 16 with full memory bandwidth accounting.";
    let extended_reply = format!(
        "{base_prefix} Additional section after raising the compaction budget to 6,000 characters."
    );

    let asst_legacy = PreparedTurnNode {
        node: NewNode {
            id: String::new(),
            kind: NodeKind::TurnAssistant,
            author_pubkey: generic_bot.clone(),
            parent_id: None,
            span: None,
            content: base_prefix.into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "s-asst-dedup",
                    "turn_index": 0,
                    "host": "antigravity",
                    "provenance_role": "bot",
                    "provenance_label": "stet-ingest",
                    "provenance_source": "actor_signature",
                })
                .to_string(),
            ),
            created_at: t0 + 5_000,
        },
        local_meta_json: json!({
            "ui_state": "canon",
            "context_only": true,
            "selective_capture_reason": "dialogue_context",
        })
        .to_string(),
        replies_to_prev_in_session: true,
        session_key: "s-asst-dedup".into(),
    };

    // 1. Initial ingest with generic bot and shorter excerpt.
    let (_, n1, _, dup1, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s-asst-dedup",
                0,
                "antigravity",
                "Compare Split-K Triton decode kernels vs FlashDecoding.",
                Visibility::Staged,
                t0,
                "substantive",
            ),
            asst_legacy,
            make_prompt_turn(
                &root_pk,
                "s-asst-dedup",
                1,
                "antigravity",
                "looks great, go ahead with Split-K",
                Visibility::Staged,
                t0 + 10_000,
                "substantive",
            ),
        ])
        .unwrap();
    assert_eq!(n1, 3);
    assert_eq!(dup1, 0);
    let sess1 = vault.get_session_turns("s-asst-dedup", 20).unwrap();
    let sess1_nodes = sess1["nodes"].as_array().unwrap();
    let u0_id = sess1_nodes
        .iter()
        .find(|n| {
            n["content"]
                .as_str()
                .unwrap()
                .starts_with("Compare Split-K")
        })
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let asst0_id = sess1_nodes
        .iter()
        .find(|n| n["kind"] == "turn_assistant")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let u1_id = sess1_nodes
        .iter()
        .find(|n| n["content"].as_str().unwrap().starts_with("looks great"))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. Re-ingest the exact same turn with model-attributed bot (`gemini-4-neon-xhigh`) AND
    //    longer compacted body (prefix match) + `turn_index` shift. Must fuzzy-dedup onto
    //    `asst0_id`, propagate `resolved_model` into `local_meta_json`, and keep BIP-340 valid!
    let asst_modeled_extended = PreparedTurnNode {
        node: NewNode {
            id: String::new(),
            kind: NodeKind::TurnAssistant,
            author_pubkey: neon_bot.clone(),
            parent_id: None,
            span: None,
            content: extended_reply.clone(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "s-asst-dedup",
                    "turn_index": 2,
                    "host": "antigravity",
                    "model": "gemini-4-neon-xhigh",
                    "provenance_role": "bot",
                    "provenance_label": "stet-ingest:gemini-4-neon-xhigh",
                    "provenance_source": "actor_signature",
                })
                .to_string(),
            ),
            created_at: t0 + 5_000,
        },
        local_meta_json: json!({
            "ui_state": "canon",
            "context_only": true,
            "selective_capture_reason": "dialogue_context",
        })
        .to_string(),
        replies_to_prev_in_session: true,
        session_key: "s-asst-dedup".into(),
    };
    let (_, n2, _, dup2, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            make_prompt_turn(
                &root_pk,
                "s-asst-dedup",
                0,
                "antigravity",
                "Compare Split-K Triton decode kernels vs FlashDecoding.",
                Visibility::Staged,
                t0,
                "substantive",
            ),
            asst_modeled_extended,
            make_prompt_turn(
                &root_pk,
                "s-asst-dedup",
                1,
                "antigravity",
                "looks great, go ahead with Split-K",
                Visibility::Staged,
                t0 + 10_000,
                "substantive",
            ),
        ])
        .unwrap();
    assert_eq!(n2, 0, "re-ingest must not create duplicate TurnAssistant");
    assert!(dup2 >= 3, "expected all 3 turns deduplicated: dup2={dup2}");
    let sess2 = vault.get_session_turns("s-asst-dedup", 20).unwrap();
    assert_eq!(
        sess2["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["kind"] == "turn_assistant")
            .count(),
        1,
        "must have exactly 1 TurnAssistant after fuzzy re-ingest"
    );

    let persisted_asst = vault.node(&asst0_id).unwrap().expect("asst0 exists");
    assert!(verify_node_signature(&persisted_asst));
    let lm: Value = serde_json::from_str(&persisted_asst.local_meta_json).unwrap();
    assert_eq!(
        lm["resolved_model"].as_str(),
        Some("gemini-4-neon-xhigh"),
        "fuzzy dedup must merge resolved_model into survivor local_meta_json"
    );

    // 3. Fail-closed privacy boundary: an identical `vault_only` assistant at the same timestamp
    //    MUST NOT fuzzy-dedup against the `staged` assistant and must NEVER leak in session turns.
    let asst_vo = PreparedTurnNode {
        node: NewNode {
            id: String::new(),
            kind: NodeKind::TurnAssistant,
            author_pubkey: neon_bot.clone(),
            parent_id: None,
            span: None,
            content: format!("VAULT_ONLY_SECRET_PREFIX {base_prefix}"),
            visibility: Visibility::VaultOnly,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({
                    "source_ref": "antigravity",
                    "session_id": "s-asst-dedup",
                    "turn_index": 0,
                    "host": "antigravity",
                    "model": "gemini-4-neon-xhigh",
                    "provenance_role": "bot",
                    "provenance_label": "stet-ingest:gemini-4-neon-xhigh",
                    "provenance_source": "actor_signature",
                })
                .to_string(),
            ),
            created_at: t0 + 5_000,
        },
        local_meta_json: json!({"ui_state": "canon", "context_only": true}).to_string(),
        replies_to_prev_in_session: false,
        session_key: "s-asst-dedup".into(),
    };
    let (vo_ids, n_vo, _, dup_vo, _, _) = vault.ingest_turns_batch_atomic(vec![asst_vo]).unwrap();
    assert_eq!(n_vo, 1);
    assert_eq!(dup_vo, 0);
    assert_ne!(vo_ids[0], asst0_id);

    // 4. Add a second assistant + user turn with a high-conf proposed rejection (`0.94`) and
    //    attach a canon human `prefers` arrow on turn 1 (`u1_id -> asst0_id`).
    let (_, n3, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![
            PreparedTurnNode {
                node: NewNode {
                    id: String::new(),
                    kind: NodeKind::TurnAssistant,
                    author_pubkey: neon_bot.clone(),
                    parent_id: None,
                    span: None,
                    content: "I also drafted a 10-tweet thread promoting the benchmark.".into(),
                    visibility: Visibility::Staged,
                    publish_after: None,
                    heads: vec![],
                    meta_json: Some(
                        json!({
                            "source_ref": "antigravity",
                            "session_id": "s-asst-dedup",
                            "turn_index": 2,
                            "host": "antigravity",
                            "model": "gemini-4-neon-xhigh",
                            "provenance_role": "bot",
                            "provenance_label": "stet-ingest:gemini-4-neon-xhigh",
                            "provenance_source": "actor_signature",
                        })
                        .to_string(),
                    ),
                    created_at: t0 + 15_000,
                },
                local_meta_json: json!({"ui_state": "canon", "context_only": true}).to_string(),
                replies_to_prev_in_session: true,
                session_key: "s-asst-dedup".into(),
            },
            make_prompt_turn(
                &root_pk,
                "s-asst-dedup",
                2,
                "antigravity",
                "forget the tweet thread; patch the emails instead",
                Visibility::Staged,
                t0 + 20_000,
                "substantive",
            ),
        ])
        .unwrap();
    assert_eq!(n3, 2);
    let sess3 = vault.get_session_turns("s-asst-dedup", 20).unwrap();
    let sess3_nodes = sess3["nodes"].as_array().unwrap();
    let asst1_id = sess3_nodes
        .iter()
        .find(|n| n["content"].as_str().unwrap().contains("10-tweet thread"))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let u2_id = sess3_nodes
        .iter()
        .find(|n| n["content"].as_str().unwrap().contains("forget the tweet"))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Canon human `prefers` (`u1_id -> asst0_id`)
    vault
        .insert_arrow(NewArrow {
            id: "arr-canon-endorse".into(),
            source_id: u1_id.clone(),
            target_id: asst0_id.clone(),
            role: ArrowRole::Preference,
            arrow_type: ArrowType::Prefers,
            author_pubkey: root_pk.clone(),
            status: ArrowStatus::Canon,
            rationale: Some("human approved Split-K".into()),
            meta_json: None,
            valid_from: t0 + 10_000,
            valid_until: None,
            created_at: t0 + 10_000,
        })
        .unwrap();

    // High-confidence proposed `rejects` (`u2_id -> asst1_id`)
    vault
        .insert_arrow(NewArrow {
            id: "arr-prop-reject".into(),
            source_id: u2_id.clone(),
            target_id: asst1_id.clone(),
            role: ArrowRole::Preference,
            arrow_type: ArrowType::Rejects,
            author_pubkey: clf_bot,
            status: ArrowStatus::Proposed,
            rationale: Some("User explicitly rejected the tweet thread proposal.".into()),
            meta_json: Some(
                json!({
                    "stance_classifier": "llm",
                    "stance": "reject",
                    "confidence": 0.94,
                    "model": "deepseek-chat",
                })
                .to_string(),
            ),
            valid_from: t0 + 20_000,
            valid_until: None,
            created_at: t0 + 20_000,
        })
        .unwrap();

    // 5. `get_session_turns_filtered(compact: true)` surfaces `model`, `human_stance`, and
    //    `tentative_stance` + rationale on both endpoints, with zero `vault_only` leakage.
    let compact = vault
        .get_session_turns_filtered(SessionTurnsRequest {
            session_id: "s-asst-dedup".into(),
            compact: Some(true),
            dedup: Some(true),
            ..Default::default()
        })
        .expect("compact get_session_turns");
    let wire_compact = serde_json::to_string(&compact).unwrap();
    assert!(!wire_compact.contains("VAULT_ONLY_SECRET_PREFIX"));
    assert!(!wire_compact.contains(&vo_ids[0]));

    let turns = compact["nodes"].as_array().expect("nodes array");
    assert_eq!(
        turns.len(),
        5,
        "expected 3 user + 2 assistant turns: {turns:?}"
    );
    let t_u0 = turns.iter().find(|t| t["id"] == u0_id).unwrap();
    assert!(t_u0.get("human_stance").is_none());
    let t_a0 = turns.iter().find(|t| t["id"] == asst0_id).unwrap();
    assert_eq!(t_a0["model"], "gemini-4-neon-xhigh");
    assert_eq!(t_a0["human_stance"], "endorsed");
    assert_eq!(t_a0["stance_peer_id"], u1_id);
    let t_u1 = turns.iter().find(|t| t["id"] == u1_id).unwrap();
    assert_eq!(t_u1["human_stance"], "endorsed");
    assert_eq!(t_u1["stance_peer_id"], asst0_id);

    let t_a1 = turns.iter().find(|t| t["id"] == asst1_id).unwrap();
    assert_eq!(t_a1["model"], "gemini-4-neon-xhigh");
    assert!(
        t_a1.get("human_stance").is_none(),
        "proposed stance must never populate human_stance"
    );
    assert_eq!(t_a1["tentative_stance"], "rejected");
    assert_eq!(t_a1["tentative_stance_peer_id"], u2_id);
    assert_eq!(t_a1["tentative_stance_confidence"], 0.94);
    assert!(t_a1["tentative_stance_rationale"]
        .as_str()
        .is_some_and(|r| r.contains("tweet thread")));

    let t_u2 = turns.iter().find(|t| t["id"] == u2_id).unwrap();
    assert_eq!(t_u2["tentative_stance"], "rejected");
    assert_eq!(t_u2["tentative_stance_peer_id"], asst1_id);

    // 6. `get_session_turns_filtered(compact: false)` returns both `replies_to` and stance arrows.
    let full = vault
        .get_session_turns_filtered(SessionTurnsRequest {
            session_id: "s-asst-dedup".into(),
            compact: Some(false),
            dedup: Some(true),
            ..Default::default()
        })
        .expect("full get_session_turns");
    let wire_full = serde_json::to_string(&full).unwrap();
    assert!(!wire_full.contains("VAULT_ONLY_SECRET_PREFIX"));
    let arrows = full["arrows"].as_array().expect("arrows array");
    assert!(arrows.iter().any(|a| a["id"] == "arr-canon-endorse"));
    assert!(arrows.iter().any(|a| a["id"] == "arr-prop-reject"));
    assert!(arrows.iter().any(|a| a["type"] == "replies_to"));

    vault.close().unwrap();
}
