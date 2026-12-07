// Included into `store::policy` by `include!`, so these tests are addressable as `store::policy::<name>`.
// Real SQLite, the app's own migrations, no keychain and no network.

use super::*;
use crate::store::{changes, migrate, open_memory, Key};

const D: &str = "d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1";

fn db() -> Connection {
    let conn = open_memory(&Key::random()).unwrap();
    conn.execute("INSERT INTO docs (doc_id, title, created_ms) VALUES (?1, 't', 1)", [D]).unwrap();
    conn
}

fn set(conn: &mut Connection, flag: bool) -> bool {
    let tx = conn.transaction().unwrap();
    let changed = set_vault_only(&tx, D, flag, 10).unwrap();
    tx.commit().unwrap();
    changed
}

#[test]
fn a_document_is_not_vault_only_unless_the_author_says_so() {
    let conn = db();
    assert!(!vault_only(&conn, D).unwrap(), "the migration's default is 0");
    // A document that does not exist yet is not vault-only either: the flag is set on a row, not guessed.
    assert!(!vault_only(&conn, "d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2").unwrap());
}

#[test]
fn the_flag_is_a_write_that_says_whether_it_changedanything() {
    let mut conn = db();
    assert!(set(&mut conn, true), "off -> on is a change");
    assert!(vault_only(&conn, D).unwrap());
    assert!(!set(&mut conn, true), "idempotent: no second commit");
    assert!(set(&mut conn, false), "on -> off is a change too");
    assert!(!vault_only(&conn, D).unwrap());
    assert!(!set(&mut conn, false));
}

#[test]
fn the_column_is_a_one_way_integer_the_schema_enforces() {
    let conn = db();
    let bad = conn.execute("UPDATE docs SET vault_only = 2 WHERE doc_id = ?1", [D]);
    assert!(bad.is_err(), "the CHECK is the contract, not a convention: {bad:?}");
}

#[test]
fn the_taste_profile_carries_the_flag_because_it_is_the_same_row_and_the_same_panel() {
    let mut conn = db();
    assert!(!crate::store::taste::build_profile(&conn, D, 1).unwrap().settings.vault_only);
    set(&mut conn, true);
    let p = crate::store::taste::build_profile(&conn, D, 1).unwrap();
    assert!(p.settings.vault_only, "one reader for the panel: scope and promise are read together");
    // …and it is not a taste trait: the effective profile is unchanged by it.
    assert!(p.effective.traits.is_empty());
}

#[test]
fn the_layer_three_worker_gets_no_jobs_for_a_vault_only_document() {
    let mut conn = db();
    let tx = conn.transaction().unwrap();
    changes::ensure_doc(&tx, "d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2", 1).unwrap();
    tx.commit().unwrap();

    assert!(!crate::store::lineage::doc_is_excluded(&conn, D).unwrap());
    set(&mut conn, true);
    assert!(
        crate::store::lineage::doc_is_excluded(&conn, D).unwrap(),
        "the promise has to reach the worker, not just the panel"
    );
    assert!(!crate::store::lineage::doc_is_excluded(&conn, "d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2d2").unwrap(), "per document");
}

#[test]
fn the_flag_lives_on_a_migrated_row_and_the_schema_is_at_seven() {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate::to_latest(&mut conn).unwrap();
    assert_eq!(migrate::latest_version(), 7);
    assert_eq!(migrate::user_version(&conn).unwrap(), 7);
    conn.execute("INSERT INTO docs (doc_id, title, created_ms) VALUES (?1, 't', 1)", [D]).unwrap();
    let v: i64 = conn.query_row("SELECT vault_only FROM docs WHERE doc_id = ?1", [D], |r| r.get(0)).unwrap();
    assert_eq!(v, 0, "an existing row reads the default, no backfill needed");
}
