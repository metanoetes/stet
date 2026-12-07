// Included into `store::ghost` by `include!`. Real SQLite (the app's own migrations, in memory), no keychain, no network,
// no worker: lineage rows are seeded with plain SQL, so these tests exercise the three reads and nothing else.

use std::sync::{Arc, Mutex};

use rusqlite::hooks::{AuthAction, Authorization};

use super::lineage as b1;
use super::{migrate, open_memory, Key};

const D1: &str = "d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1";
const D2: &str = "d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2";

/// `n_` + twelve copies of `c`: a valid node id.
fn nid(c: char) -> String {
    format!("n_{}", c.to_string().repeat(12))
}

fn db() -> Connection {
    let conn = open_memory(&Key::random()).unwrap();
    for d in [D1, D2] {
        conn.execute("INSERT INTO docs (doc_id, title, created_ms) VALUES (?1, 't', 1)", [d]).unwrap();
    }
    conn
}

fn node(conn: &Connection, doc: &str, id: &str, born_kind: &str, born_tx: i64, parent: Option<&str>) {
    conn.execute(
        "INSERT INTO nodes (node_id, doc_id, born_kind, born_tx, parent_id) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, doc, born_kind, born_tx, parent],
    )
    .unwrap();
}

fn end_merged(conn: &Connection, id: &str, tx: i64, into: &str) {
    conn.execute("UPDATE nodes SET end_kind = 'merged', end_tx = ?2, merged_into = ?3 WHERE node_id = ?1", params![id, tx, into]).unwrap();
}

fn end_deleted(conn: &Connection, id: &str, tx: i64) {
    conn.execute("UPDATE nodes SET end_kind = 'deleted', end_tx = ?2 WHERE node_id = ?1", params![id, tx]).unwrap();
}

fn lineage(conn: &Connection, doc: &str, node_id: &str, tx_first: i64, tx_last: i64, class: &str, tag: &str) {
    conn.execute(
        "INSERT INTO l3_lineage (lineage_id, doc_id, node_id, tx_first, tx_last, classification, before_state, after_state,
                                 inferred_intent, ai_involvement, model_id, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'none', 'm', 100)",
        params![
            format!("lin_{tx_first}_{tx_last}_{tag}"),
            doc,
            node_id,
            tx_first,
            tx_last,
            class,
            format!("before {tag} {}", "x".repeat(400)),
            format!("after {tag} {}", "y".repeat(400)),
            format!("intent {tag}"),
        ],
    )
    .unwrap();
}

fn burst(conn: &Connection, doc: &str, node_id: &str, tx_first: i64, tx_last: i64, high_friction: i64) {
    conn.execute(
        "INSERT INTO l2_bursts (doc_id, node_id, tx_first, tx_last, t_start_ms, t_end_ms, close_reason, chars_ins, chars_del,
                                high_friction, config_json)
         VALUES (?1, ?2, ?3, ?4, 0, 1, 'pause', 1, 0, ?5, '{}')",
        params![doc, node_id, tx_first, tx_last, high_friction],
    )
    .unwrap();
}

fn rows_of(out: &LineageForNodeOut) -> Vec<(String, i64)> {
    out.lineage.iter().map(|l| (l.node_id.clone(), l.tx_range.1)).collect()
}

// ---------------------------------------------------------------------------- lineage_for_node

#[test]
fn the_tail_of_a_split_returns_the_parents_lineage_too() {
    let conn = db();
    let (a, tail) = (nid('a'), nid('t'));
    node(&conn, D1, &a, "init", 0, None);
    node(&conn, D1, &tail, "split", 5, Some(&a));
    lineage(&conn, D1, &a, 1, 2, "refinement", "a1");
    lineage(&conn, D1, &a, 3, 4, "tone_shift", "a2");

    // The tail has no rows of its own, yet its story is the parent's.
    let out = lineage_for_node(&conn, D1, &tail).unwrap();
    assert_eq!(rows_of(&out), [(a.clone(), 2), (a.clone(), 4)], "the query walks up parent_id");
    assert_eq!(out.nodes[0].node_id, tail, "the paragraph asked about comes first");
    assert_eq!((out.nodes[0].witness, out.nodes[0].split_from.as_deref()), (Witness::Alive, Some(a.as_str())));
    assert_eq!(out.nodes[0].lineage_count, 0);
    assert_eq!(out.nodes[1].lineage_count, 2);

    // The head half is not told the tail's story.
    lineage(&conn, D1, &tail, 6, 7, "structural_cut", "t1");
    let head = lineage_for_node(&conn, D1, &a).unwrap();
    assert_eq!(rows_of(&head), [(a.clone(), 2), (a.clone(), 4)]);
    // ... and the tail now has the parent's two rows plus its own, oldest first.
    let tail_out = lineage_for_node(&conn, D1, &tail).unwrap();
    assert_eq!(rows_of(&tail_out), [(a.clone(), 2), (a, 4), (tail, 7)]);
}

#[test]
fn a_deleted_and_merged_paragraph_returns_the_survivor_chain() {
    let conn = db();
    let (b, c, d) = (nid('b'), nid('c'), nid('d'));
    node(&conn, D1, &b, "init", 0, None);
    node(&conn, D1, &c, "init", 1, None);
    node(&conn, D1, &d, "init", 2, None);
    lineage(&conn, D1, &c, 3, 4, "refinement", "c1");
    lineage(&conn, D1, &b, 5, 6, "tone_shift", "b1");
    lineage(&conn, D1, &d, 8, 9, "structural_cut", "d1");
    // C is merged into B, and B is later merged into D: C -> B -> D.
    end_merged(&conn, &c, 7, &b);
    end_merged(&conn, &b, 10, &d);

    let out = lineage_for_node(&conn, D1, &c).unwrap();
    assert_eq!(
        rows_of(&out),
        [(c.clone(), 4), (b.clone(), 6), (d.clone(), 9)],
        "the merged-away paragraph's own history, then every survivor it became"
    );
    let by_id = |id: &str| out.nodes.iter().find(|n| n.node_id == id).unwrap();
    assert_eq!((by_id(&c).witness, by_id(&c).merged_into.as_deref(), by_id(&c).end_tx), (Witness::MergedInto, Some(b.as_str()), Some(7)));
    assert_eq!((by_id(&b).witness, by_id(&b).merged_into.as_deref()), (Witness::MergedInto, Some(d.as_str())));
    assert_eq!((by_id(&d).witness, by_id(&d).merged_into.as_deref()), (Witness::Alive, None));
    assert_eq!(out.nodes[0].node_id, c);
}

#[test]
fn a_deleted_paragraph_says_deleted_and_is_not_attached_to_a_neighbour() {
    let conn = db();
    let (a, gone, near) = (nid('a'), nid('g'), nid('n'));
    for (id, tx) in [(&a, 0), (&gone, 1), (&near, 2)] {
        node(&conn, D1, id, "init", tx, None);
    }
    lineage(&conn, D1, &gone, 3, 4, "abandoned_branch", "g1");
    lineage(&conn, D1, &near, 5, 6, "refinement", "n1");
    end_deleted(&conn, &gone, 7);

    let out = lineage_for_node(&conn, D1, &gone).unwrap();
    assert_eq!(rows_of(&out), [(gone.clone(), 4)], "a deleted paragraph's walk does not wander into the paragraph next to it");
    assert_eq!((out.nodes.len(), out.nodes[0].witness, out.nodes[0].merged_into.clone(), out.nodes[0].end_tx), (1, Witness::Deleted, None, Some(7)));
}

#[test]
fn merging_into_a_survivor_also_brings_in_what_was_merged_into_it() {
    let conn = db();
    let (b, c, e) = (nid('b'), nid('c'), nid('e'));
    for (id, tx) in [(&b, 0), (&c, 1), (&e, 2)] {
        node(&conn, D1, id, "init", tx, None);
    }
    lineage(&conn, D1, &c, 3, 3, "refinement", "c");
    lineage(&conn, D1, &e, 4, 4, "refinement", "e");
    lineage(&conn, D1, &b, 5, 5, "refinement", "b");
    end_merged(&conn, &c, 6, &b);
    end_merged(&conn, &e, 7, &b);
    // B's own view carries both merged-in paragraphs (B1's edge), and so does C's (forward to B, then back to E).
    assert_eq!(rows_of(&lineage_for_node(&conn, D1, &b).unwrap()).len(), 3);
    assert_eq!(rows_of(&lineage_for_node(&conn, D1, &c).unwrap()).len(), 3);
}

#[test]
fn this_walk_is_a_superset_of_b1s_ghost_view_for_every_paragraph() {
    let conn = db();
    let ids: Vec<String> = ['a', 'b', 'c', 'd', 'e', 'f'].iter().map(|c| nid(*c)).collect();
    node(&conn, D1, &ids[0], "init", 0, None);
    node(&conn, D1, &ids[1], "split", 1, Some(&ids[0]));
    node(&conn, D1, &ids[2], "init", 2, None);
    node(&conn, D1, &ids[3], "split", 3, Some(&ids[1]));
    node(&conn, D1, &ids[4], "init", 4, None);
    node(&conn, D1, &ids[5], "paste", 5, Some(&ids[4]));
    for (i, id) in ids.iter().enumerate() {
        lineage(&conn, D1, id, 10 + i as i64, 10 + i as i64, "refinement", &i.to_string());
    }
    end_merged(&conn, &ids[2], 20, &ids[1]);
    end_deleted(&conn, &ids[4], 21);

    for id in &ids {
        let mine: Vec<String> = lineage_for_node(&conn, D1, id).unwrap().lineage.into_iter().map(|l| l.lineage_id).collect();
        for old in b1::lineage_for_node(&conn, D1, id).unwrap() {
            assert!(mine.contains(&old.lineage_id), "{id}: B1 returned {} but the slice-C walk did not", old.lineage_id);
        }
    }
    // And B1's CTE edges are still literally in B1's SQL (so the two walks have not silently diverged on those edges).
    assert!(b1::GHOST_VIEW_SQL.contains("SELECT n.parent_id FROM nodes n JOIN ancestry a ON n.node_id = a.node_id"));
    assert!(b1::GHOST_VIEW_SQL.contains("SELECT n.node_id FROM nodes n JOIN ancestry a ON n.merged_into = a.node_id"));
}

#[test]
fn another_documents_rows_and_unknown_paragraphs_come_back_empty_not_as_errors() {
    let conn = db();
    let a = nid('a');
    node(&conn, D1, &a, "init", 0, None);
    lineage(&conn, D1, &a, 1, 1, "refinement", "a");
    let other_doc = lineage_for_node(&conn, D2, &a).unwrap();
    assert!((other_doc.lineage.is_empty(), other_doc.nodes.is_empty()) == (true, true), "document 2 has no such paragraph");
    let unknown = lineage_for_node(&conn, D1, &nid('z')).unwrap();
    assert_eq!((unknown.node_id.as_str(), unknown.lineage.len(), unknown.nodes.len()), (nid('z').as_str(), 0, 0));
}

#[test]
fn a_cycle_in_bad_data_terminates() {
    let conn = db();
    let (a, b) = (nid('a'), nid('b'));
    node(&conn, D1, &a, "init", 0, None);
    node(&conn, D1, &b, "split", 1, Some(&a));
    conn.execute("UPDATE nodes SET parent_id = ?2 WHERE node_id = ?1", [&a, &b]).unwrap();
    lineage(&conn, D1, &a, 1, 1, "refinement", "a");
    lineage(&conn, D1, &b, 2, 2, "refinement", "b");
    assert_eq!(lineage_for_node(&conn, D1, &a).unwrap().lineage.len(), 2);
}

// ---------------------------------------------------------------------------- lineage_index

#[test]
fn the_index_is_tx_first_ordered_and_marks_high_friction_from_the_containing_burst() {
    let conn = db();
    let (a, b) = (nid('a'), nid('b'));
    node(&conn, D1, &a, "init", 0, None);
    node(&conn, D1, &b, "init", 1, None);
    burst(&conn, D1, &a, 1, 10, 1); // high friction
    burst(&conn, D1, &b, 11, 20, 0);
    lineage(&conn, D1, &b, 15, 18, "tone_shift", "b");
    lineage(&conn, D1, &a, 4, 9, "refinement", "a2"); // inside the high-friction burst, but not at its start
    lineage(&conn, D1, &a, 1, 3, "abandoned_branch", "a1");
    lineage(&conn, D1, &a, 30, 31, "structural_cut", "orphan"); // no burst contains tx 30
    lineage(&conn, D2, &a, 2, 2, "ai_rejection", "other-doc");

    let idx = lineage_index(&conn, D1).unwrap();
    assert_eq!(idx.iter().map(|m| m.tx_first).collect::<Vec<_>>(), [1, 4, 15, 30]);
    assert_eq!(idx.iter().map(|m| m.high_friction).collect::<Vec<_>>(), [true, true, false, false]);
    assert_eq!(idx[0], LineageMilestoneOut { lineage_id: "lin_1_3_a1".into(), node_id: a.clone(), tx_first: 1, classification: "abandoned_branch".into(), high_friction: true });
    assert!(idx.iter().all(|m| m.lineage_id != "lin_2_2_other-doc"), "another document's rows are not the timeline's");
}

// ---------------------------------------------------------------------------- lineage_paragraph_map

/// Everything a statement reads, as `(table, column)`, recorded by SQLite's own authorizer at prepare time.
fn columns_read_by(conn: &mut Connection, f: impl FnOnce(&Connection)) -> Vec<(String, String)> {
    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let sink = Arc::clone(&seen);
    conn.authorizer(Some(move |ctx: rusqlite::hooks::AuthContext<'_>| {
        if let AuthAction::Read { table_name, column_name } = ctx.action {
            sink.lock().unwrap().push((table_name.to_owned(), column_name.to_owned()));
        }
        Authorization::Allow
    }))
    .unwrap();
    f(conn);
    conn.authorizer(None::<fn(rusqlite::hooks::AuthContext<'_>) -> Authorization>).unwrap();
    let mut out = seen.lock().unwrap().clone();
    out.sort();
    out.dedup();
    out
}

const HEAVY: [&str; 3] = ["before_state", "after_state", "inferred_intent"];

#[test]
fn the_paragraph_map_counts_40_rows_over_10_paragraphs_and_never_reads_the_text_columns() {
    let mut conn = db();
    let ids: Vec<String> = "abcdefghij".chars().map(nid).collect();
    for (i, id) in ids.iter().enumerate() {
        node(&conn, D1, id, "init", i as i64, None);
    }
    // 4 rows per paragraph. The latest (greatest tx_last) is `refinement` for even paragraphs, `tone_shift` for odd ones;
    // the earlier rows are a different class, so "the last" is not an accident of insertion order.
    for (i, id) in ids.iter().enumerate() {
        let latest = if i % 2 == 0 { "refinement" } else { "tone_shift" };
        // Inserted newest-first so rowid order disagrees with time order.
        lineage(&conn, D1, id, 400 + i as i64, 410 + i as i64, latest, &format!("{i}d"));
        lineage(&conn, D1, id, 300 + i as i64, 310 + i as i64, "abandoned_branch", &format!("{i}c"));
        lineage(&conn, D1, id, 200 + i as i64, 210 + i as i64, "structural_cut", &format!("{i}b"));
        lineage(&conn, D1, id, 100 + i as i64, 110 + i as i64, "ai_rejection", &format!("{i}a"));
    }
    // A different document's rows must not be counted.
    node(&conn, D2, &nid('z'), "init", 0, None);
    for t in 0..5 {
        lineage(&conn, D2, &nid('z'), t, t, "refinement", &format!("z{t}"));
    }
    assert_eq!(conn.query_row("SELECT count(*) FROM l3_lineage WHERE doc_id = ?1", [D1], |r| r.get::<_, i64>(0)).unwrap(), 40);

    let mut out = Vec::new();
    let read = columns_read_by(&mut conn, |c| out = paragraph_map(c, D1).unwrap());
    assert_eq!(out.len(), 10);
    for (i, m) in out.iter().enumerate() {
        assert_eq!(m.node_id, ids[i], "ordered by node_id");
        assert_eq!(m.lineage_count, 4);
        assert_eq!(m.last_classification, if i % 2 == 0 { "refinement" } else { "tone_shift" });
    }

    for (table, column) in &read {
        assert!(!HEAVY.contains(&column.as_str()), "paragraph_map read {table}.{column}");
    }
    assert!(read.iter().all(|(t, _)| t == "l3_lineage"), "and it touches only l3_lineage: {read:?}");
    // The harness is not blind: B1's full read of the same table does read the text columns.
    let full = columns_read_by(&mut conn, |c| drop(b1::lineage_for_node(c, D1, &ids[0]).unwrap()));
    assert!(full.iter().any(|(_, c)| c == "before_state") && full.iter().any(|(_, c)| c == "after_state"));
    // The SQL text itself names none of them either.
    for heavy in HEAVY {
        assert!(!PARAGRAPH_MAP_SQL.contains(heavy) && !INDEX_SQL.contains(heavy), "{heavy} is named in a narrow query");
    }
}

#[test]
fn the_index_reads_no_lineage_text_either() {
    let mut conn = db();
    let a = nid('a');
    node(&conn, D1, &a, "init", 0, None);
    burst(&conn, D1, &a, 1, 5, 1);
    lineage(&conn, D1, &a, 2, 3, "refinement", "a");
    let read = columns_read_by(&mut conn, |c| assert_eq!(lineage_index(c, D1).unwrap().len(), 1));
    assert!(read.iter().all(|(_, c)| !HEAVY.contains(&c.as_str())), "{read:?}");
    assert!(read.iter().all(|(t, _)| t == "l3_lineage" || t == "l2_bursts"), "{read:?}");
}

#[test]
fn the_paragraph_map_is_one_statement_whatever_the_paragraph_count() {
    // An N+1 would show up as work that grows with the number of paragraphs. Count what the authorizer is asked to
    // approve (one SELECT action per select-core SQLite prepares) for 8 paragraphs and for 40: the numbers must match.
    fn selects_for(paragraphs: usize) -> usize {
        let mut conn = db();
        for i in 0..paragraphs {
            let id = format!("n_{i:012}");
            node(&conn, D1, &id, "init", i as i64, None);
            lineage(&conn, D1, &id, 1 + i as i64, 1 + i as i64, "refinement", &i.to_string());
        }
        let selects = Arc::new(Mutex::new(0usize));
        let counter = Arc::clone(&selects);
        conn.authorizer(Some(move |ctx: rusqlite::hooks::AuthContext<'_>| {
            if matches!(ctx.action, AuthAction::Select) {
                *counter.lock().unwrap() += 1;
            }
            Authorization::Allow
        }))
        .unwrap();
        let out = paragraph_map(&conn, D1).unwrap();
        conn.authorizer(None::<fn(rusqlite::hooks::AuthContext<'_>) -> Authorization>).unwrap();
        assert_eq!(out.len(), paragraphs);
        let n = *selects.lock().unwrap();
        n
    }
    let (few, many) = (selects_for(8), selects_for(40));
    assert!(few >= 1);
    assert_eq!(few, many, "the work the map prepares does not grow with the number of paragraphs");
}

#[test]
fn the_query_plans_are_recorded_and_the_walk_uses_the_l3_node_index() {
    let conn = db();
    let plan = |sql: &str, two_params: bool| -> Vec<String> {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let a = nid('a');
        let rows = if two_params {
            stmt.query_map(params![D1, a], |r| r.get::<_, String>(3)).unwrap().collect::<rusqlite::Result<Vec<_>>>()
        } else {
            stmt.query_map(params![D1], |r| r.get::<_, String>(3)).unwrap().collect::<rusqlite::Result<Vec<_>>>()
        };
        rows.unwrap()
    };
    let walk = plan(&lineage_rows_sql(), true);
    let map = plan(PARAGRAPH_MAP_SQL, false);
    let idx = plan(INDEX_SQL, false);
    println!("PLAN lineage_for_node rows: {walk:#?}");
    println!("PLAN paragraph_map: {map:#?}");
    println!("PLAN lineage_index: {idx:#?}");
    // What is true, and all this test claims: the per-node walk looks `l3_lineage` up by `l3_node` (a SEARCH), and the
    // map's single pass over `l3_lineage` is in `l3_node` order (so no temp b-tree to group by node). There is NO index
    // on `l3_lineage(doc_id)` and slice C may not add one (no migration), so the map and the index still visit every
    // row of every document and filter on `doc_id` per row: linear in the lineage table, one pass, no per-paragraph
    // statements. `lineage_index` is a plain SCAN of `l3_lineage` plus an indexed probe of `l2_bursts` per row.
    assert!(walk.iter().any(|d| d.starts_with("SEARCH l USING INDEX l3_node")), "walk plan: {walk:?}");
    assert!(map.iter().any(|d| d.contains("SCAN l3_lineage USING INDEX l3_node")), "map plan: {map:?}");
    assert!(idx.iter().any(|d| d.contains("SEARCH b USING INDEX sqlite_autoindex_l2_bursts_1")), "index plan: {idx:?}");
}

// ---------------------------------------------------------------------------- empty, read-only, no migration

#[test]
fn an_empty_document_answers_empty_everywhere_without_error() {
    let conn = db();
    assert!(lineage_index(&conn, D1).unwrap().is_empty());
    assert!(paragraph_map(&conn, D1).unwrap().is_empty());
    let one = lineage_for_node(&conn, D1, &nid('a')).unwrap();
    assert!(one.lineage.is_empty() && one.nodes.is_empty());
    // A document id that was never created is the same.
    assert!(lineage_index(&conn, &"0".repeat(32)).unwrap().is_empty());
    assert!(paragraph_map(&conn, &"0".repeat(32)).unwrap().is_empty());
}

#[test]
fn all_three_reads_work_on_a_query_only_connection_so_they_cannot_write() {
    let conn = db();
    let a = nid('a');
    node(&conn, D1, &a, "init", 0, None);
    burst(&conn, D1, &a, 1, 5, 0);
    lineage(&conn, D1, &a, 2, 3, "refinement", "a");
    let before: Vec<i64> = ["docs", "nodes", "l1_events", "l2_bursts", "l3_lineage", "l3_jobs", "taste_traits"]
        .iter()
        .map(|t| conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0)).unwrap())
        .collect();
    conn.pragma_update(None, "query_only", true).unwrap();
    assert!(conn.execute("DELETE FROM l3_lineage", []).is_err(), "the harness: query_only really refuses a write");
    assert_eq!(lineage_for_node(&conn, D1, &a).unwrap().lineage.len(), 1);
    assert_eq!(lineage_index(&conn, D1).unwrap().len(), 1);
    assert_eq!(paragraph_map(&conn, D1).unwrap().len(), 1);
    conn.pragma_update(None, "query_only", false).unwrap();
    let after: Vec<i64> = ["docs", "nodes", "l1_events", "l2_bursts", "l3_lineage", "l3_jobs", "taste_traits"]
        .iter()
        .map(|t| conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0)).unwrap())
        .collect();
    assert_eq!(before, after);
}

#[test]
fn slice_c_needs_no_migration_of_its_own_and_its_reads_run_on_the_latest_schema() {
    // `db()` is `open_memory`: every shipped migration, applied by the app's own migrator. If any read here needed a
    // column or index that does not exist, one of the tests above would have failed to prepare its statement.
    let mut conn = Connection::open_in_memory().unwrap();
    migrate::to_latest(&mut conn).unwrap();
    assert_eq!(migrate::latest_version(), 9, "slice C added no migration; 0009 adds the projection's attribution");
    assert_eq!(migrate::user_version(&conn).unwrap(), 9);
    assert!(lineage_index(&conn, D1).unwrap().is_empty());
    assert!(paragraph_map(&conn, D1).unwrap().is_empty());
    assert!(lineage_for_node(&conn, D1, &nid('a')).unwrap().nodes.is_empty());
}

#[test]
fn the_ghost_module_never_writes_in_its_source() {
    let src = include_str!("ghost.rs");
    let code = src.split("#[cfg(test)]").next().unwrap();
    for word in ["INSERT", "UPDATE ", "DELETE", "DROP", "ALTER", "CREATE", "REPLACE INTO", "execute("] {
        assert!(!code.contains(word), "ghost.rs production code mentions {word:?}");
    }
}

// ---------------------------------------------------------------------------- wire shape

#[test]
fn the_dtos_are_camel_case_and_say_nothing_about_a_gone_paragraphs_text() {
    let conn = db();
    let (c, b) = (nid('c'), nid('b'));
    node(&conn, D1, &b, "init", 0, None);
    node(&conn, D1, &c, "split", 1, Some(&b));
    lineage(&conn, D1, &c, 2, 3, "refinement", "c");
    end_merged(&conn, &c, 4, &b);
    let v = serde_json::to_value(lineage_for_node(&conn, D1, &c).unwrap()).unwrap();
    assert_eq!(v["nodeId"], c);
    assert_eq!(v["lineage"][0]["txRange"], serde_json::json!([2, 3]));
    for k in ["lineageId", "beforeState", "afterState", "inferredIntent", "aiInvolvement", "modelId", "createdMs", "classification"] {
        assert!(v["lineage"][0].get(k).is_some(), "lineage row has {k}");
    }
    assert_eq!(v["nodes"][0]["witness"], "merged_into");
    assert_eq!(v["nodes"][0]["mergedInto"], b);
    assert_eq!(v["nodes"][0]["splitFrom"], b);
    assert_eq!(v["nodes"][0]["endTx"], 4);
    assert_eq!(v["nodes"][1]["witness"], "alive");
    // The walked-node shape has no text field at all: a gone paragraph's text is not here to be mistaken for anything.
    assert!(v["nodes"][0].as_object().unwrap().keys().all(|k| !k.to_lowercase().contains("text")));

    let milestone = serde_json::to_value(&lineage_index(&conn, D1).unwrap()[0]).unwrap();
    assert_eq!(milestone, serde_json::json!({ "lineageId": "lin_2_3_c", "nodeId": c, "txFirst": 2, "classification": "refinement", "highFriction": false }));
    let mark = serde_json::to_value(&paragraph_map(&conn, D1).unwrap()[0]).unwrap();
    assert_eq!(mark, serde_json::json!({ "nodeId": c, "lineageCount": 1, "lastClassification": "refinement" }));
}

#[test]
fn node_ids_are_validated_at_the_boundary() {
    use crate::store::wire::validate_node_id;
    assert!(validate_node_id("n_aaaaaaaaaaaa").is_ok());
    assert!(validate_node_id("n_0123456789az").is_ok());
    for bad in ["", "n_", "n_aaaaaaaaaaa", "n_aaaaaaaaaaaaa", "N_aaaaaaaaaaaa", "n_AAAAAAAAAAAA", "x_aaaaaaaaaaaa", "n_aaaaaaaaaaa'"] {
        assert!(validate_node_id(bad).is_err(), "{bad:?} must be refused");
    }
}
