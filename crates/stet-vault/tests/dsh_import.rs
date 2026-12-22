//! DSH turn import (Step 2A) acceptance for `Vault::import_dsh_turn`.
//!
//! One call writes a `dsh_prompt` post authored by the local human actor and a `dsh_response`
//! post authored by the local bot actor (board `dsh`, roots, `canon`, not `vault_only`, stable
//! `dsh:v1:<session>:t<turn>:prompt|response` source references), their first changes with the
//! paragraph projection, and the structural `answers` / `next` Arrows as `canon` facts with the
//! bot as author and `data_json.origin = "dsh_import"`. Everything is one writer transaction, so
//! a conflict at any step leaves nothing behind.
//!
//! Idempotence is addressed through deterministic ids: re-importing the same turn with the same
//! text returns the existing ids and writes nothing; different text or a half-imported pair is
//! `DshImportConflict`. The structural Arrows go through the same active-graph invariants as
//! every other Arrow, so a manual Arrow on a structural slot refuses the import instead of being
//! bypassed, and the public bot rule (proposed only) is untouched.
//!
//! A raw `rusqlite` connection is used only as an external attacker: to remove one half of an
//! imported pair so the partial-pair conflict can be exercised.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stet_vault::store::*;
use tempfile::tempdir;

const KEY_BYTES: [u8; 32] = [0x3d; 32];
const HUMAN: [u8; 32] = [0x11; 32];
const BOT: [u8; 32] = [0x21; 32];

fn key() -> Key {
    Key::from_bytes(KEY_BYTES)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn actor(kind: ActorKind, pubkey: [u8; 32]) -> NewActor {
    NewActor {
        pubkey,
        kind,
        label: format!("{kind:?} actor"),
        parent_pubkey: if kind == ActorKind::Bot {
            Some(HUMAN)
        } else {
            None
        },
        created_at: 1,
    }
}

fn seeded() -> Vault {
    let vault = Vault::open_in_memory(key()).unwrap();
    vault.create_actor(actor(ActorKind::Human, HUMAN)).unwrap();
    vault.create_actor(actor(ActorKind::Bot, BOT)).unwrap();
    vault
}

fn turn(session_id: &str, turn: i64, prompt: &str, response: &str) -> DshTurnImport {
    DshTurnImport {
        session_id: session_id.into(),
        turn,
        prompt_text: prompt.into(),
        response_text: response.into(),
        prompt_event_seqs: vec![turn * 10 + 1],
        response_event_seqs: vec![turn * 10 + 2, turn * 10 + 5],
        prompt_message_ids: vec![format!("msg-p-{turn}")],
        response_message_ids: vec![format!("msg-r-{turn}a"), format!("msg-r-{turn}b")],
        started_at_ms: 1_000 + turn * 1_000,
        ended_at_ms: 1_500 + turn * 1_000,
        outcome: "completed".into(),
        provider: Some("deepseek".into()),
        model: Some("glm-5.4".into()),
        parent_session_id: None,
        extractor_version: "stet-dsh-extractor/1".into(),
        human_pubkey: HUMAN,
        bot_pubkey: BOT,
        imported_at_ms: 9_999,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Counts {
    posts: usize,
    changes: usize,
    nodes: usize,
    edges: usize,
}

fn counts(vault: &Vault) -> Counts {
    let posts = vault.list_posts().unwrap();
    let changes: usize = posts
        .iter()
        .map(|post| vault.list_changes(&post.post_id, None).unwrap().len())
        .sum();
    let nodes: usize = posts
        .iter()
        .map(|post| vault.list_nodes(&post.post_id).unwrap().len())
        .sum();
    Counts {
        posts: posts.len(),
        changes,
        nodes,
        edges: vault.list_edges().unwrap().len(),
    }
}

fn meta(post: &Post) -> Value {
    serde_json::from_str(&post.source_meta_json).unwrap()
}

fn edge(vault: &Vault, edge_id: &str) -> PostEdge {
    vault.get_edge(edge_id).unwrap().unwrap()
}

fn change(post_id: &str, author: [u8; 32], hash_byte: u8, base: Option<i64>) -> NewChange {
    NewChange {
        post_id: post_id.into(),
        author_pubkey: author,
        change_hash: [hash_byte; 32],
        heads: vec![format!("head-{hash_byte}")],
        change_bytes: vec![hash_byte, 1, 2, 3],
        created_at: 20_000,
        base_tx_id: base,
        nodes: None,
    }
}

/// Follow active `next` Arrows from `start` and return the visited posts in order.
fn walk_next(vault: &Vault, start: &str) -> Vec<String> {
    let edges = vault.list_edges().unwrap();
    let mut order = vec![start.to_string()];
    loop {
        let current = order.last().unwrap();
        let next = edges.iter().find(|edge| {
            edge.edge_type == "next"
                && edge.status != EdgeStatus::Pruned
                && &edge.source_post_id == current
        });
        match next {
            Some(edge) if !order.contains(&edge.target_post_id) => {
                order.push(edge.target_post_id.clone())
            }
            _ => break,
        }
    }
    order
}

/// An external attacker removes every row of `post_id` from the file (the store itself never
/// deletes a post; this stands in for a half-written pair).
fn remove_post(path: &std::path::Path, post_id: &str) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(&KEY_BYTES)))
        .unwrap();
    conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
    // post_changes is append-only; lift the trigger for the attack and put it back exactly as it
    // was so the vault still verifies its schema on reopen.
    let trigger: String = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name = 'post_changes_no_delete'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    conn.execute_batch("DROP TRIGGER post_changes_no_delete;")
        .unwrap();
    for table in ["post_edges", "post_nodes", "post_changes"] {
        let column = if table == "post_edges" {
            "source_post_id = ?1 OR target_post_id = ?1"
        } else {
            "post_id = ?1"
        };
        conn.execute(&format!("DELETE FROM {table} WHERE {column}"), [post_id])
            .unwrap();
    }
    conn.execute("DELETE FROM posts WHERE post_id = ?1", [post_id])
        .unwrap();
    conn.execute_batch(&trigger).unwrap();
}

// ---------------------------------------------------------------------------------------------
// Fresh import
// ---------------------------------------------------------------------------------------------

#[test]
fn a_fresh_turn_writes_the_pair_with_facets_nodes_changes_and_canon_arrows() {
    let vault = seeded();
    let input = turn(
        "sess_a",
        0,
        "  First paragraph.\r\n\r\nSecond paragraph.\n\n\n\nThird.\n",
        "  Sure,\nhere is the answer.  ",
    );
    let result = vault.import_dsh_turn(input.clone()).unwrap();
    assert!(!result.already_imported);
    assert_eq!(
        result.next_edge_ids.len(),
        1,
        "a first turn has no chain arrow"
    );
    for id in [
        &result.prompt_post_id,
        &result.response_post_id,
        &result.answer_edge_id,
        &result.next_edge_ids[0],
    ] {
        assert_eq!(
            id.len(),
            34,
            "{id} has the host's `<prefix>_<32 hex>` shape"
        );
    }
    assert!(result.prompt_post_id.starts_with("p_"));
    assert!(result.response_post_id.starts_with("p_"));
    assert!(result.answer_edge_id.starts_with("e_"));

    // The prompt: the human's message, a root on the dsh board, canon, exportable, with the
    // stable source reference and the full turn metadata.
    let prompt = vault.get_post(&result.prompt_post_id).unwrap().unwrap();
    assert_eq!(prompt.parent_post_id, None);
    assert_eq!(prompt.author_pubkey, HUMAN);
    assert_eq!(prompt.board, "dsh");
    assert_eq!(prompt.visibility, Visibility::Canon);
    assert!(!prompt.vault_only);
    assert_eq!(prompt.created_at, input.started_at_ms);
    assert_eq!(prompt.role, PostRole::DshPrompt);
    assert_eq!(prompt.canonical_key, None);
    assert_eq!(prompt.data_json, "{}");
    assert_eq!(
        prompt.source_ref.as_deref(),
        Some("dsh:v1:sess_a:t0:prompt")
    );
    let prompt_text = "First paragraph.\n\nSecond paragraph.\n\n\n\nThird.";
    let prompt_hash = sha256_hex(prompt_text.as_bytes());
    assert_eq!(
        meta(&prompt),
        json!({
            "session_id": "sess_a",
            "turn": 0,
            "part": "prompt",
            "event_seqs": [1],
            "message_ids": ["msg-p-0"],
            "started_at_ms": input.started_at_ms,
            "ended_at_ms": input.ended_at_ms,
            "outcome": "completed",
            "provider": "deepseek",
            "model": "glm-5.4",
            "parent_session_id": null,
            "extractor_version": "stet-dsh-extractor/1",
            "content_hash": prompt_hash,
            "imported_at_ms": input.imported_at_ms,
        })
    );

    // The response: the bot's message — never attributed to the human.
    let response = vault.get_post(&result.response_post_id).unwrap().unwrap();
    assert_eq!(response.parent_post_id, None);
    assert_eq!(response.author_pubkey, BOT);
    assert_eq!(response.board, "dsh");
    assert_eq!(response.visibility, Visibility::Canon);
    assert!(!response.vault_only);
    assert_eq!(response.created_at, input.ended_at_ms);
    assert_eq!(response.role, PostRole::DshResponse);
    assert_eq!(
        response.source_ref.as_deref(),
        Some("dsh:v1:sess_a:t0:response")
    );
    let response_text = "Sure,\nhere is the answer.";
    assert_eq!(
        meta(&response),
        json!({
            "session_id": "sess_a",
            "turn": 0,
            "part": "response",
            "event_seqs": [2, 5],
            "message_ids": ["msg-r-0a", "msg-r-0b"],
            "started_at_ms": input.started_at_ms,
            "ended_at_ms": input.ended_at_ms,
            "outcome": "completed",
            "provider": "deepseek",
            "model": "glm-5.4",
            "parent_session_id": null,
            "extractor_version": "stet-dsh-extractor/1",
            "content_hash": sha256_hex(response_text.as_bytes()),
            "imported_at_ms": input.imported_at_ms,
        })
    );

    // First changes: the prompt through the human path, the response as the bot's initial
    // snapshot; SHA-256 change hash over a non-empty, deterministic document.
    let prompt_changes = vault.list_changes(&prompt.post_id, None).unwrap();
    assert_eq!(prompt_changes.len(), 1);
    assert_eq!(prompt_changes[0].tx_id, result.prompt_tx_id);
    assert_eq!(prompt_changes[0].author_pubkey, HUMAN);
    assert_eq!(prompt_changes[0].created_at, input.imported_at_ms);
    let document: Value = serde_json::from_slice(&prompt_changes[0].change_bytes).unwrap();
    assert_eq!(
        document,
        json!({
            "schema": DSH_IMPORT_CHANGE_SCHEMA,
            "op": "importDshTurn",
            "part": "prompt",
            "post_id": prompt.post_id,
            "source_ref": "dsh:v1:sess_a:t0:prompt",
            "session_id": "sess_a",
            "turn": 0,
            "author_pubkey": hex(&HUMAN),
            "text": prompt_text,
            "content_hash": prompt_hash,
            "created_at": input.started_at_ms,
        })
    );
    assert_eq!(
        prompt_changes[0].change_hash.as_slice(),
        Sha256::digest(&prompt_changes[0].change_bytes).as_slice()
    );
    assert_eq!(
        prompt_changes[0].heads_json,
        json!([hex(&prompt_changes[0].change_hash)]).to_string()
    );
    let response_changes = vault.list_changes(&response.post_id, None).unwrap();
    assert_eq!(response_changes.len(), 1);
    assert_eq!(response_changes[0].tx_id, result.response_tx_id);
    assert_eq!(response_changes[0].author_pubkey, BOT);
    let document: Value = serde_json::from_slice(&response_changes[0].change_bytes).unwrap();
    assert_eq!(document["part"], json!("response"));
    assert_eq!(document["author_pubkey"], json!(hex(&BOT)));
    assert_eq!(document["text"], json!(response_text));
    assert_ne!(result.prompt_tx_id, result.response_tx_id);

    // Paragraph projection: blank-line split for the prompt, one node for the response.
    let prompt_nodes = vault.list_nodes(&prompt.post_id).unwrap();
    assert_eq!(
        prompt_nodes
            .iter()
            .map(|node| node.text.as_str())
            .collect::<Vec<_>>(),
        ["First paragraph.", "Second paragraph.", "Third."]
    );
    for (index, node) in prompt_nodes.iter().enumerate() {
        assert_eq!(node.ordinal, index as i64);
        assert_eq!(node.kind, NodeKind::Paragraph);
        assert_eq!(node.tx_id, result.prompt_tx_id);
        assert_eq!(node.attribution_json, "[]");
        assert!(node.node_id.starts_with("n_"), "{}", node.node_id);
    }
    assert_ne!(prompt_nodes[0].node_id, prompt_nodes[1].node_id);
    let response_nodes = vault.list_nodes(&response.post_id).unwrap();
    assert_eq!(response_nodes.len(), 1);
    assert_eq!(response_nodes[0].text, response_text);
    assert_eq!(response_nodes[0].kind, NodeKind::Paragraph);
    assert_eq!(response_nodes[0].tx_id, result.response_tx_id);

    // Structural Arrows: canon facts, authored by the bot, marked as import provenance.
    let answers = edge(&vault, &result.answer_edge_id);
    assert_eq!(answers.edge_type, "answers");
    assert_eq!(answers.source_post_id, response.post_id);
    assert_eq!(answers.target_post_id, prompt.post_id);
    assert_eq!(answers.status, EdgeStatus::Canon);
    assert_eq!(answers.author_pubkey, BOT);
    assert_eq!(answers.anchor_node_id, None);
    assert_eq!(answers.created_at, input.ended_at_ms);
    let data: Value = serde_json::from_str(&answers.data_json).unwrap();
    assert_eq!(
        data,
        json!({
            "origin": DSH_IMPORT_EDGE_ORIGIN,
            "session_id": "sess_a",
            "turn": 0,
            "extractor_version": "stet-dsh-extractor/1",
        })
    );
    let pair = edge(&vault, &result.next_edge_ids[0]);
    assert_eq!(pair.edge_type, "next");
    assert_eq!(pair.source_post_id, prompt.post_id);
    assert_eq!(pair.target_post_id, response.post_id);
    assert_eq!(pair.status, EdgeStatus::Canon);
    assert_eq!(pair.author_pubkey, BOT);
    assert_eq!(pair.data_json, answers.data_json);
    assert_eq!(
        counts(&vault),
        Counts {
            posts: 2,
            changes: 2,
            nodes: 4,
            edges: 2
        }
    );

    // Both messages are ordinary exportable posts and the Arrows are canon on the export read.
    let exported: Vec<String> = vault
        .list_posts_for_export()
        .unwrap()
        .into_iter()
        .map(|post| post.post_id)
        .collect();
    assert!(exported.contains(&prompt.post_id));
    assert!(exported.contains(&response.post_id));
    let exported_edges = vault.list_edges_for_export().unwrap();
    assert_eq!(exported_edges.len(), 2);
    assert!(exported_edges
        .iter()
        .all(|edge| edge.status == EdgeStatus::Canon));

    // Afterwards the posts behave like any other: a human edits the prompt on top of the import,
    // and the bot's response is closed to a second bot snapshot.
    vault
        .append_change(change(&prompt.post_id, HUMAN, 7, Some(result.prompt_tx_id)))
        .unwrap();
    assert!(matches!(
        vault.append_bot_initial_change(change(&response.post_id, BOT, 8, None)),
        Err(StoreError::BotSnapshotNotFirst { .. })
    ));
    assert!(matches!(
        vault.append_change(change(
            &response.post_id,
            BOT,
            9,
            Some(result.response_tx_id)
        )),
        Err(StoreError::BotCannotAuthorChange)
    ));
    // A retry after the human edit is still the same import (the hash describes what was
    // imported, not the current body) and never touches the edit.
    let retry = vault.import_dsh_turn(input).unwrap();
    assert!(retry.already_imported);
    assert_eq!(retry.prompt_tx_id, result.prompt_tx_id);
    assert_eq!(retry.answer_edge_id, result.answer_edge_id);
    assert_eq!(vault.list_changes(&prompt.post_id, None).unwrap().len(), 2);
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Idempotence and conflicts
// ---------------------------------------------------------------------------------------------

#[test]
fn reimporting_the_same_turn_is_a_no_op_returning_the_existing_ids() {
    let vault = seeded();
    let input = turn("sess_a", 0, "Hello", "Hi there");
    let first = vault.import_dsh_turn(input.clone()).unwrap();
    let before = counts(&vault);
    assert_eq!(
        before,
        Counts {
            posts: 2,
            changes: 2,
            nodes: 2,
            edges: 2
        }
    );

    // A later retry (different import clock, even different metadata) is the same turn.
    let mut again = input.clone();
    again.imported_at_ms += 5_000;
    again.provider = Some("another-provider".into());
    let second = vault.import_dsh_turn(again).unwrap();
    assert_eq!(
        second,
        DshImportResult {
            already_imported: true,
            ..first.clone()
        }
    );
    assert_eq!(counts(&vault), before, "a retry writes nothing");
    assert_eq!(
        meta(&vault.get_post(&first.prompt_post_id).unwrap().unwrap())["provider"],
        json!("deepseek"),
        "the first import's metadata is not rewritten"
    );

    // A human's standing decision on an import Arrow survives a retry.
    vault
        .set_edge_status(&first.answer_edge_id, &HUMAN, EdgeStatus::Pruned)
        .unwrap();
    let third = vault.import_dsh_turn(input).unwrap();
    assert_eq!(third, second);
    assert_eq!(
        edge(&vault, &first.answer_edge_id).status,
        EdgeStatus::Pruned
    );
    assert_eq!(counts(&vault), before);
    vault.close().unwrap();
}

#[test]
fn different_text_for_an_imported_turn_is_a_conflict_and_writes_nothing() {
    let vault = seeded();
    let input = turn("sess_a", 0, "Hello", "Hi there");
    vault.import_dsh_turn(input.clone()).unwrap();
    let before = counts(&vault);

    let mut changed_prompt = input.clone();
    changed_prompt.prompt_text = "Hello again".into();
    match vault.import_dsh_turn(changed_prompt) {
        Err(StoreError::DshImportConflict { source_ref, reason }) => {
            assert_eq!(source_ref, "dsh:v1:sess_a:t0:prompt");
            assert!(reason.contains("content hash"), "{reason}");
        }
        other => panic!("expected DshImportConflict for the prompt, got {other:?}"),
    }
    let mut changed_response = input.clone();
    changed_response.response_text = "Different answer".into();
    match vault.import_dsh_turn(changed_response) {
        Err(StoreError::DshImportConflict { source_ref, reason }) => {
            assert_eq!(source_ref, "dsh:v1:sess_a:t0:response");
            assert!(reason.contains("content hash"), "{reason}");
        }
        other => panic!("expected DshImportConflict for the response, got {other:?}"),
    }
    assert_eq!(counts(&vault), before, "a conflict writes nothing");

    // Cosmetic extractor differences (BOM, CRLF, outer whitespace) are the same content.
    let mut cosmetic = input.clone();
    cosmetic.prompt_text = "\u{feff}Hello\r\n".into();
    cosmetic.response_text = " Hi there ".into();
    let same = vault.import_dsh_turn(cosmetic).unwrap();
    assert!(same.already_imported);
    assert_eq!(counts(&vault), before);
    vault.close().unwrap();
}

#[test]
fn a_half_imported_pair_is_a_conflict_and_writes_nothing() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("stet.db");
    let vault = Vault::open(&path, key()).unwrap();
    vault.create_actor(actor(ActorKind::Human, HUMAN)).unwrap();
    vault.create_actor(actor(ActorKind::Bot, BOT)).unwrap();
    let input = turn("sess_a", 0, "Hello", "Hi there");
    let first = vault.import_dsh_turn(input.clone()).unwrap();
    vault.close().unwrap();

    // The response half is gone: the import must refuse rather than complete the pair.
    remove_post(&path, &first.response_post_id);
    let vault = Vault::open(&path, key()).unwrap();
    match vault.import_dsh_turn(input.clone()) {
        Err(StoreError::DshImportConflict { source_ref, reason }) => {
            assert_eq!(source_ref, "dsh:v1:sess_a:t0:response");
            assert!(reason.contains("response"), "{reason}");
            assert!(reason.contains("missing"), "{reason}");
        }
        other => panic!("expected DshImportConflict for the missing response, got {other:?}"),
    }
    assert!(vault.get_post(&first.prompt_post_id).unwrap().is_some());
    assert!(vault.get_post(&first.response_post_id).unwrap().is_none());
    assert_eq!(
        counts(&vault),
        Counts {
            posts: 1,
            changes: 1,
            nodes: 1,
            edges: 0
        }
    );
    vault.close().unwrap();

    // The other way round: a turn whose prompt half is gone refuses as well.
    let vault = Vault::open(&path, key()).unwrap();
    let second = vault
        .import_dsh_turn(turn("sess_a", 1, "Second", "Answer"))
        .unwrap();
    vault.close().unwrap();
    remove_post(&path, &second.prompt_post_id);
    let vault = Vault::open(&path, key()).unwrap();
    match vault.import_dsh_turn(turn("sess_a", 1, "Second", "Answer")) {
        Err(StoreError::DshImportConflict { source_ref, reason }) => {
            assert_eq!(source_ref, "dsh:v1:sess_a:t1:prompt");
            assert!(reason.contains("missing"), "{reason}");
        }
        other => panic!("expected DshImportConflict for the missing prompt, got {other:?}"),
    }
    assert!(vault.get_post(&second.prompt_post_id).unwrap().is_none());
    assert!(vault.get_post(&second.response_post_id).unwrap().is_some());
    assert_eq!(
        counts(&vault),
        Counts {
            posts: 2,
            changes: 2,
            nodes: 2,
            edges: 0
        }
    );
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// The next chain and the active-graph invariants
// ---------------------------------------------------------------------------------------------

#[test]
fn later_turns_chain_next_from_the_previous_imported_response() {
    let vault = seeded();
    let t0 = vault
        .import_dsh_turn(turn("sess_a", 0, "q0", "a0"))
        .unwrap();
    let t1 = vault
        .import_dsh_turn(turn("sess_a", 1, "q1", "a1"))
        .unwrap();
    // Turn 2 was never imported (aborted without visible text, say): the chain skips it.
    let t3 = vault
        .import_dsh_turn(turn("sess_a", 3, "q3", "a3"))
        .unwrap();
    assert_eq!(
        t0.next_edge_ids.len(),
        1,
        "the session's first turn has no predecessor"
    );
    assert_eq!(t1.next_edge_ids.len(), 2);
    assert_eq!(t3.next_edge_ids.len(), 2);

    let chain1 = edge(&vault, &t1.next_edge_ids[1]);
    assert_eq!(chain1.edge_type, "next");
    assert_eq!(chain1.source_post_id, t0.response_post_id);
    assert_eq!(chain1.target_post_id, t1.prompt_post_id);
    assert_eq!(chain1.status, EdgeStatus::Canon);
    assert_eq!(chain1.author_pubkey, BOT);
    let chain3 = edge(&vault, &t3.next_edge_ids[1]);
    assert_eq!(chain3.source_post_id, t1.response_post_id);
    assert_eq!(chain3.target_post_id, t3.prompt_post_id);

    // Linear chain over every imported message, prompt then response, in turn order.
    assert_eq!(
        walk_next(&vault, &t0.prompt_post_id),
        [
            t0.prompt_post_id.clone(),
            t0.response_post_id.clone(),
            t1.prompt_post_id.clone(),
            t1.response_post_id.clone(),
            t3.prompt_post_id.clone(),
            t3.response_post_id.clone(),
        ]
    );
    // Every response answers exactly its own prompt.
    for turn_result in [&t0, &t1, &t3] {
        let answers = edge(&vault, &turn_result.answer_edge_id);
        assert_eq!(answers.source_post_id, turn_result.response_post_id);
        assert_eq!(answers.target_post_id, turn_result.prompt_post_id);
    }
    // Another session is an independent chain.
    let other = vault.import_dsh_turn(turn("sess_b", 7, "x", "y")).unwrap();
    assert_eq!(other.next_edge_ids.len(), 1);
    assert_eq!(
        walk_next(&vault, &other.prompt_post_id),
        [other.prompt_post_id.clone(), other.response_post_id.clone()]
    );
    assert_eq!(counts(&vault).edges, 2 + 3 + 3 + 2);

    // Ids are deterministic across vaults: the same turn derives the same ids in a fresh vault.
    let fresh = seeded();
    assert_eq!(
        fresh
            .import_dsh_turn(turn("sess_a", 0, "q0", "a0"))
            .unwrap(),
        t0
    );
    fresh.close().unwrap();
    vault.close().unwrap();
}

#[test]
fn a_manual_next_on_the_previous_response_refuses_the_turn_until_it_is_pruned() {
    let vault = seeded();
    let t0 = vault
        .import_dsh_turn(turn("sess_a", 0, "q0", "a0"))
        .unwrap();

    // A human's manual `next` leaving the previous response occupies the chain slot.
    vault
        .create_post(NewPost {
            post_id: "p_manual".into(),
            parent_post_id: None,
            author_pubkey: HUMAN,
            board: "stet".into(),
            visibility: Visibility::Canon,
            vault_only: false,
            created_at: 5,
        })
        .unwrap();
    vault
        .create_edge(NewEdge {
            edge_id: "e_manual".into(),
            source_post_id: t0.response_post_id.clone(),
            target_post_id: "p_manual".into(),
            edge_type: "next".into(),
            author_pubkey: HUMAN,
            rationale: String::new(),
            status: None,
            anchor_node_id: None,
            data_json: "{}".into(),
            created_at: 6,
        })
        .unwrap();
    let before = counts(&vault);

    // The import runs the same active-graph invariant and rolls the whole turn back.
    match vault.import_dsh_turn(turn("sess_a", 1, "q1", "a1")) {
        Err(StoreError::EdgeConflict(reason)) => {
            assert!(
                reason.contains("e_manual"),
                "the conflict names the occupant: {reason}"
            )
        }
        other => panic!("expected EdgeConflict naming the manual arrow, got {other:?}"),
    }
    assert_eq!(
        counts(&vault),
        before,
        "nothing of turn 1 survives the rollback"
    );
    assert!(vault
        .list_posts()
        .unwrap()
        .iter()
        .all(|post| post.source_ref.as_deref() != Some("dsh:v1:sess_a:t1:prompt")));

    // Pruning the manual arrow frees the slot; the same import then lands with its chain arrow.
    vault
        .set_edge_status("e_manual", &HUMAN, EdgeStatus::Pruned)
        .unwrap();
    let t1 = vault
        .import_dsh_turn(turn("sess_a", 1, "q1", "a1"))
        .unwrap();
    assert!(!t1.already_imported);
    assert_eq!(t1.next_edge_ids.len(), 2);
    assert_eq!(
        edge(&vault, &t1.next_edge_ids[1]).source_post_id,
        t0.response_post_id
    );
    assert_eq!(counts(&vault).edges, before.edges + 3);

    // The exception is the import path only: a bot still cannot create a canon arrow in public.
    assert!(matches!(
        vault.create_edge(NewEdge {
            edge_id: "e_bot".into(),
            source_post_id: t1.response_post_id.clone(),
            target_post_id: "p_manual".into(),
            edge_type: "echoes".into(),
            author_pubkey: BOT,
            rationale: String::new(),
            status: Some(EdgeStatus::Canon),
            anchor_node_id: None,
            data_json: "{}".into(),
            created_at: 7,
        }),
        Err(StoreError::BotEdgeStatusForbidden { .. })
    ));
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Validation and actor kinds
// ---------------------------------------------------------------------------------------------

#[test]
fn invalid_input_and_wrong_actor_kinds_are_refused_before_any_write() {
    let vault = seeded();
    let mut cases: Vec<(&str, DshTurnImport)> = vec![
        ("blank session id", turn("  ", 0, "q", "a")),
        ("negative turn", turn("s", -1, "q", "a")),
        ("blank prompt", turn("s", 0, "   \n\t", "a")),
        ("blank response", turn("s", 0, "q", "\n")),
        ("blank outcome", {
            let mut input = turn("s", 0, "q", "a");
            input.outcome = " ".into();
            input
        }),
        ("overlong outcome", {
            let mut input = turn("s", 0, "q", "a");
            input.outcome = "x".repeat(65);
            input
        }),
        ("blank provider", {
            let mut input = turn("s", 0, "q", "a");
            input.provider = Some("  ".into());
            input
        }),
        ("blank model", {
            let mut input = turn("s", 0, "q", "a");
            input.model = Some(String::new());
            input
        }),
        ("blank extractor version", {
            let mut input = turn("s", 0, "q", "a");
            input.extractor_version = String::new();
            input
        }),
        ("same actor for both halves", {
            let mut input = turn("s", 0, "q", "a");
            input.bot_pubkey = HUMAN;
            input
        }),
    ];
    let mut clock = turn("s", 0, "q", "a");
    clock.ended_at_ms = clock.started_at_ms - 1;
    cases.push(("end before start", clock));
    let mut clock = turn("s", 0, "q", "a");
    clock.started_at_ms = -5;
    clock.ended_at_ms = -5;
    cases.push(("negative started_at_ms", clock));
    let mut clock = turn("s", 0, "q", "a");
    clock.imported_at_ms = -1;
    cases.push(("negative imported_at_ms", clock));
    let mut seqs = turn("s", 0, "q", "a");
    seqs.response_event_seqs = vec![3, -1];
    cases.push(("negative event seq", seqs));

    for (name, input) in cases {
        assert!(
            matches!(
                vault.import_dsh_turn(input),
                Err(StoreError::InvalidInput(_))
            ),
            "{name}"
        );
    }
    // The stored kind decides, never the caller's word: a bot cannot be the prompt author, a
    // human cannot be the response author, and an unknown actor is not found.
    let mut bot_prompt = turn("s", 0, "q", "a");
    bot_prompt.human_pubkey = BOT;
    assert!(matches!(
        vault.import_dsh_turn(bot_prompt),
        Err(StoreError::InvalidInput(_))
    ));
    let mut human_response = turn("s", 0, "q", "a");
    human_response.bot_pubkey = HUMAN;
    assert!(matches!(
        vault.import_dsh_turn(human_response),
        Err(StoreError::InvalidInput(_))
    ));
    let mut unknown = turn("s", 0, "q", "a");
    unknown.bot_pubkey = [0x99; 32];
    assert!(matches!(
        vault.import_dsh_turn(unknown),
        Err(StoreError::ActorNotFound(_))
    ));
    assert_eq!(
        counts(&vault),
        Counts {
            posts: 0,
            changes: 0,
            nodes: 0,
            edges: 0
        }
    );
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Board isolation (Step 2B)
// ---------------------------------------------------------------------------------------------

#[test]
fn imported_turns_stay_out_of_the_global_taste_corpus_but_remain_exported_to_the_agent() {
    let vault = seeded();
    let imported = vault
        .import_dsh_turn(turn("sess_a", 0, "What is grace?", "Grace is unearned."))
        .unwrap();

    // The pair sits on the dsh board with paragraph nodes, so a naive global pass would see it.
    for post_id in [&imported.prompt_post_id, &imported.response_post_id] {
        let post = vault.get_post(post_id).unwrap().unwrap();
        assert_eq!(post.board, DSH_BOARD);
        assert!(!vault.list_nodes(post_id).unwrap().is_empty());
    }
    let global = vault.load_taste_corpus("global", "").unwrap();
    assert!(
        global
            .iter()
            .all(|doc| doc.post_id != imported.prompt_post_id
                && doc.post_id != imported.response_post_id),
        "the model's conversation never enters the author's taste corpus"
    );
    assert_eq!(
        vault
            .analyze_taste_corpus("global", "")
            .unwrap()
            .corpus
            .document_count,
        0
    );

    // An explicit project scope for the import board is the opt-in.
    let dsh_board = vault.load_taste_corpus("project", DSH_BOARD).unwrap();
    assert_eq!(dsh_board.len(), 2);

    // The export projection (what `agentState` serves to the DSH read tools) keeps the pair, so
    // later retrieval can find it.
    let exported: Vec<String> = vault
        .list_posts_for_export()
        .unwrap()
        .into_iter()
        .map(|post| post.post_id)
        .collect();
    assert!(exported.contains(&imported.prompt_post_id));
    assert!(exported.contains(&imported.response_post_id));
    assert_eq!(vault.list_edges_for_export().unwrap().len(), 2);
    vault.close().unwrap();
}
