// Included into `store` by `include!` so the tests are addressable as `store::<name>`.
// No test here touches the OS keychain: every key is `Key::random()` (guardrail G2).

use std::path::Path;
use std::sync::mpsc;

use rusqlite::Connection;

use self::changes::NewChange;
use self::events::{NewEvent, NewNode};

fn doc_id(n: u8) -> String {
    crate::core::doc_id_from_bytes([n; 16])
}

fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
}

/// doc + one am_change + one node + one l1 event, in the given transaction.
fn seed_rows(tx: &rusqlite::Transaction<'_>, d: &str, hash_byte: u8, bytes: &[u8]) -> crate::store::Result<()> {
    changes::ensure_doc(tx, d, 1)?;
    let hash = [hash_byte; 32];
    changes::append(
        tx,
        &NewChange {
            doc_id: d.to_string(),
            hash,
            actor: vec![7; 16],
            seq: 1,
            author: None,
            am_time_s: 1,
            deps: vec![],
            bytes: bytes.to_vec(),
            ingested_ms: 1,
        },
    )?;
    let node_id = format!("n_{:012}", hash_byte);
    events::insert_node(tx, &NewNode { node_id: &node_id, doc_id: d, born_kind: "init", born_tx: 0, parent_id: None })?;
    events::append(
        tx,
        &NewEvent {
            doc_id: d,
            kind: "change",
            change_hash: Some(&hash),
            ord: 0,
            t_ms: 1,
            actor_pubkey: [9; 32],
            node_id: &node_id,
            op_type: "insert",
            chars_ins: 1,
            chars_del: 0,
            inserted: "a",
            deleted: "",
        },
    )?;
    Ok(())
}

fn db_path(dir: &tempfile::TempDir) -> std::path::PathBuf {
    dir.path().join("stet.db")
}

fn read_all(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_default()
}

#[test]
fn migration_applies_and_is_idempotent() {
    let key = Key::random();
    let mut conn = open_memory(&key).unwrap();
    assert_eq!(migrate::user_version(&conn).unwrap(), migrate::latest_version() as i64);

    let violations: i64 = conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0)).unwrap();
    assert_eq!(violations, 0);

    let tables_before: i64 = count(&conn, "sqlite_master");
    migrate::to_latest(&mut conn).unwrap();
    migrate::to_latest(&mut conn).unwrap();
    assert_eq!(count(&conn, "sqlite_master"), tables_before);
    assert_eq!(migrate::user_version(&conn).unwrap(), migrate::latest_version() as i64);

    for t in [
        "docs", "am_changes", "am_change_deps", "am_snapshots", "nodes", "l1_events", "l2_bursts", "l3_lineage",
        "l3_jobs", "threads", "thread_messages", "proposals", "taste_profile", "keys", "key_seed",
    ] {
        let n: i64 = conn
            .query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1", [t], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "missing table {t}");
    }
}

#[test]
fn docs_accepts_taste_columns_future_migration() {
    // Phase 1's only obligation to Phase 3 (docs/taste-profile.md §7): `docs` must stay ALTER-able,
    // so the taste migration is two ADD COLUMNs and never a table rebuild.
    let key = Key::random();
    let conn = open_memory(&key).unwrap();
    conn.execute(
        "INSERT INTO docs (doc_id, title, created_ms) VALUES (?1, ?2, ?3)",
        rusqlite::params![doc_id(1), "essay one", 1],
    )
    .unwrap();

    // Exactly the migration written in docs/taste-profile.md §5.
    conn.execute_batch(
        "ALTER TABLE docs ADD COLUMN taste_scope TEXT NOT NULL DEFAULT 'global'
           CHECK (taste_scope IN ('global','document_only','excluded'));
         ALTER TABLE docs ADD COLUMN taste_reset_at INTEGER;",
    )
    .unwrap();

    let (scope, reset): (String, Option<i64>) = conn
        .query_row("SELECT taste_scope, taste_reset_at FROM docs WHERE doc_id = ?1", [doc_id(1)], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(scope, "global", "pre-existing rows must read the default, not NULL");
    assert_eq!(reset, None);

    // A column whose CHECK does not bite is decoration.
    let err = conn.execute("UPDATE docs SET taste_scope = 'bogus'", []).expect_err("CHECK must reject").to_string();
    assert!(err.contains("CHECK"), "{err}");

    conn.execute("INSERT INTO docs (doc_id, created_ms) VALUES (?1, ?2)", rusqlite::params![doc_id(2), 2]).unwrap();
    let fresh: String =
        conn.query_row("SELECT taste_scope FROM docs WHERE doc_id = ?1", [doc_id(2)], |r| r.get(0)).unwrap();
    assert_eq!(fresh, "global");
}

#[test]
fn append_only_triggers() {
    let key = Key::random();
    let mut conn = open_memory(&key).unwrap();
    let tx = conn.transaction().unwrap();
    seed_rows(&tx, &doc_id(1), 1, b"change-bytes").unwrap();
    tx.commit().unwrap();

    for (table, update, delete) in [
        ("l1_events", "UPDATE l1_events SET t_ms = 2", "DELETE FROM l1_events"),
        ("am_changes", "UPDATE am_changes SET am_time_s = 2", "DELETE FROM am_changes"),
    ] {
        for stmt in [update, delete] {
            let err = conn.execute(stmt, []).expect_err(stmt).to_string();
            assert!(err.contains("append-only"), "{stmt}: {err}");
            assert!(err.contains(table), "{stmt}: {err}");
        }
        assert_eq!(count(&conn, table), 1, "{table} row must survive");
    }
}

#[test]
fn pragma_state() {
    let dir = tempfile::tempdir().unwrap();
    let key = Key::random();
    let conn = open(&db_path(&dir), &key).unwrap();
    let st = open::pragma_state(&conn).unwrap();
    assert_eq!(st.journal_mode, "wal");
    assert_eq!(st.synchronous, 2);
    assert!(st.foreign_keys);
}

#[test]
fn encrypted_at_rest() {
    const CANARY: &str = "PLAINTEXT_CANARY_7Q";
    let dir = tempfile::tempdir().unwrap();
    let path = db_path(&dir);
    let key = Key::random();

    {
        let conn = open(&path, &key).unwrap();
        conn.execute("INSERT INTO docs (doc_id, title, created_ms) VALUES (?1, ?2, 1)", [&doc_id(2), CANARY]).unwrap();
        // Control: the canary really is in the database from the keyed connection's point of view.
        let title: String = conn.query_row("SELECT title FROM docs", [], |r| r.get(0)).unwrap();
        assert_eq!(title, CANARY);
    }

    let wal = dir.path().join("stet.db-wal");
    for p in [&path, &wal] {
        let bytes = read_all(p);
        assert!(!bytes.windows(CANARY.len()).any(|w| w == CANARY.as_bytes()), "canary found in {}", p.display());
    }
    let main = read_all(&path);
    assert!(main.len() > 4096, "database file should be non-trivial");
    assert!(!main.starts_with(b"SQLite format 3\0"), "file has the plaintext SQLite header");

    // (b) a different key must fail rather than return rows
    let wrong = Key::random();
    assert!(matches!(open(&path, &wrong), Err(StoreError::BadKey)));

    // and the right key still works
    let conn = open(&path, &key).unwrap();
    assert_eq!(count(&conn, "docs"), 1);
}

#[test]
fn queue_acks_after_commit() {
    let dir = tempfile::tempdir().unwrap();
    let path = db_path(&dir);
    let key = Key::random();
    let writer = open(&path, &key).unwrap();
    let reader = open(&path, &key).unwrap();
    let q = WriteQueue::spawn(writer);

    // Hold a job inside its open transaction: the row is written but not committed.
    let (started_tx, started_rx) = mpsc::channel::<()>();
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let d = doc_id(3);
    let mut ack = q.enqueue(Box::new(move |tx| {
        changes::ensure_doc(tx, &d, 1)?;
        started_tx.send(()).unwrap();
        gate_rx.recv().unwrap();
        Ok(())
    }));
    started_rx.recv().unwrap();
    assert!(ack.try_recv().is_err(), "ack resolved before commit");
    assert_eq!(count(&reader, "docs"), 0, "uncommitted row visible to second connection");

    gate_tx.send(()).unwrap();
    let first = ack.blocking_recv().unwrap().unwrap();
    assert_eq!(first.commit_seq(), 1);
    assert_eq!(count(&reader, "docs"), 1, "acked row not visible from second connection");

    // 100 writes, acks arrive in order and each acked row is already visible.
    let receivers: Vec<_> = (0..100u8)
        .map(|i| {
            let d = doc_id(100 + i);
            q.enqueue(Box::new(move |tx| changes::ensure_doc(tx, &d, i as i64)))
        })
        .collect();
    for (i, rx) in receivers.into_iter().enumerate() {
        let ack = rx.blocking_recv().unwrap().unwrap();
        assert_eq!(ack.commit_seq(), 2 + i as u64);
        let seen: i64 = reader
            .query_row("SELECT count(*) FROM docs WHERE doc_id = ?1", [&doc_id(100 + i as u8)], |r| r.get(0))
            .unwrap();
        assert_eq!(seen, 1, "write {i} acked but not visible");
    }
    assert_eq!(count(&reader, "docs"), 101);
}

#[test]
fn queue_failed_job_rolls_back_and_reports() {
    let key = Key::random();
    let q = WriteQueue::spawn(open_memory(&key).unwrap());
    let d = doc_id(4);
    let rx = q.enqueue(Box::new(move |tx| {
        changes::ensure_doc(tx, &d, 1)?;
        tx.execute("INSERT INTO docs (doc_id, created_ms) VALUES ('too-short', 1)", [])?; // CHECK fails
        Ok(())
    }));
    assert!(rx.blocking_recv().unwrap().is_err());
    let conn = q.shutdown();
    assert_eq!(count(&conn, "docs"), 0, "failed job must not leave the first insert behind");
}

#[test]
fn crash_durability() {
    let dir = tempfile::tempdir().unwrap();
    let path = db_path(&dir);
    let key = Key::random();
    let payload: Vec<u8> = (0..=255u8).cycle().take(10_000).collect();

    let q = WriteQueue::spawn(open(&path, &key).unwrap());
    let d = doc_id(5);
    let (job_d, p) = (d.clone(), payload.clone());
    q.enqueue(Box::new(move |tx| seed_rows(tx, &job_d, 5, &p))).blocking_recv().unwrap().unwrap();

    // Crash image: copy the files while the writer is still alive and nothing has been checkpointed or
    // closed cleanly. What was acked must be recoverable from main file + WAL alone.
    let crash_dir = tempfile::tempdir().unwrap();
    let crash_path = crash_dir.path().join("stet.db");
    std::fs::copy(&path, &crash_path).unwrap();
    std::fs::copy(dir.path().join("stet.db-wal"), crash_dir.path().join("stet.db-wal")).unwrap();
    let crashed = open(&crash_path, &key).unwrap();
    let got = changes::load_since(&crashed, &d, 0).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].bytes, payload);
    drop(crashed);

    // Clean path: drop everything, reopen with the same key.
    drop(q);
    let conn = open(&path, &key).unwrap();
    let got = changes::load_since(&conn, &d, 0).unwrap();
    assert_eq!(got, vec![changes::StoredChange { hash: vec![5; 32], ingest_ord: 1, bytes: payload }]);
    assert_eq!(count(&conn, "l1_events"), 1);
}

#[test]
fn append_change_is_idempotent_on_hash() {
    let key = Key::random();
    let mut conn = open_memory(&key).unwrap();
    let tx = conn.transaction().unwrap();
    let d = doc_id(6);
    seed_rows(&tx, &d, 6, b"x").unwrap();
    let again = changes::append(
        &tx,
        &NewChange {
            doc_id: d.clone(),
            hash: [6; 32],
            actor: vec![7; 16],
            seq: 1,
            author: None,
            am_time_s: 1,
            deps: vec![],
            bytes: b"x".to_vec(),
            ingested_ms: 2,
        },
    )
    .unwrap();
    assert_eq!(again, 1);
    tx.commit().unwrap();
    assert_eq!(count(&conn, "am_changes"), 1);
}

#[test]
fn wire_doc_frame_matches_golden_vector() {
    let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../contract/fixtures/doc_frame_v1.hex");
    let expected_hex = std::fs::read_to_string(&fixture_path).unwrap();
    let frame = wire::encode_doc_frame(Some(b"SNAP"), &[b"c1".to_vec(), b"c23".to_vec()]);
    assert_eq!(wire::hex_encode(&frame), expected_hex.trim());
}

#[test]
fn wire_rejects_phase4_ops_uppercase_hex_and_unknown_fields() {
    let valid_doc = doc_id(9);
    let hash = "aa".repeat(32);
    let pubkey = "bb".repeat(32);

    for forbidden in ["accept", "modify", "dismiss", "focus"] {
        let b = wire::EventsBatchIn {
            doc_id: valid_doc.clone(),
            rows: vec![wire::L1RowIn {
                kind: "change".to_string(),
                change_hash: hash.clone(),
                ord: 0,
                t_ms: 1,
                actor_pubkey: pubkey.clone(),
                node_id: "n_aaaaaaaaaaaa".to_string(),
                op_type: forbidden.to_string(),
                chars_ins: 0,
                chars_del: 0,
                inserted: String::new(),
                deleted: String::new(),
            }],
            births: vec![],
            ends: vec![],
        };
        let err = b.validate().err().expect("Phase 4/non-change op_type must be rejected");
        assert_eq!(err.field, "op_type");
    }

    // Uppercase hex rejected at the wire boundary.
    assert!(wire::hex_decode("author", &"AA".repeat(32)).is_err());

    // Unknown field rejected by serde(deny_unknown_fields).
    let extra = serde_json::json!({
        "doc_id": valid_doc,
        "rows": [],
        "births": [],
        "ends": [],
        "unexpected": 1
    });
    assert!(serde_json::from_value::<wire::EventsBatchIn>(extra).is_err());
}

#[test]
fn batch_deferred_fk_cycle_and_idempotent_redelivery() {
    let key = Key::random();
    let mut conn = open_memory(&key).unwrap();
    let d = doc_id(10);
    let h1 = [0x31u8; 32];
    let h2 = [0x32u8; 32];
    let pubkey = [0x55u8; 32];

    // Step 1: append change 1, then batch 1 (birth n_parent + split child n_child2345678 in one batch).
    {
        let tx = conn.transaction().unwrap();
        changes::ensure_doc(&tx, &d, 10).unwrap();
        changes::append(
            &tx,
            &NewChange {
                doc_id: d.clone(),
                hash: h1,
                actor: vec![1; 16],
                seq: 1,
                author: Some(pubkey),
                am_time_s: 10,
                deps: vec![],
                bytes: vec![1, 2, 3],
                ingested_ms: 10,
            },
        )
        .unwrap();
        tx.commit().unwrap();
    }

    let make_batch_1 = || {
        wire::EventsBatchIn {
            doc_id: d.clone(),
            rows: vec![wire::L1RowIn {
                kind: "change".to_string(),
                change_hash: wire::hex_encode(&h1),
                ord: 0,
                t_ms: 10,
                actor_pubkey: wire::hex_encode(&pubkey),
                node_id: "n_parent234567".to_string(),
                op_type: "split".to_string(),
                chars_ins: 12,
                chars_del: 0,
                inserted: "alpha\n\nbeta".to_string(),
                deleted: String::new(),
            }],
            // Child placed BEFORE parent to prove deferred FKs inside `append_batch` handle out-of-order births too.
            births: vec![
                wire::NodeBirthIn {
                    node_id: "n_child2345678".to_string(),
                    born_kind: "split".to_string(),
                    parent_id: Some("n_parent234567".to_string()),
                    born_row: Some(0),
                },
                wire::NodeBirthIn {
                    node_id: "n_parent234567".to_string(),
                    born_kind: "init".to_string(),
                    parent_id: None,
                    born_row: Some(0),
                },
            ],
            ends: vec![],
        }
        .validate()
        .unwrap()
    };

    {
        let tx = conn.transaction().unwrap();
        batch::append_batch(&tx, &make_batch_1()).unwrap();
        tx.commit().unwrap();
    }
    // Re-delivering the exact same batch is a clean no-op.
    {
        let tx = conn.transaction().unwrap();
        batch::append_batch(&tx, &make_batch_1()).unwrap();
        tx.commit().unwrap();
    }
    assert_eq!(count(&conn, "l1_events"), 1);
    assert_eq!(count(&conn, "nodes"), 2);

    // Step 2: merge child back into parent in change 2.
    {
        let tx = conn.transaction().unwrap();
        changes::append(
            &tx,
            &NewChange {
                doc_id: d.clone(),
                hash: h2,
                actor: vec![1; 16],
                seq: 2,
                author: Some(pubkey),
                am_time_s: 11,
                deps: vec![h1],
                bytes: vec![4, 5],
                ingested_ms: 11,
            },
        )
        .unwrap();
        let b2 = wire::EventsBatchIn {
            doc_id: d.clone(),
            rows: vec![wire::L1RowIn {
                kind: "change".to_string(),
                change_hash: wire::hex_encode(&h2),
                ord: 0,
                t_ms: 11,
                actor_pubkey: wire::hex_encode(&pubkey),
                node_id: "n_parent234567".to_string(),
                op_type: "merge".to_string(),
                chars_ins: 0,
                chars_del: 2,
                inserted: String::new(),
                deleted: "\n\n".to_string(),
            }],
            births: vec![],
            ends: vec![wire::NodeEndIn {
                node_id: "n_child2345678".to_string(),
                end_kind: "merged".to_string(),
                merged_into: Some("n_parent234567".to_string()),
                end_row: Some(0),
            }],
        }
        .validate()
        .unwrap();
        batch::append_batch(&tx, &b2).unwrap();
        tx.commit().unwrap();
    }

    let (end_kind, merged_into): (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT end_kind, merged_into FROM nodes WHERE node_id = 'n_child2345678'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(end_kind.as_deref(), Some("merged"));
    assert_eq!(merged_into.as_deref(), Some("n_parent234567"));
}

#[test]
fn wire_burst_range_validation_and_dto_camel_case() {
    let valid_doc = doc_id(11);
    assert!(wire::validate_burst_range(&valid_doc, None, None).is_ok());
    assert!(wire::validate_burst_range(&valid_doc, Some(0), Some(10)).is_ok());
    assert!(wire::validate_burst_range("bad-doc-id", None, None).is_err());
    assert!(wire::validate_burst_range(&valid_doc, Some(-1), None).is_err());
    assert!(wire::validate_burst_range(&valid_doc, None, Some(-1)).is_err());
    assert!(wire::validate_burst_range(&valid_doc, Some(10), Some(5)).is_err());

    let dto = wire::BurstDto {
        burst_id: 7,
        doc_id: valid_doc,
        node_id: "n_aaaaaaaaaaaa".to_string(),
        tx_first: 1,
        tx_last: 4,
        t_start_ms: 100,
        t_end_ms: 400,
        close_reason: "enter".to_string(),
        chars_ins: 42,
        chars_del: 21,
        del_ins_ratio: Some(0.5),
        rewrite_count: 1,
        stall_ms: 150,
        high_friction: true,
        config_json: "{}".to_string(),
    };
    let json = serde_json::to_value(&dto).unwrap();
    assert_eq!(json["burstId"], 7);
    assert_eq!(json["txFirst"], 1);
    assert_eq!(json["txLast"], 4);
    assert_eq!(json["closeReason"], "enter");
    assert_eq!(json["delInsRatio"], 0.5);
    assert_eq!(json["highFriction"], true);
}
