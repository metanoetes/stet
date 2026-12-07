// Included into `store::proposals` by `include!`, so the tests are addressable as `store::proposals::<name>`.
// Real SQLite (the app's own migrations, in memory); no keychain, no network, no worker, no Automerge: Rust never
// parses the CRDT, so a "change" here is a row with the metadata the webview would have supplied.

use super::changes::{self, NewChange};
use super::{migrate, open_memory, Key, StoreError};
use crate::core::proposals::text_diff;

const D1: &str = "d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1";
const D2: &str = "d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2";
const N1: &str = "n_aaaaaaaaaaaa";
const N2: &str = "n_bbbbbbbbbbbb";
const HUMAN: [u8; 32] = [7; 32];
const AGENT: [u8; 32] = [9; 32];
const P1: &str = "p_aaaaaaaaaaaa";

fn hex(c: char) -> String {
    c.to_string().repeat(64)
}

fn h32(b: u8) -> [u8; 32] {
    [b; 32]
}

fn db() -> Connection {
    let conn = open_memory(&Key::random()).unwrap();
    for d in [D1, D2] {
        conn.execute("INSERT INTO docs (doc_id, title, created_ms) VALUES (?1, 't', 1)", [d]).unwrap();
    }
    for (n, d) in [(N1, D1), (N2, D1)] {
        conn.execute("INSERT INTO nodes (node_id, doc_id, born_kind, born_tx) VALUES (?1, ?2, 'init', 1)", [n, d]).unwrap();
    }
    conn
}

fn run<T>(conn: &mut Connection, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
    let tx = conn.transaction().unwrap();
    let out = f(&tx)?;
    tx.commit().unwrap();
    Ok(out)
}

/// A stored Automerge change: only the metadata Rust ever sees.
fn change(conn: &mut Connection, doc: &str, hash: u8, author: Option<[u8; 32]>, deps: &[u8]) {
    run(conn, |tx| {
        changes::append(
            tx,
            &NewChange {
                doc_id: doc.into(),
                hash: h32(hash),
                actor: vec![1; 16],
                seq: hash as i64,
                author,
                am_time_s: 1,
                deps: deps.iter().map(|d| h32(*d)).collect(),
                bytes: vec![hash],
                ingested_ms: 1,
            },
        )
        .map(|_| ())
    })
    .unwrap();
}

fn new_proposal(id: &str, node: &str, base: &[char]) -> NewProposal {
    NewProposal {
        proposal_id: id.into(),
        thread_id: None,
        doc_id: D1.into(),
        node_id: node.into(),
        agent_pubkey: AGENT,
        base_heads: base.iter().map(|c| hex(*c)).collect(),
        before_text: "the quick fox".into(),
        proposed_text: "the slow fox".into(),
        created_ms: 100,
    }
}

fn propose(conn: &mut Connection, id: &str, node: &str, base: &[char]) {
    run(conn, |tx| insert(tx, &new_proposal(id, node, base))).unwrap();
}

fn resolve_in<'a>(id: &'a str, resolution: Resolution) -> ResolveIn<'a> {
    ResolveIn { proposal_id: id, resolution, final_text: None, change_hash: None, observed_node_text: None, now_ms: 500 }
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn row(conn: &Connection, id: &str) -> ProposalOut {
    load(conn, id).unwrap().unwrap()
}

// The base heads are 0x0a.. ; a change "built on the base" has deps [0x0a].
const BASE: &[char] = &['0'];

fn base_hash_byte() -> u8 {
    0x00
}

/// A proposal whose base head is the 64-char hex of `h32(0x00)`.
fn fresh(conn: &mut Connection) {
    let base = hex('0');
    assert_eq!(base, hex_encode(&h32(base_hash_byte())));
    propose(conn, P1, N1, BASE);
}

// ---------------------------------------------------------------------------- one test per resolution

#[test]
fn accept_records_a_human_authored_change_and_nothing_else() {
    let mut conn = db();
    fresh(&mut conn);
    change(&mut conn, D1, 1, Some(HUMAN), &[0x00]);
    let changes_before = count(&conn, "SELECT count(*) FROM am_changes");

    let req = ResolveIn { change_hash: Some(h32(1)), observed_node_text: Some("the quick fox"), ..resolve_in(P1, Resolution::Accepted) };
    let tx_id = run(&mut conn, |tx| resolve(tx, &req, &HUMAN)).unwrap();

    let p = row(&conn, P1);
    assert_eq!(p.resolution.as_deref(), Some("accepted"));
    assert_eq!(p.final_text, None, "an accept stores no final_text: the document received proposed_text verbatim");
    assert_eq!(p.accepted_change_hash, Some(hex_encode(&h32(1))));
    assert_eq!((p.resolved_tx, p.resolved_ms), (Some(tx_id), Some(500)));
    assert_eq!(count(&conn, "SELECT count(*) FROM am_changes"), changes_before, "resolving appends no change: the webview already did");

    // The L1 row Layer 2 / 3 read: a proposal_resolved row, op accept, before -> proposed, human actor.
    let (kind, op, ins, del, actor): (String, String, String, String, Vec<u8>) = conn
        .query_row("SELECT kind, op_type, inserted, deleted, actor_pubkey FROM l1_events WHERE tx_id = ?1", [tx_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap();
    assert_eq!((kind.as_str(), op.as_str(), ins.as_str(), del.as_str()), ("proposal_resolved", "accept", "the slow fox", "the quick fox"));
    assert_eq!(actor, HUMAN.to_vec(), "the actor is the human; the agent key never appears on an event");
}

#[test]
fn modify_records_both_diffs() {
    let mut conn = db();
    fresh(&mut conn);
    change(&mut conn, D1, 1, Some(HUMAN), &[0x00]);
    let req = ResolveIn {
        change_hash: Some(h32(1)),
        observed_node_text: Some("the quick fox"),
        final_text: Some("the sluggish fox"),
        ..resolve_in(P1, Resolution::Modified)
    };
    let tx_id = run(&mut conn, |tx| resolve(tx, &req, &HUMAN)).unwrap();

    let p = row(&conn, P1);
    assert_eq!(p.resolution.as_deref(), Some("modified"));
    assert_eq!(p.final_text.as_deref(), Some("the sluggish fox"));
    assert_ne!(p.final_text.as_deref(), Some(p.proposed_text.as_str()), "final_text differs from proposed_text");
    assert_eq!(p.accepted_change_hash, Some(hex_encode(&h32(1))));

    // Both diffs are derivable from what is stored, and they are different diffs.
    let wanted = text_diff(&p.before_text, &p.proposed_text);
    let corrected = text_diff(&p.proposed_text, p.final_text.as_deref().unwrap());
    assert_eq!((wanted.removed.as_str(), wanted.inserted.as_str()), ("quick", "slow"));
    assert_eq!((corrected.removed.as_str(), corrected.inserted.as_str()), ("ow", "uggish"));

    // The L1 row carries the correction (proposed -> final): the highest-weight signal Layer 3 reads.
    let (op, ins, del): (String, String, String) = conn
        .query_row("SELECT op_type, inserted, deleted FROM l1_events WHERE tx_id = ?1", [tx_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap();
    assert_eq!((op.as_str(), ins.as_str(), del.as_str()), ("modify", "the sluggish fox", "the slow fox"));
}

#[test]
fn modify_refuses_a_final_text_equal_to_proposed_or_missing() {
    let mut conn = db();
    fresh(&mut conn);
    change(&mut conn, D1, 1, Some(HUMAN), &[0x00]);
    for final_text in [Some("the slow fox"), None] {
        let req = ResolveIn {
            change_hash: Some(h32(1)),
            observed_node_text: Some("the quick fox"),
            final_text,
            ..resolve_in(P1, Resolution::Modified)
        };
        let err = run(&mut conn, |tx| resolve(tx, &req, &HUMAN)).unwrap_err();
        assert!(matches!(err, StoreError::Proposal(ProposalError::ModifyNeedsDifferentText)), "{err:?}");
    }
    assert_eq!(row(&conn, P1).resolution, None);
    // The schema's own CHECK says the same thing, independently.
    let raw = conn.execute(
        "UPDATE proposals SET resolution='modified', resolved_ms=1, final_text=proposed_text, accepted_change_hash=?2 WHERE proposal_id=?1",
        params![P1, &h32(1)[..]],
    );
    assert!(raw.is_err(), "CHECK (resolution = 'modified') = (final_text IS NOT NULL AND final_text <> proposed_text)");
}

#[test]
fn dismiss_writes_no_document_change() {
    let mut conn = db();
    fresh(&mut conn);
    change(&mut conn, D1, 1, Some(HUMAN), &[0x00]);
    let changes_before = count(&conn, "SELECT count(*) FROM am_changes");
    let deps_before = count(&conn, "SELECT count(*) FROM am_change_deps");

    let tx_id = run(&mut conn, |tx| resolve(tx, &resolve_in(P1, Resolution::Dismissed), &HUMAN)).unwrap();

    assert_eq!(count(&conn, "SELECT count(*) FROM am_changes"), changes_before, "no document change");
    assert_eq!(count(&conn, "SELECT count(*) FROM am_change_deps"), deps_before);
    let p = row(&conn, P1);
    assert_eq!((p.resolution.as_deref(), p.accepted_change_hash, p.final_text), (Some("dismissed"), None, None));
    // The rejection event is written, so Layer 2 closes a burst on it and Layer 3 can see "dismiss".
    let (kind, op, ins, del): (String, String, String, String) = conn
        .query_row("SELECT kind, op_type, inserted, deleted FROM l1_events WHERE tx_id = ?1", [tx_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .unwrap();
    assert_eq!((kind.as_str(), op.as_str(), ins.as_str(), del.as_str()), ("proposal_resolved", "dismiss", "", "the slow fox"));
    // A dismiss that names a change is a confused caller, not a dismissal.
    propose(&mut conn, "p_bbbbbbbbbbbb", N2, BASE);
    let confused = ResolveIn { change_hash: Some(h32(1)), ..resolve_in("p_bbbbbbbbbbbb", Resolution::Dismissed) };
    assert!(matches!(
        run(&mut conn, |tx| resolve(tx, &confused, &HUMAN)).unwrap_err(),
        StoreError::Proposal(ProposalError::DismissHasNoChange)
    ));
}

// ---------------------------------------------------------------------------- staleness refusals

#[test]
fn accept_refuses_stale_heads() {
    let mut conn = db();
    fresh(&mut conn);
    // The author kept typing after the proposal was computed: the change that "applied" it is built on other heads.
    change(&mut conn, D1, 5, Some(HUMAN), &[0x00]); // the keystroke that moved the heads
    change(&mut conn, D1, 6, Some(HUMAN), &[0x05]); // the "accept", built on the newer heads
    let events_before = count(&conn, "SELECT count(*) FROM l1_events");

    let req = ResolveIn { change_hash: Some(h32(6)), observed_node_text: Some("the quick fox"), ..resolve_in(P1, Resolution::Accepted) };
    let err = run(&mut conn, |tx| resolve(tx, &req, &HUMAN)).unwrap_err();
    assert!(matches!(err, StoreError::Proposal(ProposalError::Stale(Staleness::HeadsChanged))), "{err:?}");

    let p = row(&conn, P1);
    assert_eq!(p.resolution, None, "still pending");
    assert_eq!(count(&conn, "SELECT count(*) FROM l1_events"), events_before, "no event for a refused accept");
    // And the card's state, computed: pending on a fresh document, stale once the heads moved.
    assert_eq!(state_of(&p, &[hex('0')], Some("the quick fox")), ProposalState::Pending);
    assert_eq!(state_of(&p, &[hex('5')], Some("the quick fox")), ProposalState::Stale(Staleness::HeadsChanged));
}

#[test]
fn accept_refuses_moved_node() {
    let mut conn = db();
    fresh(&mut conn);
    change(&mut conn, D1, 1, Some(HUMAN), &[0x00]);
    // Heads are equal (the change IS built on base_heads) but the paragraph is no longer what the proposal read.
    let req = ResolveIn { change_hash: Some(h32(1)), observed_node_text: Some("the quick fox, then a tail"), ..resolve_in(P1, Resolution::Accepted) };
    let err = run(&mut conn, |tx| resolve(tx, &req, &HUMAN)).unwrap_err();
    assert!(matches!(err, StoreError::Proposal(ProposalError::Stale(Staleness::NodeTextChanged))), "{err:?}");
    // Not attesting at all is the same refusal: silence is not freshness.
    let silent = ResolveIn { change_hash: Some(h32(1)), ..resolve_in(P1, Resolution::Accepted) };
    assert!(matches!(
        run(&mut conn, |tx| resolve(tx, &silent, &HUMAN)).unwrap_err(),
        StoreError::Proposal(ProposalError::Stale(Staleness::NodeTextChanged))
    ));

    let p = row(&conn, P1);
    assert_eq!(p.resolution, None);
    assert_eq!(state_of(&p, &[hex('0')], Some("the quick fox, then a tail")), ProposalState::Stale(Staleness::NodeTextChanged));
    assert_eq!(state_of(&p, &[hex('0')], None), ProposalState::Stale(Staleness::NodeTextChanged), "a node that is gone");
}

#[test]
fn accept_refuses_a_change_the_human_did_not_write() {
    let mut conn = db();
    fresh(&mut conn);
    change(&mut conn, D1, 1, Some(AGENT), &[0x00]);
    change(&mut conn, D1, 2, None, &[0x00]);
    for hash in [1u8, 2] {
        let req = ResolveIn { change_hash: Some(h32(hash)), observed_node_text: Some("the quick fox"), ..resolve_in(P1, Resolution::Accepted) };
        let err = run(&mut conn, |tx| resolve(tx, &req, &HUMAN)).unwrap_err();
        assert!(matches!(err, StoreError::Proposal(ProposalError::ChangeNotHuman)), "{err:?}");
    }
    assert_eq!(row(&conn, P1).resolution, None);
}

#[test]
fn accept_refuses_a_missing_or_foreign_change_and_a_missing_hash() {
    let mut conn = db();
    fresh(&mut conn);
    let ghost = ResolveIn { change_hash: Some(h32(0x77)), observed_node_text: Some("the quick fox"), ..resolve_in(P1, Resolution::Accepted) };
    assert!(matches!(run(&mut conn, |tx| resolve(tx, &ghost, &HUMAN)).unwrap_err(), StoreError::Proposal(ProposalError::ChangeMissing)));
    change(&mut conn, D2, 3, Some(HUMAN), &[0x00]); // another document's change
    let foreign = ResolveIn { change_hash: Some(h32(3)), observed_node_text: Some("the quick fox"), ..resolve_in(P1, Resolution::Accepted) };
    assert!(matches!(run(&mut conn, |tx| resolve(tx, &foreign, &HUMAN)).unwrap_err(), StoreError::Proposal(ProposalError::ChangeMissing)));
    let none = ResolveIn { observed_node_text: Some("the quick fox"), ..resolve_in(P1, Resolution::Accepted) };
    assert!(matches!(run(&mut conn, |tx| resolve(tx, &none, &HUMAN)).unwrap_err(), StoreError::Proposal(ProposalError::NeedsChange(_))));
    assert_eq!(row(&conn, P1).resolution, None);
}

#[test]
fn a_proposal_resolves_once() {
    let mut conn = db();
    fresh(&mut conn);
    run(&mut conn, |tx| resolve(tx, &resolve_in(P1, Resolution::Dismissed), &HUMAN)).unwrap();
    let again = run(&mut conn, |tx| resolve(tx, &resolve_in(P1, Resolution::Dismissed), &HUMAN)).unwrap_err();
    assert!(matches!(again, StoreError::Proposal(ProposalError::AlreadyResolved("dismissed"))), "{again:?}");
    assert_eq!(count(&conn, "SELECT count(*) FROM l1_events WHERE kind = 'proposal_resolved'"), 1);
    let missing = run(&mut conn, |tx| resolve(tx, &resolve_in("p_zzzzzzzzzzzz", Resolution::Dismissed), &HUMAN)).unwrap_err();
    assert!(matches!(missing, StoreError::Proposal(ProposalError::NotFound(_))));
}

#[test]
fn a_resolved_proposal_is_never_stale() {
    let mut conn = db();
    fresh(&mut conn);
    run(&mut conn, |tx| resolve(tx, &resolve_in(P1, Resolution::Dismissed), &HUMAN)).unwrap();
    assert_eq!(state_of(&row(&conn, P1), &[hex('f')], None), ProposalState::Dismissed);
}

// ---------------------------------------------------------------------------- creation and recompute

#[test]
fn a_proposal_is_refused_for_a_node_of_another_document_bad_heads_or_no_change() {
    let mut conn = db();
    conn.execute("INSERT INTO nodes (node_id, doc_id, born_kind, born_tx) VALUES ('n_cccccccccccc', ?1, 'init', 1)", [D2]).unwrap();
    let mut p = new_proposal(P1, "n_cccccccccccc", BASE);
    assert!(run(&mut conn, |tx| insert(tx, &p)).is_err(), "a node of another document");
    p = new_proposal(P1, N1, &[]);
    assert!(run(&mut conn, |tx| insert(tx, &p)).is_err(), "no heads");
    p = new_proposal(P1, N1, BASE);
    p.base_heads = vec!["NOT-HEX".into()];
    assert!(run(&mut conn, |tx| insert(tx, &p)).is_err(), "malformed heads");
    p = new_proposal(P1, N1, BASE);
    p.proposed_text = p.before_text.clone();
    assert!(matches!(run(&mut conn, |tx| insert(tx, &p)).unwrap_err(), StoreError::Proposal(ProposalError::NothingToPropose)));
    p = new_proposal(P1, N1, BASE);
    p.proposed_text = "one\n\ntwo".into();
    assert!(matches!(run(&mut conn, |tx| insert(tx, &p)).unwrap_err(), StoreError::Proposal(ProposalError::NotOneParagraph)));
    assert_eq!(count(&conn, "SELECT count(*) FROM proposals"), 0);
}

#[test]
fn a_later_proposal_on_the_same_thread_supersedes_the_earlier_one_and_both_rows_stay() {
    let mut conn = db();
    run(&mut conn, |tx| {
        thread_create(tx, &NewThread { thread_id: "t_aaaaaaaaaaaa", msg_id: "m_aaaaaaaaaaaa", doc_id: D1, node_id: N1, body: "tighten this", author: HUMAN, now_ms: 50 })
    })
    .unwrap();
    let mut first = new_proposal(P1, N1, BASE);
    first.thread_id = Some("t_aaaaaaaaaaaa".into());
    let mut second = new_proposal("p_bbbbbbbbbbbb", N1, &['1']);
    second.thread_id = Some("t_aaaaaaaaaaaa".into());
    second.created_ms = 200;
    run(&mut conn, |tx| insert(tx, &first)).unwrap();
    run(&mut conn, |tx| insert(tx, &second)).unwrap();
    let all = list(&conn, D1).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].superseded_by.as_deref(), Some("p_bbbbbbbbbbbb"));
    assert_eq!(all[1].superseded_by, None);
    // The stale row is a row, untouched: still pending, its heads are what it was computed against.
    assert_eq!((all[0].resolution.clone(), all[0].base_heads.clone()), (None, vec![hex('0')]));
    // The ask lives in the thread, which is how a recompute knows what to ask again.
    assert_eq!(thread_first_message(&conn, "t_aaaaaaaaaaaa").unwrap().as_deref(), Some("tighten this"));
}

// ---------------------------------------------------------------------------- threads

#[test]
fn a_thread_is_created_replied_to_resolved_and_reopened() {
    let mut conn = db();
    let t = "t_aaaaaaaaaaaa";
    run(&mut conn, |tx| thread_create(tx, &NewThread { thread_id: t, msg_id: "m_aaaaaaaaaaaa", doc_id: D1, node_id: N1, body: "why this word?", author: HUMAN, now_ms: 10 })).unwrap();
    run(&mut conn, |tx| thread_reply(tx, "m_bbbbbbbbbbbb", t, "because", &HUMAN, 20)).unwrap();
    let listed = threads_list(&conn, D1).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].status.as_str(), listed[0].node_id.as_str()), ("open", N1));
    assert_eq!(listed[0].messages.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(), ["why this word?", "because"]);
    assert_eq!(listed[0].messages[0].author_pubkey, hex_encode(&HUMAN));

    assert!(run(&mut conn, |tx| thread_set_status(tx, t, "resolved")).unwrap());
    assert!(!run(&mut conn, |tx| thread_set_status(tx, t, "resolved")).unwrap(), "idempotent");
    assert!(run(&mut conn, |tx| thread_reply(tx, "m_cccccccccccc", t, "late", &HUMAN, 30)).is_err(), "a resolved thread takes no reply");
    assert!(run(&mut conn, |tx| thread_set_status(tx, t, "open")).unwrap());
    run(&mut conn, |tx| thread_reply(tx, "m_cccccccccccc", t, "late", &HUMAN, 30)).unwrap();
    assert!(run(&mut conn, |tx| thread_create(tx, &NewThread { thread_id: "t_bbbbbbbbbbbb", msg_id: "m_dddddddddddd", doc_id: D1, node_id: N1, body: "   ", author: HUMAN, now_ms: 1 })).is_err());
    assert!(run(&mut conn, |tx| thread_set_status(tx, t, "nonsense")).is_err());
}

#[test]
fn a_split_leaves_the_thread_on_the_original_node_and_only_the_author_moves_it() {
    let mut conn = db();
    let t = "t_aaaaaaaaaaaa";
    run(&mut conn, |tx| thread_create(tx, &NewThread { thread_id: t, msg_id: "m_aaaaaaaaaaaa", doc_id: D1, node_id: N1, body: "note", author: HUMAN, now_ms: 10 })).unwrap();
    // The Enter key splits N1: a new node is born with parent N1 (what `append_events` writes for a split).
    conn.execute("INSERT INTO nodes (node_id, doc_id, born_kind, born_tx, parent_id) VALUES ('n_cccccccccccc', ?1, 'split', 2, ?2)", params![D1, N1]).unwrap();
    assert_eq!(threads_list(&conn, D1).unwrap()[0].node_id, N1, "the tail does NOT inherit the thread by itself");
    // Moving is explicit, to a live paragraph of the same document.
    assert!(run(&mut conn, |tx| thread_move(tx, t, "n_cccccccccccc")).unwrap());
    assert_eq!(threads_list(&conn, D1).unwrap()[0].node_id, "n_cccccccccccc");
    assert!(!run(&mut conn, |tx| thread_move(tx, t, "n_cccccccccccc")).unwrap(), "idempotent");
    // Not to an ended node, not to another document's node, not to nothing.
    conn.execute("UPDATE nodes SET end_kind='deleted', end_tx=3 WHERE node_id = ?1", [N2]).unwrap();
    assert!(run(&mut conn, |tx| thread_move(tx, t, N2)).is_err());
    conn.execute("INSERT INTO nodes (node_id, doc_id, born_kind, born_tx) VALUES ('n_dddddddddddd', ?1, 'init', 1)", [D2]).unwrap();
    assert!(run(&mut conn, |tx| thread_move(tx, t, "n_dddddddddddd")).is_err());
    assert!(run(&mut conn, |tx| thread_move(tx, t, "n_zzzzzzzzzzzz")).is_err());
}

// ---------------------------------------------------------------------------- the two-level thread DAG
// `docs/thread-dag.md`. Level 1: comments on the paragraph. Level 2: one reply level, which may merge several
// comments. The store checks what a per-row trigger cannot (a merge's arity, a parent named twice); 0006's
// triggers are the second belt, and are exercised here by writing SQL directly, past the store.

const T: &str = "t_gggggggggggg";
const C1: &str = "m_gggggggggggg";
const C2: &str = "m_hhhhhhhhhhhh";

/// A thread with two level-1 comments.
fn two_comments(conn: &mut Connection) -> &'static str {
    run(conn, |tx| {
        thread_create(tx, &NewThread { thread_id: T, msg_id: C1, doc_id: D1, node_id: N1, body: "first note", author: HUMAN, now_ms: 10 })
    })
    .unwrap();
    run(conn, |tx| thread_reply(tx, C2, T, "second note", &HUMAN, 20)).unwrap();
    T
}

#[test]
fn a_reply_answers_one_comment_and_the_edge_is_listed() {
    let mut conn = db();
    two_comments(&mut conn);
    run(&mut conn, |tx| thread_reply_to(tx, "m_iiiiiiiiiiii", T, "answering the first", &HUMAN, 30, &[C1], "reply")).unwrap();
    let listed = threads_list(&conn, D1).unwrap();
    let t = &listed[0];
    assert_eq!(t.messages.len(), 3, "the reply is a message like any other");
    assert_eq!(t.messages[2].body, "answering the first");
    assert_eq!(t.edges, vec![EdgeOut { child_msg_id: "m_iiiiiiiiiiii".into(), parent_msg_id: C1.into(), kind: "reply".into() }]);
}

#[test]
fn a_merge_synthesises_two_comments_into_one_reply() {
    let mut conn = db();
    two_comments(&mut conn);
    run(&mut conn, |tx| thread_reply_to(tx, "m_iiiiiiiiiiii", T, "both, in one sentence", &HUMAN, 30, &[C1, C2], "merge"))
        .unwrap();
    let listed = threads_list(&conn, D1).unwrap();
    assert_eq!(listed[0].messages.len(), 3, "a merge is ONE message");
    assert_eq!(listed[0].edges.len(), 2, "with two parents");
    assert!(listed[0].edges.iter().all(|e| e.kind == "merge" && e.child_msg_id == "m_iiiiiiiiiiii"));
    let parents: Vec<&str> = listed[0].edges.iter().map(|e| e.parent_msg_id.as_str()).collect();
    assert_eq!(parents, [C1, C2]);
}

#[test]
fn two_levels_a_reply_may_not_answer_a_reply() {
    let mut conn = db();
    two_comments(&mut conn);
    run(&mut conn, |tx| thread_reply_to(tx, "m_iiiiiiiiiiii", T, "answer", &HUMAN, 30, &[C1], "reply")).unwrap();
    let err = run(&mut conn, |tx| thread_reply_to(tx, "m_jjjjjjjjjjjj", T, "deeper", &HUMAN, 40, &["m_iiiiiiiiiiii"], "reply"))
        .unwrap_err();
    assert!(matches!(err, StoreError::Proposal(ProposalError::ThreadDepth(_))), "{err:?}");
    // Refused before the message row was written: a refusal leaves nothing behind.
    assert_eq!(threads_list(&conn, D1).unwrap()[0].messages.len(), 3);
}

#[test]
fn a_merge_needs_two_distinct_parents() {
    let mut conn = db();
    two_comments(&mut conn);
    let one = run(&mut conn, |tx| thread_reply_to(tx, "m_iiiiiiiiiiii", T, "x", &HUMAN, 30, &[C1], "merge")).unwrap_err();
    assert!(matches!(one, StoreError::Proposal(ProposalError::Invalid(_))), "{one:?}");
    let twice = run(&mut conn, |tx| thread_reply_to(tx, "m_iiiiiiiiiiii", T, "x", &HUMAN, 30, &[C1, C1], "merge")).unwrap_err();
    assert!(matches!(twice, StoreError::Proposal(ProposalError::Invalid(_))), "{twice:?}");
    // And a reply may not name two parents either.
    let two_reply = run(&mut conn, |tx| thread_reply_to(tx, "m_iiiiiiiiiiii", T, "x", &HUMAN, 30, &[C1, C2], "reply")).unwrap_err();
    assert!(matches!(two_reply, StoreError::Proposal(ProposalError::Invalid(_))), "{two_reply:?}");
    // Nothing was written by any of the three refusals.
    assert_eq!(threads_list(&conn, D1).unwrap()[0].messages.len(), 2);
}

#[test]
fn an_edge_may_not_cross_threads() {
    let mut conn = db();
    two_comments(&mut conn);
    run(&mut conn, |tx| thread_create(tx, &NewThread { thread_id: "t_bbbbbbbbbbbb", msg_id: "m_kkkkkkkkkkkk", doc_id: D1, node_id: N1, body: "another thread", author: HUMAN, now_ms: 12 }))
        .unwrap();
    let err = run(&mut conn, |tx| thread_reply_to(tx, "m_iiiiiiiiiiii", T, "x", &HUMAN, 30, &["m_kkkkkkkkkkkk"], "reply")).unwrap_err();
    assert!(matches!(err, StoreError::Proposal(ProposalError::ThreadCrossed)), "{err:?}");
    let link = run(&mut conn, |tx| thread_link(tx, C1, "m_kkkkkkkkkkkk", "echoes", 30)).unwrap_err();
    assert!(matches!(link, StoreError::Proposal(ProposalError::ThreadCrossed)), "{link:?}");
}

#[test]
fn an_associative_link_does_not_nest_anything() {
    let mut conn = db();
    two_comments(&mut conn);
    assert!(run(&mut conn, |tx| thread_link(tx, C2, C1, "contradicts", 30)).unwrap());
    let listed = threads_list(&conn, D1).unwrap();
    assert_eq!(listed[0].edges.len(), 1);
    assert_eq!(listed[0].edges[0].kind, "contradicts");
    // It is not ancestry: the second comment is still a level-1 message.
    assert!(!run(&mut conn, |tx| has_causal_edge(tx, C2)).unwrap());
    // The causal kinds are not links, and a message cannot link to itself.
    let causal = run(&mut conn, |tx| thread_link(tx, C2, C1, "reply", 30)).unwrap_err();
    assert!(matches!(causal, StoreError::Proposal(ProposalError::Invalid(_))), "{causal:?}");
    assert!(run(&mut conn, |tx| thread_link(tx, C1, C1, "echoes", 30)).is_err());
}

#[test]
fn the_triggers_refuse_direct_sql_the_store_would_have_refused() {
    let mut conn = db();
    two_comments(&mut conn);
    run(&mut conn, |tx| thread_reply_to(tx, "m_iiiiiiiiiiii", T, "answer", &HUMAN, 30, &[C1], "reply")).unwrap();
    // A third message, written past the store, so the only thing left to stop an illegal edge is the schema.
    conn.execute(
        "INSERT INTO thread_messages (msg_id, thread_id, author_pubkey, body, created_ms) VALUES ('m_zzzzzzzzzzzz', ?1, ?2, 'raw', 99)",
        params![T, &HUMAN[..]],
    )
    .unwrap();

    let deep = conn
        .execute(
            "INSERT INTO thread_edges (child_msg_id, parent_msg_id, kind, created_ms) VALUES ('m_zzzzzzzzzzzz', 'm_iiiiiiiiiiii', 'reply', 99)",
            [],
        )
        .unwrap_err();
    assert!(deep.to_string().contains("two levels"), "{deep}");

    let crossed = conn
        .execute(
            "INSERT INTO thread_edges (child_msg_id, parent_msg_id, kind, created_ms) VALUES ('m_zzzzzzzzzzzz', ?1, 'reply', 99)",
            ["m_kkkkkkkkkkkk"],
        )
        .unwrap_err();
    assert!(crossed.to_string().contains("same thread"), "an unknown parent is not in this thread either: {crossed}");

    let mixed = conn
        .execute(
            "INSERT INTO thread_edges (child_msg_id, parent_msg_id, kind, created_ms) VALUES ('m_iiiiiiiiiiii', ?1, 'merge', 99)",
            [C2],
        )
        .unwrap_err();
    assert!(mixed.to_string().contains("never both"), "{mixed}");

    let second_parent = conn
        .execute(
            "INSERT INTO thread_edges (child_msg_id, parent_msg_id, kind, created_ms) VALUES ('m_iiiiiiiiiiii', ?1, 'reply', 99)",
            [C2],
        )
        .unwrap_err();
    assert!(second_parent.to_string().contains("exactly one parent"), "{second_parent}");
}

#[test]
fn an_edge_is_append_only() {
    let mut conn = db();
    two_comments(&mut conn);
    run(&mut conn, |tx| thread_reply_to(tx, "m_iiiiiiiiiiii", T, "answer", &HUMAN, 30, &[C1], "reply")).unwrap();
    let update = conn.execute("UPDATE thread_edges SET kind = 'merge'", []).unwrap_err();
    assert!(update.to_string().contains("append-only"), "{update}");
    let delete = conn.execute("DELETE FROM thread_edges", []).unwrap_err();
    assert!(delete.to_string().contains("append-only"), "{delete}");
}

#[test]
fn a_resolved_thread_takes_no_threaded_reply_either() {
    let mut conn = db();
    two_comments(&mut conn);
    run(&mut conn, |tx| thread_set_status(tx, T, "resolved")).unwrap();
    let err = run(&mut conn, |tx| thread_reply_to(tx, "m_iiiiiiiiiiii", T, "late", &HUMAN, 30, &[C1], "reply")).unwrap_err();
    assert!(matches!(err, StoreError::Proposal(ProposalError::Invalid(_))), "{err:?}");
}

// ---------------------------------------------------------------------------- the file's own promises

#[test]
fn this_module_never_deletes_and_never_writes_the_document_tables() {
    let src = include_str!("proposals.rs");
    let code: String = src.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
    let code = code.split("#[cfg(test)]").next().unwrap();
    for banned in ["DELETE FROM", "INSERT INTO am_changes", "INSERT INTO am_change_deps", "UPDATE am_changes", "DROP TABLE", "ALTER TABLE"] {
        assert!(!code.contains(banned), "store::proposals must not contain {banned:?}");
    }
}

#[test]
fn the_schema_version_is_the_number_of_shipped_migrations_and_no_more() {
    // Slice A needed no migration (the ask is a thread message, supersession is derived); slice B added 0005
    // (agent cards: `kind`, `trigger_json`), the thread DAG added 0006 (`thread_edges`) and the vault-only promise
    // added 0007 (`docs.vault_only`). A hardcoded number
    // cannot express "no silent migration" across slices, so assert the stronger, rename-proof invariant: the
    // schema version equals the number of shipped .sql files, which a stray extra migration always trips.
    assert_eq!(migrate::latest_version(), 9, "0009 adds the projection's attribution");
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let shipped = std::fs::read_dir(&dir)
        .expect("migrations dir")
        .filter(|e| e.as_ref().expect("entry").path().to_string_lossy().ends_with(".sql"))
        .count();
    assert_eq!(shipped, migrate::latest_version(), "one migration file per schema version, no strays");
}
