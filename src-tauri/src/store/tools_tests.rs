// Included into `store::tools` by `include!`. Real SQLite, the app's own migrations, no socket, no Tauri.

use crate::store::{migrate, open_memory, Key};

const D1: &str = "d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1";
const D2: &str = "d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2";
const N1: &str = "n_aaaaaaaaaaaa";
const N2: &str = "n_bbbbbbbbbbbb";
const HUMAN: [u8; 32] = [7; 32];
const AGENT: [u8; 32] = [9; 32];

fn db() -> Connection {
    let conn = open_memory(&Key::random()).unwrap();
    for d in [D1, D2] {
        conn.execute("INSERT INTO docs (doc_id, title, created_ms) VALUES (?1, 't', 1)", [d]).unwrap();
    }
    for (n, d, tx) in [(N1, D1, 1), (N2, D1, 2)] {
        conn.execute("INSERT INTO nodes (node_id, doc_id, born_kind, born_tx) VALUES (?1, ?2, 'init', ?3)", rusqlite::params![n, d, tx]).unwrap();
    }
    conn
}

fn change(conn: &Connection, doc: &str, byte: u8, deps: &[u8]) {
    let hash = [byte; 32];
    conn.execute(
        "INSERT INTO am_changes (hash, doc_id, actor, seq, author, am_time_s, bytes, ingest_ord, ingested_ms)
         VALUES (?1, ?2, ?3, ?4, NULL, 1, ?5, ?6, 1)",
        rusqlite::params![&hash[..], doc, vec![1u8; 16], byte as i64, vec![byte], byte as i64],
    )
    .unwrap();
    for d in deps {
        conn.execute("INSERT INTO am_change_deps (hash, dep_hash) VALUES (?1, ?2)", rusqlite::params![&hash[..], &[*d; 32][..]]).unwrap();
    }
}

fn project(conn: &mut Connection, texts: &[text::Projection]) {
    let heads = text::frontier(conn, D1).unwrap();
    let tx = conn.transaction().unwrap();
    text::upsert_projection(&tx, D1, &heads, texts, 100).unwrap();
    tx.commit().unwrap();
}

fn seeded() -> Connection {
    let mut conn = db();
    change(&conn, D1, 1, &[]);
    project(
        &mut conn,
        &[
            text::Projection {
                node_id: N1.into(),
                text: "# A heading".into(),
                attribution: Some(text::Attribution { human_chars: 11, ai_chars: 0, modified_chars: 0 }),
            },
            text::Projection { node_id: N2.into(), text: "the quick brown fox".into(), attribution: None },
        ],
    );
    conn
}

fn code<T>(r: ToolResult<T>) -> &'static str {
    match r {
        Err(ToolError::Refused(r)) => r.code,
        Err(ToolError::Store(e)) => panic!("store error, not a refusal: {e}"),
        Ok(_) => panic!("expected a refusal"),
    }
}

#[test]
fn every_tool_refuses_a_vault_only_document_before_it_reads_anything() {
    let mut conn = seeded();
    let tx = conn.transaction().unwrap();
    policy::set_vault_only(&tx, D1, true, 2).unwrap();
    tx.commit().unwrap();

    assert_eq!(code(document_with_attribution(&conn, D1)), "vault_only");
    assert_eq!(code(replay_node_lineage(&conn, D1, N1)), "vault_only");
    assert_eq!(code(recent_friction_events(&conn, D1, 10)), "vault_only");
    assert_eq!(code(taste_profile(&conn, D1, 100)), "vault_only");

    let tx = conn.transaction().unwrap();
    let rerequest = NewCardRequest {
        doc_id: D1,
        target_node_id: N1,
        id: "m_aaaaaaaaaaaa",
        idempotency_key: None,
        policy: CardPolicy::author(),
        action: CardAction::Comment { thread_id: None, body: "a note".into() },
    };
    let out = propose_margin_card(&tx, &rerequest, AGENT, 100);
    assert!(matches!(out, Err(ToolError::Refused(Refusal { code: "vault_only", .. }))), "{out:?}");
    drop(tx);
    // Nothing was written by the refused call.
    let rows: i64 = conn.query_row("SELECT COUNT(*) FROM thread_messages", [], |r| r.get(0)).unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn the_document_tool_answers_text_attribution_and_the_frontier() {
    let conn = seeded();
    let out = document_with_attribution(&conn, D1).unwrap();
    assert_eq!(out.doc_id, D1);
    assert_eq!(out.heads, vec![crate::store::wire::hex_encode(&[1u8; 32])]);
    assert!(out.projection_current);
    assert_eq!(out.paragraphs.len(), 2);
    assert_eq!(out.paragraphs[0].kind, "heading", "an ATX marker is what makes a heading; the store keeps no other opinion");
    assert_eq!(out.paragraphs[0].index, 0);
    assert_eq!(out.paragraphs[1].kind, "paragraph");
    assert_eq!(out.paragraphs[0].attribution.unwrap().human_chars, 11);
    // Absent is absent: the second row was projected without counts.
    assert!(out.paragraphs[1].attribution.is_none());
    assert!(out.open_proposals.is_empty());
}

#[test]
fn an_open_proposal_is_reported_stale_against_the_live_frontier_and_the_live_text() {
    let mut conn = seeded();
    let tx = conn.transaction().unwrap();
    proposals::insert(
        &tx,
        &NewProposal {
            proposal_id: "p_aaaaaaaaaaaa".into(),
            thread_id: None,
            doc_id: D1.into(),
            node_id: N2.into(),
            agent_pubkey: AGENT,
            base_heads: vec![crate::store::wire::hex_encode(&[1u8; 32])],
            before_text: "the quick brown fox".into(),
            proposed_text: "the quick brown fox, at speed".into(),
            created_ms: 100,
        },
    )
    .unwrap();
    tx.commit().unwrap();

    let fresh = document_with_attribution(&conn, D1).unwrap();
    assert_eq!(fresh.open_proposals.len(), 1);
    assert!(!fresh.open_proposals[0].stale, "same heads, same text");

    // The document moves, and the projection moves with it: the card is stale on heads.
    change(&conn, D1, 2, &[1]);
    project(&mut conn, &[text::Projection { node_id: N2.into(), text: "the quick brown fox, at speed".into(), attribution: None }]);
    let stale = document_with_attribution(&conn, D1).unwrap();
    assert!(stale.open_proposals[0].stale);
    assert_eq!(stale.open_proposals[0].staleness, Some("heads_changed"));
    assert!(stale.projection_current, "the projection is current; the CARD is what is stale");
}

#[test]
fn a_lineage_read_of_a_paragraph_that_is_gone_answers_rather_than_fails() {
    let mut conn = seeded();
    conn.execute("UPDATE nodes SET end_kind = 'deleted', end_tx = 9 WHERE node_id = ?1", [N2]).unwrap();
    let out = replay_node_lineage(&conn, D1, N2).unwrap();
    assert!(out.lineage.is_empty(), "a deleted paragraph's text is gone; the tool does not pretend otherwise");
    assert_eq!(out.nodes.len(), 1, "and it still answers with the node's own facts");
}

#[test]
fn friction_is_newest_first_and_the_limit_is_clamped() {
    let mut conn = seeded();
    for (i, tx_last) in [(1i64, 5i64), (2, 9), (3, 7)] {
        // `l2_bursts` is unique on (doc_id, tx_first): a burst's span is its identity.
        conn.execute(
            "INSERT INTO l2_bursts (burst_id, doc_id, node_id, tx_first, tx_last, t_start_ms, t_end_ms, close_reason,
                                    chars_ins, chars_del, rewrite_count, stall_ms, high_friction, config_json)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 'pause', 10, 0, 0, 0, 1, '{}')",
            rusqlite::params![i, D1, N1, i, tx_last],
        )
        .unwrap();
    }
    let two = recent_friction_events(&conn, D1, 2).unwrap();
    assert_eq!(two.bursts.iter().map(|b| b.tx_last).collect::<Vec<_>>(), vec![9, 7]);
    let clamped = recent_friction_events(&conn, D1, 5_000).unwrap();
    assert_eq!(clamped.bursts.len(), 3);
}

#[test]
fn the_taste_tool_answers_the_effective_profile() {
    let conn = seeded();
    let out = taste_profile(&conn, D1, 100).unwrap();
    assert_eq!(out.settings.doc_id, D1);
    assert!(out.effective.traits.is_empty());
    assert_eq!(out.settings.doc_scope, "global");
}

#[test]
fn a_comment_card_is_a_thread_message_and_never_a_proposal() {
    let mut conn = seeded();
    let tx = conn.transaction().unwrap();
    let req = NewCardRequest {
        doc_id: D1,
        target_node_id: N1,
        id: "m_aaaaaaaaaaaa",
        idempotency_key: None,
        policy: CardPolicy::author(),
        action: CardAction::Comment { thread_id: None, body: "the heading promises more than it delivers".into() },
    };
    // A comment with no words is refused by name, not stored empty.
    let empty = NewCardRequest {
        doc_id: D1,
        target_node_id: N1,
        id: "m_eeeeeeeeeeee",
        idempotency_key: None,
        policy: CardPolicy::author(),
        action: CardAction::Comment { thread_id: None, body: "   ".into() },
    };
    assert_eq!(
        match propose_margin_card(&tx, &empty, AGENT, 400) {
            Err(ToolError::Refused(r)) => r.code,
            _ => "written",
        },
        "nothing_to_propose"
    );

    let out = propose_margin_card(&tx, &req, AGENT, 500).unwrap();
    assert!(out.written);
    tx.commit().unwrap();

    let proposals: i64 = conn.query_row("SELECT COUNT(*) FROM proposals", [], |r| r.get(0)).unwrap();
    assert_eq!(proposals, 0, "a comment has nothing to apply");
    let threads = proposals::threads_list(&conn, D1).unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].messages[0].body, "the heading promises more than it delivers");
    assert_eq!(threads[0].messages[0].author_pubkey, crate::store::wire::hex_encode(&AGENT));

    // A reply into the same thread needs no target check beyond the thread's own.
    let tx = conn.transaction().unwrap();
    let reply = NewCardRequest {
        doc_id: D1,
        target_node_id: N1,
        id: "m_bbbbbbbbbbbb",
        idempotency_key: None,
        policy: CardPolicy::author(),
        action: CardAction::Comment { thread_id: Some(threads[0].thread_id.clone()), body: "agreed".into() },
    };
    propose_margin_card(&tx, &reply, AGENT, 600).unwrap();
    tx.commit().unwrap();
    assert_eq!(proposals::threads_list(&conn, D1).unwrap()[0].messages.len(), 2);
}

fn edit_into(tx: &Transaction<'_>, id: &str, before: &str, after: &str) -> ToolResult<CardWritten> {
    let heads = text::frontier(tx, D1)?;
    let req = NewCardRequest {
        doc_id: D1,
        target_node_id: N2,
        id,
        idempotency_key: None,
        policy: CardPolicy::author(),
        action: CardAction::InlineEdit {
            before_text: before.into(),
            base_heads: heads,
            proposed_text: after.into(),
            rationale: "tightens the image".into(),
            thread_id: None,
            lineage_ids: vec![],
            burst_ids: vec![],
        },
    };
    propose_margin_card(tx, &req, AGENT, 700)
}

#[test]
fn an_inline_edit_card_is_a_proposal_row_and_its_refusals_are_named() {
    let mut conn = seeded();
    let tx = conn.transaction().unwrap();
    let out = edit_into(&tx, "p_aaaaaaaaaaaa", "the quick brown fox", "the quick brown fox, mid-stride").unwrap();
    assert!(out.written);
    tx.commit().unwrap();
    let rows = proposals::list(&conn, D1).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].resolution, None, "a card is pending until a human clicks");

    // unknown_node: a paragraph that is not there, and one that has ended.
    let tx = conn.transaction().unwrap();
    let gone = NewCardRequest {
        doc_id: D1,
        target_node_id: "n_zzzzzzzzzzzz",
        id: "p_zzzzzzzzzzzz",
        idempotency_key: None,
        policy: CardPolicy::author(),
        action: CardAction::Comment { thread_id: None, body: "x".into() },
    };
    assert!(matches!(propose_margin_card(&tx, &gone, AGENT, 1), Err(ToolError::Refused(Refusal { code: "unknown_node", .. }))));
    tx.commit().unwrap();
    conn.execute("UPDATE nodes SET end_kind = 'deleted', end_tx = 9 WHERE node_id = ?1", [N2]).unwrap();
    let tx = conn.transaction().unwrap();
    assert_eq!(
        match propose_margin_card(&tx, &gone, AGENT, 1) {
            Err(ToolError::Refused(r)) => r.code,
            _ => "written",
        },
        "unknown_node",
        "the target must be a live paragraph"
    );
    tx.rollback().unwrap();

    // stale (text), stale (heads), nothing_to_propose, not_one_paragraph, bad_evidence.
    let mut conn = seeded();
    let tx = conn.transaction().unwrap();
    assert_eq!(code(edit_into(&tx, "p_bbbbbbbbbbbb", "not the text", "x")), "stale");
    assert_eq!(code(edit_into(&tx, "p_bbbbbbbbbbbb", "the quick brown fox", "the quick brown fox")), "nothing_to_propose");
    assert_eq!(code(edit_into(&tx, "p_bbbbbbbbbbbb", "the quick brown fox", "a\n\nb")), "not_one_paragraph");
    tx.rollback().unwrap();

    let tx = conn.transaction().unwrap();
    let bad = NewCardRequest {
        doc_id: D1,
        target_node_id: N2,
        id: "p_cccccccccccc",
        idempotency_key: None,
        policy: CardPolicy::author(),
        action: CardAction::InlineEdit {
            before_text: "the quick brown fox".into(),
            base_heads: text::frontier(&tx, D1).unwrap(),
            proposed_text: "the quick brown vixen".into(),
            rationale: "r".into(),
            thread_id: None,
            lineage_ids: vec!["lin_404".into()],
            burst_ids: vec![],
        },
    };
    assert_eq!(code(propose_margin_card(&tx, &bad, AGENT, 800)), "bad_evidence");
    tx.rollback().unwrap();

    let tx = conn.transaction().unwrap();
    let stale_heads = NewCardRequest {
        doc_id: D1,
        target_node_id: N2,
        id: "p_dddddddddddd",
        idempotency_key: None,
        policy: CardPolicy::author(),
        action: CardAction::InlineEdit {
            before_text: "the quick brown fox".into(),
            base_heads: vec!["f".repeat(64)],
            proposed_text: "the quick brown vixen".into(),
            rationale: "r".into(),
            thread_id: None,
            lineage_ids: vec![],
            burst_ids: vec![],
        },
    };
    assert_eq!(code(propose_margin_card(&tx, &stale_heads, AGENT, 900)), "stale");
    tx.rollback().unwrap();

    // Nothing refused left a row behind: this connection never accepted a card, and every refusal above rolled back.
    assert_eq!(proposals::list(&conn, D1).unwrap().len(), 0);
}

#[test]
fn a_retried_card_is_refused_as_a_duplicate_and_the_first_id_is_named() {
    let mut conn = seeded();
    let tx = conn.transaction().unwrap();
    let req = NewCardRequest {
        doc_id: D1,
        target_node_id: N1,
        id: "m_aaaaaaaaaaaa",
        idempotency_key: Some("sha256-of-the-trigger"),
        policy: CardPolicy::author(),
        action: CardAction::Comment { thread_id: None, body: "a note".into() },
    };
    propose_margin_card(&tx, &req, AGENT, 500).unwrap();
    // The same key again, even with different words: the request was answered once.
    let again = NewCardRequest {
        doc_id: D1,
        target_node_id: N1,
        id: "m_bbbbbbbbbbbb",
        idempotency_key: Some("sha256-of-the-trigger"),
        policy: CardPolicy::author(),
        action: CardAction::Comment { thread_id: None, body: "different words".into() },
    };
    match propose_margin_card(&tx, &again, AGENT, 600) {
        Err(ToolError::Refused(Refusal { code: "duplicate", why })) => assert!(why.contains("m_aaaaaaaaaaaa"), "{why}"),
        other => panic!("{other:?}"),
    }
    tx.commit().unwrap();
    assert_eq!(proposals::threads_list(&conn, D1).unwrap()[0].messages.len(), 1, "the retry wrote nothing");

    // A different document may use the same key: the scope is the document.
    conn.execute("INSERT INTO nodes (node_id, doc_id, born_kind, born_tx) VALUES ('n_cccccccccccc', ?1, 'init', 1)", [D2]).unwrap();
    let tx = conn.transaction().unwrap();
    let other_doc = NewCardRequest {
        doc_id: D2,
        target_node_id: "n_cccccccccccc",
        id: "m_cccccccccccc",
        idempotency_key: Some("sha256-of-the-trigger"),
        policy: CardPolicy::author(),
        action: CardAction::Comment { thread_id: None, body: "elsewhere".into() },
    };
    assert!(propose_margin_card(&tx, &other_doc, AGENT, 700).is_ok());
    tx.commit().unwrap();
}

#[test]
fn a_card_the_profile_does_not_allow_is_refused_by_name() {
    let mut conn = seeded();
    let tx = conn.transaction().unwrap();
    let req = NewCardRequest {
        doc_id: D1,
        target_node_id: N1,
        id: "m_aaaaaaaaaaaa",
        idempotency_key: None,
        policy: CardPolicy {
            recipe: Some(crate::core::recipes::Recipe::UndoFork),
            recipe_allowed: false,
            muted: BTreeSet::new(),
            session_start_ms: 0,
        },
        action: CardAction::Comment { thread_id: None, body: "x".into() },
    };
    assert_eq!(
        match propose_margin_card(&tx, &req, AGENT, 500) {
            Err(ToolError::Refused(r)) => r.code,
            _ => "written",
        },
        "recipe_not_enabled"
    );
    tx.rollback().unwrap();
}

#[test]
fn over_budget_covers_the_three_conditions_one_call_can_see() {
    use crate::core::recipes::Recipe;
    let mut conn = seeded();
    let policy_for = |muted: bool| CardPolicy {
        recipe: Some(Recipe::CutCheck),
        recipe_allowed: true,
        muted: if muted { [Recipe::CutCheck].into_iter().collect() } else { BTreeSet::new() },
        session_start_ms: 0,
    };

    // 1. muted
    let tx = conn.transaction().unwrap();
    let muted = NewCardRequest {
        doc_id: D1,
        target_node_id: N1,
        id: "p_aaaaaaaaaaaa",
        idempotency_key: None,
        policy: policy_for(true),
        action: CardAction::Comment { thread_id: None, body: "x".into() },
    };
    assert_eq!(match propose_margin_card(&tx, &muted, AGENT, 500) { Err(ToolError::Refused(r)) => r.code, _ => "written" }, "over_budget");
    tx.rollback().unwrap();

    // 2. the 90 s cooldown: an agent card written a moment ago
    let tx = conn.transaction().unwrap();
    tx.execute(
        "INSERT INTO proposals (proposal_id, thread_id, doc_id, node_id, agent_pubkey, base_heads, before_text, proposed_text,
                                created_ms, kind, trigger_json, rationale, evidence_json)
         VALUES ('p_tttttttttttt', NULL, ?1, ?2, ?3, '[]', 'a', 'b', ?4, 'comment', '{\"recipe\":\"cut_check\",\"node_id\":\"n_aaaaaaaaaaaa\",\"origin\":\"active\"}', 'r', '{}')",
        rusqlite::params![D1, N1, &AGENT[..], 490],
    )
    .unwrap();
    let cooling = NewCardRequest {
        doc_id: D1,
        target_node_id: N1,
        id: "p_bbbbbbbbbbbb",
        idempotency_key: None,
        policy: policy_for(false),
        action: CardAction::Comment { thread_id: None, body: "x".into() },
    };
    assert_eq!(match propose_margin_card(&tx, &cooling, AGENT, 500) { Err(ToolError::Refused(r)) => r.code, _ => "written" }, "over_budget");
    tx.rollback().unwrap();

    // 3. three unread cards
    let tx = conn.transaction().unwrap();
    for i in 0..3 {
        tx.execute(
            "INSERT INTO proposals (proposal_id, thread_id, doc_id, node_id, agent_pubkey, base_heads, before_text, proposed_text,
                                    created_ms, kind, trigger_json, rationale, evidence_json)
             VALUES (?1, NULL, ?2, ?3, ?4, '[]', 'a', 'b', 1, 'comment', '{\"recipe\":\"cut_check\",\"node_id\":\"n_aaaaaaaaaaaa\",\"origin\":\"active\"}', 'r', '{}')",
            rusqlite::params![format!("p_{i:012}"), D1, N1, &AGENT[..]],
        )
        .unwrap();
    }
    let full = NewCardRequest {
        doc_id: D1,
        target_node_id: N1,
        id: "p_cccccccccccc",
        idempotency_key: None,
        policy: policy_for(false),
        action: CardAction::Comment { thread_id: None, body: "x".into() },
    };
    assert_eq!(match propose_margin_card(&tx, &full, AGENT, 500) { Err(ToolError::Refused(r)) => r.code, _ => "written" }, "over_budget");
    tx.rollback().unwrap();
}

#[test]
fn the_migration_is_at_ten_and_these_tools_need_no_socket() {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate::to_latest(&mut conn).unwrap();
    assert_eq!(migrate::latest_version(), 10);
    let _ = HUMAN;
}
