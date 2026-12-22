//! The v7 FTS5 search index: matching and ranking, punctuation safety, synchronisation through
//! the projection writer, the export filter (pruned / `vault_only`), the rebuild path, and the
//! v6 → v7 migration fixture.
//!
//! Raw `rusqlite` connections are used only as an external observer/attacker.

mod common;

use common::retrieval::{hit_ids, Fixture, BOT, HUMAN};
use rusqlite::Connection;
use stet_vault::store::search;
use stet_vault::store::*;
use tempfile::tempdir;

fn raw_conn(path: &std::path::Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", "9c".repeat(32)))
        .unwrap();
    conn
}

fn index_rows(raw: &Connection) -> i64 {
    raw.query_row("SELECT count(*) FROM post_nodes_fts", [], |row| row.get(0))
        .unwrap()
}

fn projection_rows(raw: &Connection) -> i64 {
    raw.query_row("SELECT count(*) FROM post_nodes", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn search_matches_terms_ranks_the_best_node_first_and_bounds_every_score() {
    let mut f = Fixture::in_memory();
    f.post(
        "p_both",
        "Grace and mercy are unearned; the zebra keeps its stripes.",
    );
    f.post("p_grace", "Grace is unearned favour.");
    f.post("p_zebra", "The zebra crossed the river.");
    f.post("p_noise", "Nothing about either idea here.");

    let result = f.vault.search("grace zebra", 10).unwrap();
    assert_eq!(result.terms, vec!["grace".to_string(), "zebra".to_string()]);
    assert_eq!(result.total, 3, "one node per post matched; noise did not");
    assert_eq!(result.hits.len(), 3);
    assert_eq!(
        hit_ids(&result)[0],
        "p_both#n_0",
        "the node holding both terms outranks single-term nodes"
    );
    let mut scores: Vec<f64> = result.hits.iter().map(|hit| hit.score).collect();
    scores.sort_by(|a, b| b.partial_cmp(a).unwrap());
    assert_eq!(
        result.hits.iter().map(|hit| hit.score).collect::<Vec<_>>(),
        scores,
        "hits arrive best first"
    );
    for (index, hit) in result.hits.iter().enumerate() {
        assert!(
            (0.0..1.0).contains(&hit.score),
            "score out of (0, 1): {}",
            hit.score
        );
        assert_eq!(hit.rank, index + 1);
        assert!(
            hit.bm25.is_finite() && hit.bm25 < 0.0,
            "bm25 is negative: {}",
            hit.bm25
        );
        assert_eq!(hit.score, search::normalize_score(hit.bm25, hit.kind));
        assert_eq!(hit.role, PostRole::Post);
        assert_eq!(hit.board, "stet");
    }
    assert!(result.hits[0].score > result.hits[1].score);
    // A hit's excerpt is a one-line plain-text window naming a term, never markup.
    let first = &result.hits[0];
    assert!(first.excerpt.contains("Grace") || first.excerpt.contains("zebra"));
    assert!(first.excerpt.chars().count() <= search::EXCERPT_CHARS + 2);
    assert!(!first.excerpt.contains('\n'));

    // `limit` bounds the list, `total` does not.
    let top = f.vault.search("grace zebra", 1).unwrap();
    assert_eq!(top.hits.len(), 1);
    assert_eq!(top.total, 3);

    // A single-term query is exact: only nodes containing the term. (With four nodes the term
    // sits in half of them, so FTS5 clamps its idf to ~0 and only the length-normalised term
    // frequency orders the two hits: the shorter node wins.)
    assert_eq!(
        hit_ids(&f.vault.search("zebra", 10).unwrap()),
        vec!["p_zebra#n_0", "p_both#n_0"]
    );
    // A term nobody wrote is an empty result, not an error.
    let none = f.vault.search("kumquat", 10).unwrap();
    assert_eq!((none.hits.len(), none.total), (0, 0));
}

#[test]
fn user_punctuation_and_fts_syntax_are_harmless_separators() {
    let mut f = Fixture::in_memory();
    f.post("p_grace", "Grace is unearned favour.");
    f.post("p_mercy", "Mercy is unearned as well.");

    // Quotes, a leading NOT-style minus, NEAR, a prefix star, unbalanced parentheses and an
    // operator keyword: none of it reaches FTS5 as syntax.
    for query in [
        "\"grace\"",
        "-grace",
        "NEAR(grace mercy)",
        "grace AND (mercy",
        "grace OR",
        "grace-unearned",
        "grace.unearned",
        "  grace   ",
    ] {
        let result = f
            .vault
            .search(query, 10)
            .unwrap_or_else(|error| panic!("query {query:?} must not error: {error}"));
        assert!(
            result.hits.iter().any(|hit| hit.post_id == "p_grace"),
            "query {query:?} must still find the grace post: {:?}",
            hit_ids(&result)
        );
    }
    // No prefix matching in v1: `grac*` is the term `grac`, which nobody wrote — no error, no hit.
    let prefix = f.vault.search("grac*", 10).unwrap();
    assert_eq!(
        (prefix.hits.len(), prefix.terms),
        (0, vec!["grac".to_string()])
    );
    // Tokens are alphanumeric runs: `co-op` becomes `co` OR `op`, and `C++` becomes `c`.
    assert_eq!(
        search::tokenize_query("co-op C++ 42"),
        vec!["co", "op", "c", "42"]
    );
    assert_eq!(
        search::fts_match_expression(&["co".into(), "op".into()]).unwrap(),
        "\"co\" OR \"op\""
    );
    assert_eq!(search::fts_match_expression(&[]), None);

    // Only punctuation: nothing to search, so an empty result (NEAR would be a plain word).
    let empty = f.vault.search("\" --- () *\"", 10).unwrap();
    assert_eq!(
        (empty.hits.len(), empty.total, empty.terms),
        (0, 0, Vec::<String>::new())
    );
    // Terms are capped.
    let many: String = (0..100).map(|index| format!("w{index} ")).collect();
    assert_eq!(
        search::tokenize_query(&many).len(),
        search::MAX_SEARCH_TERMS
    );
    // Duplicate terms are folded.
    assert_eq!(search::tokenize_query("Grace grace GRACE"), vec!["grace"]);
}

#[test]
fn search_folds_case_and_diacritics_like_the_index_tokenizer() {
    let mut f = Fixture::in_memory();
    f.post("p_fr", "La grâce est une faveur imméritée.");
    f.post("p_en", "GRACE IS UNEARNED.");
    let mut both = hit_ids(&f.vault.search("grâce", 10).unwrap());
    both.sort();
    assert_eq!(both, vec!["p_en#n_0", "p_fr#n_0"]);
    let mut both = hit_ids(&f.vault.search("Grace", 10).unwrap());
    both.sort();
    assert_eq!(both, vec!["p_en#n_0", "p_fr#n_0"]);
}

#[test]
fn a_heading_outranks_a_paragraph_with_identical_text() {
    let mut f = Fixture::in_memory();
    f.post_with_nodes(
        "p_heading",
        vec![
            Fixture::node("n_0", 0, NodeKind::Heading, "Grace"),
            Fixture::node(
                "n_1",
                1,
                NodeKind::Paragraph,
                "A heading followed by a body.",
            ),
        ],
    );
    f.post_with_nodes(
        "p_paragraph",
        vec![Fixture::node("n_0", 0, NodeKind::Paragraph, "Grace")],
    );
    let result = f.vault.search("grace", 10).unwrap();
    // Identical text in an identical corpus gives identical bm25; only the heading boost orders
    // them.
    let (heading, paragraph) = (&result.hits[0], &result.hits[1]);
    assert_eq!(hit_ids(&result), vec!["p_heading#n_0", "p_paragraph#n_0"]);
    assert_eq!(heading.bm25, paragraph.bm25);
    assert!((heading.score - paragraph.score).abs() > 1e-9);
    assert_eq!(heading.kind, NodeKind::Heading);
    assert_eq!(
        heading.score,
        search::normalize_score(heading.bm25, NodeKind::Heading)
    );
}

#[test]
fn editing_a_post_replaces_its_index_rows_without_stale_text_or_duplicates() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("edit.sqlite");
    let mut f = Fixture::open(&path);
    f.post("p_a", "Grace is unearned.\n\nIt cannot be earned at all.");
    f.post("p_b", "Mercy is close to grace.");

    assert_eq!(
        hit_ids(&f.vault.search("unearned", 10).unwrap()),
        vec!["p_a#n_0"]
    );
    let raw = raw_conn(&path);
    assert_eq!(index_rows(&raw), 3);
    drop(raw);

    // Human edit: the first paragraph changes completely, the second keeps its node id but
    // changes text, a third node is added.
    let tx = f.edit(
        "p_a",
        vec![
            Fixture::node("n_0", 0, NodeKind::Paragraph, "Mercy is unearned."),
            Fixture::node("n_1", 1, NodeKind::Paragraph, "Nothing can be earned."),
            Fixture::node("n_2", 2, NodeKind::Paragraph, "Zebra stripes are unique."),
        ],
    );
    assert!(tx > 0);
    // The old text of n_0 is gone; "grace" now only matches p_b (which mentions grace).
    assert_eq!(
        hit_ids(&f.vault.search("grace", 10).unwrap()),
        vec!["p_b#n_0"]
    );
    // "unearned" matched n_0 and n_1 before; now only the rewritten n_0 has it — once.
    assert_eq!(
        hit_ids(&f.vault.search("unearned", 10).unwrap()),
        vec!["p_a#n_0"]
    );
    assert_eq!(
        hit_ids(&f.vault.search("zebra", 10).unwrap()),
        vec!["p_a#n_2"]
    );
    // The live text is read back, not a stale copy.
    assert_eq!(
        f.vault.search("unearned", 10).unwrap().hits[0].text,
        "Mercy is unearned."
    );
    let raw = raw_conn(&path);
    assert_eq!(index_rows(&raw), projection_rows(&raw));
    let per_post: i64 = raw
        .query_row(
            "SELECT count(*) FROM post_nodes_fts WHERE post_id = 'p_a'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(per_post, 3, "exactly the current projection, no duplicates");

    // Deleting nodes: a projection of one node leaves one index row.
    drop(raw);
    f.edit(
        "p_a",
        vec![Fixture::node(
            "n_2",
            0,
            NodeKind::Paragraph,
            "Only this remains.",
        )],
    );
    let raw = raw_conn(&path);
    assert_eq!(index_rows(&raw), projection_rows(&raw));
    let per_post: i64 = raw
        .query_row(
            "SELECT count(*) FROM post_nodes_fts WHERE post_id = 'p_a'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(per_post, 1);
    drop(raw);
    assert!(f.vault.search("zebra", 10).unwrap().hits.is_empty());
    assert_eq!(
        hit_ids(&f.vault.search("remains", 10).unwrap()),
        vec!["p_a#n_2"]
    );

    // A change without a projection replacement leaves the index alone.
    let before = f.vault.search("mercy", 10).unwrap().total;
    let keep = NewChange {
        post_id: "p_b".into(),
        author_pubkey: HUMAN,
        change_hash: [0xee; 32],
        heads: vec!["head".into()],
        change_bytes: b"metadata only".to_vec(),
        created_at: 31,
        base_tx_id: f
            .vault
            .list_changes("p_b", None)
            .unwrap()
            .last()
            .map(|c| c.tx_id),
        nodes: None,
    };
    f.vault.append_change(keep).unwrap();
    assert_eq!(f.vault.search("mercy", 10).unwrap().total, before);
}

#[test]
fn dsh_imported_turns_are_indexed_through_the_bot_snapshot_path() {
    let f = Fixture::in_memory();
    let result = f
        .vault
        .import_dsh_turn(DshTurnImport {
            session_id: "s_1".into(),
            turn: 0,
            prompt_text: "What does grace mean here?".into(),
            response_text: "Grace means unearned favour.\n\nMercy is its near synonym.".into(),
            prompt_event_seqs: vec![1],
            response_event_seqs: vec![2],
            prompt_message_ids: vec!["m_1".into()],
            response_message_ids: vec!["m_2".into()],
            started_at_ms: 1_000,
            ended_at_ms: 2_000,
            outcome: "completed".into(),
            provider: None,
            model: None,
            parent_session_id: None,
            extractor_version: "test".into(),
            human_pubkey: HUMAN,
            bot_pubkey: BOT,
            imported_at_ms: 3_000,
        })
        .unwrap();
    let response_nodes = f.vault.list_nodes(&result.response_post_id).unwrap();
    let prompt_nodes = f.vault.list_nodes(&result.prompt_post_id).unwrap();
    assert_eq!(response_nodes.len(), 2);
    let hits = f.vault.search("unearned", 10).unwrap();
    assert_eq!(
        hit_ids(&hits),
        vec![format!(
            "{}#{}",
            result.response_post_id, response_nodes[0].node_id
        )]
    );
    assert_eq!(hits.hits[0].board, DSH_BOARD);
    assert_eq!(hits.hits[0].role, PostRole::DshResponse);
    // The prompt post (human append_change inside the import) is indexed too.
    let hits = f.vault.search("mercy", 10).unwrap();
    assert_eq!(
        hit_ids(&hits),
        vec![format!(
            "{}#{}",
            result.response_post_id, response_nodes[1].node_id
        )]
    );
    assert_eq!(
        hit_ids(&f.vault.search("mean", 10).unwrap()),
        vec![format!(
            "{}#{}",
            result.prompt_post_id, prompt_nodes[0].node_id
        )]
    );
}

#[test]
fn pruned_and_vault_only_posts_never_appear_in_search() {
    let mut f = Fixture::in_memory();
    f.post("p_ok", "Grace is unearned.");
    f.post("p_pruned", "Grace pruned away.");
    f.vault
        .create_post(Fixture::new_post_with("p_private", None, true))
        .unwrap();
    f.append(
        "p_private",
        None,
        Fixture::paragraphs("Grace kept private."),
    );
    f.vault
        .create_post(Fixture::new_post_with("p_child", Some("p_private"), false))
        .unwrap();
    f.append(
        "p_child",
        None,
        Fixture::paragraphs("Grace inherited privacy."),
    );
    f.vault
        .create_post(Fixture::new_post_with(
            "p_grandchild",
            Some("p_child"),
            false,
        ))
        .unwrap();
    f.append(
        "p_grandchild",
        None,
        Fixture::paragraphs("Grace two levels down."),
    );
    f.vault
        .set_post_visibility("p_pruned", &HUMAN, Visibility::Pruned)
        .unwrap();

    let result = f.vault.search("grace", 10).unwrap();
    assert_eq!(hit_ids(&result), vec!["p_ok#n_0"]);
    assert_eq!(result.total, 1, "hidden posts do not count either");

    // Un-pruning is reversible presentation state: the post is searchable again at once.
    f.vault
        .set_post_visibility("p_pruned", &HUMAN, Visibility::Canon)
        .unwrap();
    let ids = hit_ids(&f.vault.search("grace", 10).unwrap());
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&"p_pruned#n_0".to_string()));
    assert!(!ids
        .iter()
        .any(|id| id.starts_with("p_child") || id.starts_with("p_private")));
}

#[test]
fn rebuild_search_index_recovers_from_a_damaged_index() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("rebuild.sqlite");
    let mut f = Fixture::open(&path);
    f.post("p_a", "Grace is unearned.");
    f.post("p_b", "Mercy is close to grace.");

    // Damage 1: the index is emptied behind the store's back.
    let raw = raw_conn(&path);
    raw.execute_batch("DELETE FROM post_nodes_fts;").unwrap();
    assert!(f.vault.search("grace", 10).unwrap().hits.is_empty());
    // Damage 2: a bogus row (stale text, a node that does not exist) is inert because a hit needs
    // a live projection row.
    raw.execute_batch(
        "INSERT INTO post_nodes_fts (post_id, node_id, kind, text) VALUES ('p_a', 'n_ghost', 'paragraph', 'kumquat');",
    )
    .unwrap();
    drop(raw);
    assert!(f.vault.search("kumquat", 10).unwrap().hits.is_empty());

    let indexed = f.vault.rebuild_search_index().unwrap();
    assert_eq!(indexed, 2);
    let raw = raw_conn(&path);
    assert_eq!(index_rows(&raw), 2);
    drop(raw);
    assert_eq!(
        hit_ids(&f.vault.search("grace", 10).unwrap()),
        vec!["p_a#n_0", "p_b#n_0"]
    );
    assert!(f.vault.search("kumquat", 10).unwrap().hits.is_empty());
    // Rebuilding is idempotent.
    assert_eq!(f.vault.rebuild_search_index().unwrap(), 2);
    assert_eq!(f.vault.search("grace", 10).unwrap().total, 2);
}

#[test]
fn a_v6_vault_migrates_to_v7_with_the_index_built_from_existing_nodes() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("v6.sqlite");
    let mut f = Fixture::open(&path);
    f.post("p_a", "Grace is unearned.\n\nIt cannot be earned at all.");
    f.post("p_b", "Mercy is close to grace.");
    f.post("p_hidden", "Grace hidden before the migration.");
    f.vault
        .set_post_visibility("p_hidden", &HUMAN, Visibility::Pruned)
        .unwrap();
    f.vault.close().unwrap();

    // Make it a live v6 file: no search index, old version marker.
    let raw = raw_conn(&path);
    common::strip_v7(&raw).unwrap();
    raw.pragma_update(None, "user_version", common::V6).unwrap();
    let fts: i64 = raw
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name LIKE 'post_nodes_fts%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(fts, 0);
    drop(raw);

    let vault = Vault::open(&path, common::retrieval::key()).unwrap();
    assert_eq!(SCHEMA_VERSION, 7);
    assert_eq!(vault.schema_version().unwrap(), 7);
    // The index was built from the projection rows that were already there.
    let result = vault.search("unearned", 10).unwrap();
    assert_eq!(hit_ids(&result), vec!["p_a#n_0"]);
    assert_eq!(result.hits[0].text, "Grace is unearned.");
    // No stemming: `unearned` and `earned` are different tokens.
    assert_eq!(
        hit_ids(&vault.search("earned", 10).unwrap()),
        vec!["p_a#n_1"]
    );
    // Pruning decided before the migration still hides the post afterwards.
    let all = vault.search("grace", 10).unwrap();
    assert_eq!(hit_ids(&all), vec!["p_a#n_0", "p_b#n_0"]);
    assert_eq!(all.total, 2);
    // Rows are a mirror of post_nodes: no more, no fewer.
    let raw = raw_conn(&path);
    assert_eq!(index_rows(&raw), projection_rows(&raw));
    assert_eq!(index_rows(&raw), 4);
    drop(raw);
    // Reopening is a verify, not a second build.
    vault.close().unwrap();
    let vault = Vault::open(&path, common::retrieval::key()).unwrap();
    assert_eq!(vault.rebuild_search_index().unwrap(), 4);
    assert_eq!(vault.search("mercy", 10).unwrap().total, 1);
    vault.close().unwrap();

    // A v5 file takes the whole chain and ends indexed too.
    let v5_dir = tempdir().unwrap();
    let v5_path = v5_dir.path().join("v5.sqlite");
    let mut g = Fixture::open(&v5_path);
    g.post("p_old", "Grace was here before any index.");
    g.vault.close().unwrap();
    let raw = raw_conn(&v5_path);
    common::strip_v6(&raw).unwrap();
    raw.pragma_update(None, "user_version", common::V5).unwrap();
    drop(raw);
    let vault = Vault::open(&v5_path, common::retrieval::key()).unwrap();
    assert_eq!(vault.schema_version().unwrap(), 7);
    assert_eq!(
        hit_ids(&vault.search("index", 10).unwrap()),
        vec!["p_old#n_0"]
    );
    vault.close().unwrap();
}

#[test]
fn a_v7_stamped_vault_missing_the_index_fails_closed() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("stamp.sqlite");
    let mut f = Fixture::open(&path);
    f.post("p_a", "Grace.");
    f.vault.close().unwrap();
    let raw = raw_conn(&path);
    common::strip_v7(&raw).unwrap(); // user_version stays 7
    drop(raw);
    match Vault::open(&path, common::retrieval::key()) {
        Err(StoreError::SchemaIncomplete(what)) => assert_eq!(what, "table post_nodes_fts"),
        Err(err) => panic!("expected SchemaIncomplete, got {err:?}"),
        Ok(_) => panic!("a v7 vault without the search index must not open"),
    }
}

#[test]
fn search_rejects_blank_queries_and_out_of_range_limits() {
    let f = Fixture::in_memory();
    for blank in ["", "   ", "\n\t"] {
        match f.vault.search(blank, 10) {
            Err(StoreError::InvalidInput(message)) => {
                assert!(message.contains("non-blank"), "{message}")
            }
            other => panic!("blank query must be refused, got {other:?}"),
        }
    }
    let long = "a".repeat(search::MAX_QUERY_CHARS + 1);
    assert!(matches!(
        f.vault.search(&long, 10),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        f.vault.search("grace", 0),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        f.vault.search("grace", search::MAX_SEARCH_LIMIT + 1),
        Err(StoreError::InvalidInput(_))
    ));
}

#[test]
fn excerpts_are_short_plain_text_windows_around_the_first_term() {
    let text =
        "Intro ".repeat(40) + "Grace is the centre of this paragraph. " + &"Tail ".repeat(40);
    let excerpt = search::excerpt(&text, &["grace".into()], 120);
    assert!(excerpt.contains("Grace"), "{excerpt}");
    assert!(
        excerpt.starts_with('…') && excerpt.ends_with('…'),
        "{excerpt}"
    );
    assert!(
        excerpt.chars().count() <= 120 + 2,
        "{} chars",
        excerpt.chars().count()
    );
    assert!(!excerpt.contains('\n'));
    // Short text passes through collapsed, with no ellipsis.
    assert_eq!(
        search::excerpt("  Grace\n\nis  unearned. ", &[], 160),
        "Grace is unearned."
    );
    assert_eq!(
        search::excerpt("Grace is unearned.", &["zebra".into()], 160),
        "Grace is unearned."
    );
    assert_eq!(search::estimate_tokens(""), 1);
    assert_eq!(search::estimate_tokens(&"a".repeat(9)), 3);
}
