// Included into `store::taste` by `include!`. Real SQLite, real migrations, no keychain, no network.
// The acceptance tests that need a whole vault (reset keeps L1/L2/L3 row counts, scoped resets, soft retire, the
// excluded gate, the mute reaching the extractor) live in `workers::l3`, whose harness already has real Layer 1,
// Layer 2 and Layer 3 rows.

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::types::Value;

use super::{count, doc_id, migrate, open_memory, seed_rows, Key};
use crate::core::taste::{reset_watermark, ResetTarget};

const D1: &str = "d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1";

fn db() -> Connection {
    let conn = open_memory(&Key::random()).unwrap();
    conn.execute("INSERT INTO docs (doc_id, title, created_ms) VALUES (?1, 'one', 1)", [D1]).unwrap();
    conn
}

fn add_trait(conn: &Connection, scope: &str, doc: Option<&str>, statement: &str, observed_ms: i64, weight: f64, state: &str) -> i64 {
    conn.query_row(
        "INSERT INTO taste_traits (scope, doc_id, statement, evidence_json, observed_from_tx, observed_ms, weight, state, state_ms, model_id)
         VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, ?7, ?8, 'm') RETURNING trait_id",
        params![
            scope,
            doc,
            statement,
            r#"{"lineage_ids":["lin_1_1_1","lin_2_2_1"],"tx_ranges":[[1,1],[2,2]]}"#,
            observed_ms,
            weight,
            state,
            (state != "active").then_some(observed_ms + 1)
        ],
        |r| r.get(0),
    )
    .unwrap()
}

fn write<T>(conn: &mut Connection, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> T {
    let tx = conn.transaction().unwrap();
    let out = f(&tx).unwrap();
    tx.commit().unwrap();
    out
}

// ---------------------------------------------------------------------------- migration 0001 -> 0004

const SCRIPTS_0001_TO_0003: [&str; 3] = [
    include_str!("../../migrations/0001_init.sql"),
    include_str!("../../migrations/0002_commit_seq.sql"),
    include_str!("../../migrations/0003_model_configs.sql"),
];

fn schema_objects(conn: &Connection, kind: &str) -> BTreeMap<String, i64> {
    let mut stmt = conn.prepare("SELECT name, rootpage FROM sqlite_master WHERE type = ?1").unwrap();
    let rows = stmt.query_map([kind], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

fn dump(conn: &Connection, table: &str) -> Vec<Vec<Value>> {
    let mut stmt = conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
    let n = stmt.column_count();
    let rows = stmt.query_map([], |r| (0..n).map(|i| r.get::<_, Value>(i)).collect::<rusqlite::Result<Vec<_>>>()).unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

#[test]
fn migration_0001_to_0004_on_a_populated_database_loses_nothing_and_rebuilds_nothing() {
    // Plaintext in-memory database: this test is about the SQL, not the cipher. Migrations 0001-0003 are applied
    // exactly as the app applied them in Phase 1-3, `user_version` says so, and the database is POPULATED, one row
    // in each table the taste profile must never disturb, before 0004 is applied by the app's own migrator.
    let mut conn = Connection::open_in_memory().unwrap();
    for script in SCRIPTS_0001_TO_0003 {
        conn.execute_batch(script).unwrap();
    }
    conn.pragma_update(None, "user_version", 3).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();

    let d = doc_id(1);
    let tx = conn.transaction().unwrap();
    seed_rows(&tx, &d, 5, b"change bytes").unwrap(); // docs + am_changes + nodes + l1_events
    tx.execute(
        "INSERT INTO l2_bursts (doc_id, node_id, tx_first, tx_last, t_start_ms, t_end_ms, close_reason, chars_ins, chars_del, config_json)
         VALUES (?1, 'n_000000000005', 1, 1, 10, 20, 'pause', 1, 0, '{}')",
        [&d],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO l3_lineage (lineage_id, doc_id, node_id, tx_first, tx_last, classification, before_state, after_state,
                                 inferred_intent, ai_involvement, model_id, created_ms)
         VALUES ('lin_1_1_1', ?1, 'n_000000000005', 1, 1, 'refinement', 'b', 'a', 'tightened', 'none', 'm', 30)",
        [&d],
    )
    .unwrap();
    tx.execute("INSERT INTO l3_jobs (doc_id, tx_first, tx_last, state) VALUES (?1, 1, 1, 'done')", [&d]).unwrap();
    tx.commit().unwrap();

    let populated = ["docs", "am_changes", "nodes", "l1_events", "l2_bursts", "l3_lineage", "l3_jobs", "model_configs", "store_meta"];
    for t in populated {
        assert!(!dump(&conn, t).is_empty(), "{t} must be populated before the migration, or the test proves nothing");
    }
    let before_tables = schema_objects(&conn, "table");
    let before_indexes = schema_objects(&conn, "index");
    let before_triggers = schema_objects(&conn, "trigger");
    let before_rows: BTreeMap<String, Vec<Vec<Value>>> = before_tables.keys().map(|t| (t.clone(), dump(&conn, t))).collect();
    assert_eq!(migrate::user_version(&conn).unwrap(), 3);

    // Stop at 4: this test asserts what 0004 did, and 0005 legitimately adds its own tables and triggers.
    migrate::to_version(&mut conn, 4).unwrap();
    assert_eq!(migrate::user_version(&conn).unwrap(), 4);
    assert!(migrate::latest_version() >= 4);

    // 1. No row lost; every prior row reads back unchanged. `docs` gained two trailing columns, so compare the old prefix.
    for (table, old) in &before_rows {
        let now = dump(&conn, table);
        assert_eq!(now.len(), old.len(), "{table}: row count changed");
        for (a, b) in now.iter().zip(old) {
            assert_eq!(&a[..b.len()], &b[..], "{table}: a prior row no longer reads back");
        }
    }
    // The new columns read their defaults on the pre-existing row, not NULL.
    let (scope, reset): (String, Option<i64>) =
        conn.query_row("SELECT taste_scope, taste_reset_at FROM docs WHERE doc_id = ?1", [&d], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((scope.as_str(), reset), ("global", None));

    // 2. No table rebuild: a rebuild allocates a new b-tree, so every old table keeps its `rootpage`; and it would drop
    //    the indexes and the append-only triggers with it.
    let after_tables = schema_objects(&conn, "table");
    for (name, root) in &before_tables {
        assert_eq!(after_tables.get(name), Some(root), "table {name} was rebuilt (its rootpage moved) or dropped");
    }
    let after_indexes = schema_objects(&conn, "index");
    for (name, root) in &before_indexes {
        assert_eq!(after_indexes.get(name), Some(root), "index {name} was rebuilt or dropped");
    }
    assert_eq!(schema_objects(&conn, "trigger"), before_triggers, "no trigger may be dropped or added by 0004");
    assert!(conn.execute("UPDATE l1_events SET inserted = 'x'", []).is_err(), "the append-only trigger still bites");
    assert!(conn.execute("DELETE FROM am_changes", []).is_err());

    // 3. What 0004 added is exactly the taste schema, and it starts empty.
    let added: Vec<String> = after_tables.keys().filter(|k| !before_tables.contains_key(*k)).cloned().collect();
    assert_eq!(added, vec!["author_rules".to_string(), "taste_settings".to_string(), "taste_traits".to_string()]);
    for t in &added {
        assert_eq!(count(&conn, t), 0, "{t} starts empty");
    }
    assert!(conn.execute("UPDATE docs SET taste_scope = 'bogus'", []).is_err(), "the new CHECK bites on the old table");
}

// ---------------------------------------------------------------------------- the schema's own constraints

#[test]
fn the_taste_schema_constraints_bite_and_the_global_settings_row_fits() {
    let conn = db();
    let exec = |sql: &str| conn.execute(sql, []);

    // The global row (doc_id NULL) is storable, and there can be only one.
    exec("INSERT INTO taste_settings (scope, doc_id, reset_at_ms, updated_ms) VALUES ('global', NULL, NULL, 1)").unwrap();
    assert!(exec("INSERT INTO taste_settings (scope, doc_id, reset_at_ms, updated_ms) VALUES ('global', NULL, 5, 2)").is_err());
    // One per document, and a document row needs a document (and a global row must not have one).
    exec(&format!("INSERT INTO taste_settings (scope, doc_id, reset_at_ms, updated_ms) VALUES ('document', '{D1}', NULL, 1)")).unwrap();
    assert!(exec(&format!("INSERT INTO taste_settings (scope, doc_id, reset_at_ms, updated_ms) VALUES ('document', '{D1}', 1, 2)")).is_err());
    assert!(exec("INSERT INTO taste_settings (scope, doc_id, reset_at_ms, updated_ms) VALUES ('document', NULL, NULL, 1)").is_err());
    assert!(exec(&format!("INSERT INTO taste_settings (scope, doc_id, reset_at_ms, updated_ms) VALUES ('global', '{D1}', NULL, 1)")).is_err());
    assert!(exec("INSERT INTO taste_settings (scope, doc_id, reset_at_ms, updated_ms) VALUES ('galaxy', NULL, NULL, 1)").is_err());
    // A document row for a document that does not exist is a foreign-key error.
    assert!(exec("INSERT INTO taste_settings (scope, doc_id, reset_at_ms, updated_ms) VALUES ('document', 'ffffffffffffffffffffffffffffffff', NULL, 1)").is_err());

    let ins = |scope: &str, doc: Option<&str>, st: &str, state: &str, state_ms: Option<i64>, w: f64| {
        conn.execute(
            "INSERT INTO taste_traits (scope, doc_id, statement, evidence_json, observed_from_tx, observed_ms, weight, state, state_ms, model_id)
             VALUES (?1, ?2, ?3, '{}', 1, 1, ?4, ?5, ?6, 'm')",
            params![scope, doc, st, w, state, state_ms],
        )
    };
    assert!(ins("global", None, "ok", "active", None, 1.0).is_ok());
    assert!(ins("global", None, "", "active", None, 1.0).is_err(), "empty statement");
    assert!(ins("global", None, &"x".repeat(281), "active", None, 1.0).is_err(), "281 chars");
    assert!(ins("global", None, &"x".repeat(280), "active", None, 1.0).is_ok());
    assert!(ins("global", None, "w", "active", None, -0.5).is_err(), "negative weight");
    assert!(ins("global", None, "s", "bogus", None, 1.0).is_err());
    assert!(ins("global", None, "s", "active", Some(5), 1.0).is_err(), "active must have no state_ms");
    assert!(ins("global", None, "s", "pinned", None, 1.0).is_err(), "pinned must have a state_ms");
    assert!(ins("global", None, "s", "muted", Some(5), 1.0).is_ok());
    assert!(ins("global", Some(D1), "s", "active", None, 1.0).is_err(), "a global trait has no document");
    assert!(ins("document", None, "s", "active", None, 1.0).is_err(), "a document trait needs one");
    assert!(ins("document", Some(D1), "s", "active", None, 1.0).is_ok());

    let rule = |scope: &str, doc: Option<&str>, text: &str| {
        conn.execute("INSERT INTO author_rules (scope, doc_id, rule_text, created_ms) VALUES (?1, ?2, ?3, 1)", params![scope, doc, text])
    };
    assert!(rule("global", None, "third person only").is_ok());
    assert!(rule("global", None, "").is_err());
    assert!(rule("global", None, &"x".repeat(281)).is_err());
    assert!(rule("document", None, "x").is_err());
    assert!(rule("global", Some(D1), "x").is_err());
    assert!(rule("document", Some(D1), "no em-dashes").is_ok());
}

// ---------------------------------------------------------------------------- writes

#[test]
fn a_reset_writes_a_watermark_and_only_ever_moves_it_forward() {
    let mut conn = db();
    write(&mut conn, |tx| apply_reset(tx, &reset_watermark(ResetTarget::Global, 500), 500));
    write(&mut conn, |tx| apply_reset(tx, &reset_watermark(ResetTarget::Global, 300), 600)); // a clock that stepped back
    let s = load_settings(&conn, D1).unwrap();
    assert_eq!(s.global_reset_at_ms, Some(500), "an earlier instant never un-resets");
    assert_eq!(s.doc_reset_at_ms, None, "a global reset does not touch the document's watermark");
    assert_eq!(count(&conn, "taste_settings"), 1, "one global row, upserted");

    write(&mut conn, |tx| apply_reset(tx, &reset_watermark(ResetTarget::Global, 900), 900));
    assert_eq!(load_settings(&conn, D1).unwrap().global_reset_at_ms, Some(900));

    write(&mut conn, |tx| apply_reset(tx, &reset_watermark(ResetTarget::Document(D1.into()), 700), 700));
    let s = load_settings(&conn, D1).unwrap();
    assert_eq!((s.global_reset_at_ms, s.doc_reset_at_ms), (Some(900), Some(700)));
    // The document watermark is mirrored into `docs.taste_reset_at` (kept in step, one transaction); the global one is not.
    let mirror: Option<i64> = conn.query_row("SELECT taste_reset_at FROM docs WHERE doc_id = ?1", [D1], |r| r.get(0)).unwrap();
    assert_eq!(mirror, Some(700));
    assert_eq!(count(&conn, "taste_settings"), 2);
}

#[test]
fn a_document_that_has_no_row_yet_can_still_be_reset_and_scoped_and_keeps_its_scope_after_its_first_change() {
    let mut conn = open_memory(&Key::random()).unwrap(); // no docs row at all
    let fresh = doc_id(9);
    assert_eq!(load_settings(&conn, &fresh).unwrap().doc_scope, DocScope::Global, "unknown document reads as the default");

    write(&mut conn, |tx| set_doc_scope(tx, &fresh, DocScope::Excluded, 50));
    assert_eq!(load_settings(&conn, &fresh).unwrap().doc_scope, DocScope::Excluded, "settable before the first keystroke");
    // The first real change arrives later: `ensure_doc` is INSERT OR IGNORE, so it must not revert the scope.
    write(&mut conn, |tx| changes::ensure_doc(tx, &fresh, 99));
    let (scope, created): (String, i64) =
        conn.query_row("SELECT taste_scope, created_ms FROM docs WHERE doc_id = ?1", [&fresh], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((scope.as_str(), created), ("excluded", 50));
    // And it is revocable.
    write(&mut conn, |tx| set_doc_scope(tx, &fresh, DocScope::Global, 60));
    assert_eq!(load_settings(&conn, &fresh).unwrap().doc_scope, DocScope::Global);

    let other = doc_id(8);
    write(&mut conn, |tx| apply_reset(tx, &reset_watermark(ResetTarget::Document(other.clone()), 70), 70));
    assert_eq!(load_settings(&conn, &other).unwrap().doc_reset_at_ms, Some(70));
}

#[test]
fn muting_and_unmuting_leave_the_evidence_byte_for_byte() {
    let mut conn = db();
    let id = add_trait(&conn, "global", None, "uses short declaratives", 100, 1.0, "active");
    let evidence = |c: &Connection| -> String { c.query_row("SELECT evidence_json FROM taste_traits WHERE trait_id = ?1", [id], |r| r.get(0)).unwrap() };
    let original = evidence(&conn);

    write(&mut conn, |tx| apply_state(tx, &StatePlan { trait_id: id, state: TraitState::Muted, state_ms: Some(200) }));
    let (state, state_ms): (String, Option<i64>) =
        conn.query_row("SELECT state, state_ms FROM taste_traits WHERE trait_id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((state.as_str(), state_ms), ("muted", Some(200)));
    assert_eq!(evidence(&conn), original, "muting does not touch the evidence behind a trait");

    write(&mut conn, |tx| apply_state(tx, &StatePlan { trait_id: id, state: TraitState::Active, state_ms: None }));
    assert_eq!(evidence(&conn), original);
    assert_eq!(count(&conn, "taste_traits"), 1, "the row never left");
    // A plan for a trait that does not exist is an error, not a silent no-op.
    let tx = conn.transaction().unwrap();
    assert!(apply_state(&tx, &StatePlan { trait_id: 9_999, state: TraitState::Muted, state_ms: Some(1) }).is_err());
}

#[test]
fn the_profile_says_why_each_trait_is_or_is_not_in_the_context() {
    let mut conn = db();
    let old = add_trait(&conn, "global", None, "old inference", 100, 1.0, "active");
    let new = add_trait(&conn, "global", None, "new inference", 900, 1.0, "active");
    let pinned = add_trait(&conn, "global", None, "ratified", 950, 0.1, "pinned");
    let muted = add_trait(&conn, "global", None, "refused", 100, 9.0, "muted");
    let mine = add_trait(&conn, "document", Some(D1), "this essay only", 950, 1.0, "active");
    write(&mut conn, |tx| apply_reset(tx, &reset_watermark(ResetTarget::Global, 500), 500));

    let p = build_profile(&conn, D1, 1_000).unwrap();
    let status = |id: i64| p.traits.iter().find(|t| t.trait_id == id).unwrap().status;
    assert_eq!(status(old), TraitStatus::SetAside, "observed before the watermark: still listed, still has its evidence");
    assert_eq!(status(new), TraitStatus::InContext);
    assert_eq!(status(pinned), TraitStatus::InContext);
    assert_eq!(status(muted), TraitStatus::Muted);
    assert_eq!(status(mine), TraitStatus::InContext);
    assert_eq!(p.traits.len(), 5, "everything in view is listed, in force or not");
    let old_trait = p.traits.iter().find(|t| t.trait_id == old).unwrap();
    assert_eq!((old_trait.evidence_count, old_trait.evidence.lineage_ids.len()), (2, 2), "evidence survives the reset");
    assert_eq!(p.effective.traits.iter().map(|t| t.trait_id).collect::<Vec<_>>(), vec![pinned, new, mine]);
    assert_eq!(p.effective.negative.iter().map(|n| n.trait_id).collect::<Vec<_>>(), vec![muted]);
    assert_eq!((p.settings.doc_scope, p.settings.global_reset_at_ms), ("global", Some(500)));

    // What the document sees depends on its scope; the rows do not move.
    write(&mut conn, |tx| set_doc_scope(tx, D1, DocScope::DocumentOnly, 1_100));
    let p = build_profile(&conn, D1, 1_200).unwrap();
    assert_eq!(p.traits.iter().map(|t| t.trait_id).collect::<Vec<_>>(), vec![mine], "document_only lists this document's traits only");
    write(&mut conn, |tx| set_doc_scope(tx, D1, DocScope::Excluded, 1_300));
    let p = build_profile(&conn, D1, 1_400).unwrap();
    assert!(p.traits.is_empty() && p.rules.is_empty() && p.effective.traits.is_empty() && p.effective.negative.is_empty());
    assert_eq!(count(&conn, "taste_traits"), 5, "excluded hides rows from the view; it deletes none");
}

#[test]
fn muted_statements_are_what_layer_3_is_told_and_a_reset_does_not_forget_them() {
    let mut conn = db();
    add_trait(&conn, "global", None, "global refusal", 100, 1.0, "muted");
    add_trait(&conn, "document", Some(D1), "essay refusal", 100, 1.0, "muted");
    add_trait(&conn, "global", None, "still trusted", 100, 1.0, "active");
    let other = doc_id(2);
    conn.execute("INSERT INTO docs (doc_id, title, created_ms) VALUES (?1, '', 1)", [&other]).unwrap();
    add_trait(&conn, "document", Some(&other), "another essay's refusal", 100, 1.0, "muted");

    assert_eq!(muted_statements(&conn, D1).unwrap(), vec!["global refusal".to_string(), "essay refusal".to_string()]);
    write(&mut conn, |tx| apply_reset(tx, &reset_watermark(ResetTarget::Global, 10_000), 10_000));
    assert_eq!(muted_statements(&conn, D1).unwrap().len(), 2, "a reset forgets what was inferred, not what was refused");
    write(&mut conn, |tx| set_doc_scope(tx, D1, DocScope::DocumentOnly, 11_000));
    assert_eq!(muted_statements(&conn, D1).unwrap(), vec!["essay refusal".to_string()]);
    write(&mut conn, |tx| set_doc_scope(tx, D1, DocScope::Excluded, 12_000));
    assert!(muted_statements(&conn, D1).unwrap().is_empty(), "an excluded document receives no profile at all");
}

#[test]
fn the_wire_parsers_are_strict_and_a_profile_refusal_is_a_bad_request_not_a_failing_disk() {
    use super::wire::{self, ApiError};
    use crate::core::taste::TasteError;

    assert_eq!(wire::parse_trait_state("pinned").unwrap(), TraitState::Pinned);
    for bad in ["", "Pinned", "deleted", "muted "] {
        assert!(wire::parse_trait_state(bad).is_err(), "{bad:?}");
    }
    assert_eq!(wire::parse_doc_scope("document_only").unwrap(), DocScope::DocumentOnly);
    assert!(wire::parse_doc_scope("document").is_err(), "'document' is a rule scope, not a document scope");
    assert_eq!(wire::parse_rule_scope("document").unwrap(), Scope::Document);
    assert!(wire::parse_rule_scope("document_only").is_err());
    assert!(wire::validate_row_id("trait_id", 1).is_ok());
    assert!(wire::validate_row_id("trait_id", 0).is_err() && wire::validate_row_id("trait_id", -4).is_err());

    // A global reset takes no document (a stray id must not make it look scoped); a document reset needs a valid one.
    assert_eq!(wire::parse_reset_target("global", None).unwrap(), ResetTarget::Global);
    assert!(wire::parse_reset_target("global", Some(D1)).is_err());
    assert_eq!(wire::parse_reset_target("document", Some(D1)).unwrap(), ResetTarget::Document(D1.into()));
    assert!(wire::parse_reset_target("document", None).is_err());
    assert!(wire::parse_reset_target("document", Some("not-a-doc-id")).is_err());
    assert!(wire::parse_reset_target("galaxy", None).is_err());

    let refusal = ApiError::from_write(&StoreError::Taste(TasteError::CrossScope(9)));
    assert_eq!(refusal.code, "invalid", "the profile's own refusal must not read as a lost write");
    assert!(refusal.message.contains("different scope"));
    assert_eq!(ApiError::from_write(&StoreError::Integrity("x".into())).code, "write_failed");

    // The wire shapes: camelCase, evidence pointers present, no field that could hold a key, and a no-op write carries no commit.
    let conn = db();
    add_trait(&conn, "global", None, "uses short declaratives", 100, 1.0, "active");
    let v = serde_json::to_value(build_profile(&conn, D1, 1_000).unwrap()).unwrap();
    assert_eq!(v["traits"][0]["traitId"], 1);
    assert_eq!(v["traits"][0]["evidence"]["lineageIds"], serde_json::json!(["lin_1_1_1", "lin_2_2_1"]));
    assert_eq!(v["traits"][0]["status"], "in_context");
    assert_eq!(v["settings"]["docScope"], "global");
    assert_eq!(v["effective"]["omittedIds"], serde_json::json!([]));
    assert_eq!(serde_json::to_value(TasteWriteOut { changed: false, commit_seq: None }).unwrap(), serde_json::json!({"changed": false, "commitSeq": null}));
}

#[test]
fn this_module_never_deletes() {
    // "Nothing is deleted anywhere": hold the SQL to it by reading the source, minus comments and the tests.
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/store/taste.rs")).unwrap();
    let code = src.split("#[cfg(test)]").next().unwrap();
    for (n, line) in code.lines().enumerate() {
        let l = line.trim_start();
        if l.starts_with("//") {
            continue;
        }
        let up = l.to_uppercase();
        assert!(!up.contains("DELETE") && !up.contains("DROP ") && !up.contains("TRUNCATE"), "taste.rs:{}: {line}", n + 1);
    }
    let sql_and_code: String = code.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
    for table in ["l1_events", "l2_bursts", "l3_lineage", "am_changes", "nodes"] {
        assert!(!sql_and_code.contains(table), "the taste store must never name {table}");
    }
    let core = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/core/taste.rs")).unwrap();
    let core_code = core.split("#[cfg(test)]").next().unwrap();
    // (`crate::net` is spelled in two halves: the crate-wide network scan reads this file too.)
    for banned in ["rusqlite", "std::time", "SystemTime", "Instant", "crate::store", concat!("crate", "::net"), "tauri"] {
        assert!(!core_code.contains(banned), "core::taste is pure: found {banned}");
    }
    let _ = Scope::Global;
}
