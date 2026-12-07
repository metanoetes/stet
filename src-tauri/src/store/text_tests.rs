// Included into `store::text` by `include!`. Real SQLite, the app's own migrations, no keychain, no network.

use super::*;
use crate::store::{migrate, open_memory, Key};

const D1: &str = "d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1";
const D2: &str = "d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2";
const N1: &str = "n_aaaaaaaaaaaa";
const N2: &str = "n_bbbbbbbbbbbb";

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

/// A stored change: only the metadata Rust ever sees. `deps` are the hashes it was built on.
fn change(conn: &Connection, doc: &str, byte: u8, deps: &[u8]) {
    let hash = [byte; 32];
    conn.execute(
        "INSERT INTO am_changes (hash, doc_id, actor, seq, author, am_time_s, bytes, ingest_ord, ingested_ms)
         VALUES (?1, ?2, ?3, ?4, NULL, 1, ?5, ?6, 1)",
        rusqlite::params![&hash[..], doc, vec![1u8; 16], byte as i64, vec![byte], byte as i64],
    )
    .unwrap();
    for d in deps {
        conn.execute(
            "INSERT INTO am_change_deps (hash, dep_hash) VALUES (?1, ?2)",
            rusqlite::params![&hash[..], &[ *d; 32 ][..]],
        )
        .unwrap();
    }
}

fn p(node_id: &str, text: &str) -> Projection {
    Projection { node_id: node_id.into(), text: text.into(), attribution: None }
}

fn project(conn: &mut Connection, heads: &[u8], texts: &[Projection]) {
    let heads: Vec<String> = heads.iter().map(|b| crate::store::wire::hex_encode(&[*b; 32])).collect();
    let tx = conn.transaction().unwrap();
    upsert_projection(&tx, D1, &heads, texts, 100).unwrap();
    tx.commit().unwrap();
}

#[test]
fn a_projected_paragraph_is_readable_with_the_heads_it_was_written_at() {
    let mut conn = db();
    change(&conn, D1, 1, &[]);
    project(&mut conn, &[1], &[p(N1, "the quick brown fox")]);

    let row = text_of(&conn, D1, N1).unwrap().expect("projected");
    assert_eq!(row.text, "the quick brown fox");
    assert_eq!(row.heads_json, serde_json::to_string(&vec![crate::store::wire::hex_encode(&[1u8; 32])]).unwrap());
    assert_eq!(row.doc_id, D1);
    // A paragraph never projected is absent, not empty: "no text" and "empty paragraph" are different answers.
    assert!(text_of(&conn, D1, N2).unwrap().is_none());
}

#[test]
fn a_second_projection_replaces_the_first() {
    let mut conn = db();
    change(&conn, D1, 1, &[]);
    project(&mut conn, &[1], &[p(N1, "first")]);
    project(&mut conn, &[1], &[p(N1, "second")]);
    assert_eq!(text_of(&conn, D1, N1).unwrap().unwrap().text, "second");
}

#[test]
fn a_paragraph_of_another_document_is_refused() {
    let mut conn = db();
    change(&conn, D1, 1, &[]);
    let tx = conn.transaction().unwrap();
    let err = upsert_projection(&tx, D1, &[], &[p("n_zzzzzzzzzzzz", "x")], 1).unwrap_err();
    assert!(matches!(err, StoreError::Proposal(ProposalError::Invalid(_))), "{err:?}");
    // The row that WAS legal is not half-written either: the transaction is the caller's, and this one rolled back.
    drop(tx);
    assert!(text_of(&conn, D1, "n_zzzzzzzzzzzz").unwrap().is_none());
}

#[test]
fn the_frontier_is_the_changes_nothing_else_depends_on() {
    let mut conn = db();
    assert!(frontier(&conn, D1).unwrap().is_empty(), "no changes, no frontier");
    change(&conn, D1, 1, &[]);
    assert_eq!(frontier(&conn, D1).unwrap(), vec![crate::store::wire::hex_encode(&[1u8; 32])]);
    // 2 is built on 1: 1 stops being a head.
    change(&conn, D1, 2, &[1]);
    assert_eq!(frontier(&conn, D1).unwrap(), vec![crate::store::wire::hex_encode(&[2u8; 32])]);
    // A sibling of 2, also built on 1: two heads, i.e. a divergence the caller can see.
    change(&conn, D1, 3, &[1]);
    let mut f = frontier(&conn, D1).unwrap();
    f.sort();
    let mut want = vec![crate::store::wire::hex_encode(&[2u8; 32]), crate::store::wire::hex_encode(&[3u8; 32])];
    want.sort();
    assert_eq!(f, want);
    // Another document's changes do not appear.
    assert!(frontier(&conn, D2).unwrap().is_empty());
}

#[test]
fn the_projection_is_current_only_at_the_frontier_it_was_written_at() {
    let mut conn = db();
    assert!(!is_current(&conn, D1).unwrap(), "nothing projected yet");
    change(&conn, D1, 1, &[]);
    project(&mut conn, &[1], &[p(N1, "one")]);
    assert!(is_current(&conn, D1).unwrap());

    // The document moves without touching text (an anchor-only change): the rows are still the last text, but the
    // projection is behind and a reader that would ACT on the text must refuse.
    change(&conn, D1, 2, &[1]);
    assert!(!is_current(&conn, D1).unwrap());
    project(&mut conn, &[2], &[]);
    assert!(is_current(&conn, D1).unwrap(), "a projection with no texts still restamps the frontier");

    // Two heads: the projection can only be stamped at one frontier, so this one is stale by construction.
    change(&conn, D1, 3, &[2]);
    change(&conn, D1, 4, &[2]);
    assert!(!is_current(&conn, D1).unwrap());
}

#[test]
fn texts_come_back_in_document_order() {
    let mut conn = db();
    conn.execute("UPDATE nodes SET born_tx = 2 WHERE node_id = ?1", [N2]).unwrap();
    change(&conn, D1, 1, &[]);
    project(&mut conn, &[1], &[p(N2, "second"), p(N1, "first")]);
    let rows = texts_of(&conn, D1).unwrap();
    assert_eq!(rows.iter().map(|r| r.node_id.as_str()).collect::<Vec<_>>(), vec![N1, N2]);
}

#[test]
fn the_wire_refuses_a_projection_that_cannot_be_stored() {
    use crate::store::wire::{ChangeMetaIn, ProjectedTextIn};
    let meta = |texts: Vec<ProjectedTextIn>, heads: Vec<String>| ChangeMetaIn {
        doc_id: D1.into(),
        hash: "a".repeat(64),
        actor: "b".repeat(16),
        seq: 1,
        author: None,
        am_time_s: 1,
        deps: vec![],
        ingested_ms: 1,
        heads,
        texts,
    };
    let ok = meta(vec![ProjectedTextIn { node_id: N1.into(), text: "x".into(), attribution: None }], vec!["c".repeat(64)]);
    assert!(ok.into_parts(vec![1]).is_ok());
    let dup = meta(
        vec![
            ProjectedTextIn { node_id: N1.into(), text: "x".into(), attribution: None },
            ProjectedTextIn { node_id: N1.into(), text: "y".into(), attribution: None },
        ],
        vec![],
    );
    assert!(dup.into_parts(vec![1]).is_err(), "a paragraph appears once");
    let bad_head = meta(vec![], vec!["not a hash".into()]);
    assert!(bad_head.into_parts(vec![1]).is_err());
    let huge = meta(vec![ProjectedTextIn { node_id: N1.into(), text: "x".repeat(MAX_PARAGRAPH_CHARS + 1), attribution: None }], vec![]);
    assert!(huge.into_parts(vec![1]).is_err());
    // An OLD webview (no heads, no texts) still appends a change: the fields default.
    let legacy: ChangeMetaIn = serde_json::from_str(
        r#"{"doc_id":"d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1","hash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","actor":"bbbbbbbbbbbbbbbb","seq":1,"author":null,"am_time_s":1,"deps":[],"ingested_ms":1}"#,
    )
    .unwrap();
    assert!(legacy.into_parts(vec![1]).is_ok());
}

#[test]
fn attribution_is_stored_beside_the_text_and_absent_means_not_counted() {
    use crate::store::wire::AttributionIn;
    let mut conn = db();
    change(&conn, D1, 1, &[]);
    project(
        &mut conn,
        &[1],
        &[
            Projection { node_id: N1.into(), text: "the quick brown fox".into(), attribution: Some(Attribution { human_chars: 15, ai_chars: 4, modified_chars: 0 }) },
            p(N2, "no counts"),
        ],
    );
    let counted = text_of(&conn, D1, N1).unwrap().unwrap().attribution.expect("counted");
    assert_eq!((counted.human_chars, counted.ai_chars, counted.modified_chars), (15, 4, 0));
    assert!(text_of(&conn, D1, N2).unwrap().unwrap().attribution.is_none(), "absent is not zero");

    // A webview that claims more characters than the paragraph has is refused, not averaged.
    use crate::store::wire::{ChangeMetaIn, ProjectedTextIn};
    let lying = ChangeMetaIn {
        doc_id: D1.into(),
        hash: "a".repeat(64),
        actor: "b".repeat(16),
        seq: 1,
        author: None,
        am_time_s: 1,
        deps: vec![],
        ingested_ms: 1,
        heads: vec![],
        texts: vec![ProjectedTextIn {
            node_id: N1.into(),
            text: "short".into(),
            attribution: Some(AttributionIn { human_chars: 4, ai_chars: 4, modified_chars: 4 }),
        }],
    };
    assert!(lying.into_parts(vec![1]).is_err());
}

#[test]
fn the_migration_is_at_nine_and_the_tables_are_strict() {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate::to_latest(&mut conn).unwrap();
    assert_eq!(migrate::latest_version(), 10);
    assert_eq!(migrate::user_version(&conn).unwrap(), 10);
    let strict: i64 = conn
        .query_row("SELECT strict FROM pragma_table_list WHERE name = 'node_text'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(strict, 1);
}
