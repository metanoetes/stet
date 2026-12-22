//! WP2 store-layer acceptance tests for `docs/CORE_SCHEMA.md` §5.
//!
//! Raw `rusqlite` connections are used only as an external observer/attacker to prove schema
//! constraints and append-only triggers that the typed public API cannot express.

mod common;

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rusqlite::{params, Connection};
use serde_json::{json, Value};
use stet_vault::lineage::{LineageKind, NewLineageNode};
use stet_vault::store::*;
use tempfile::{tempdir, TempDir};

const KEY_BYTES: [u8; 32] = [0xa5; 32];
const WRONG_KEY_BYTES: [u8; 32] = [0x5a; 32];

const HUMAN: [u8; 32] = [0x11; 32];
const BOT: [u8; 32] = [0x21; 32];
const BOT2: [u8; 32] = [0x22; 32];

/// Every table a fresh vault emits. `post_nodes_fts` is the v7 FTS5 virtual table; the five
/// `post_nodes_fts_*` names are the shadow tables SQLite creates for it.
const REQUIRED_TABLES: [&str; 22] = [
    "actors",
    "posts",
    "post_edges",
    "post_changes",
    "post_snapshots",
    "post_nodes",
    "pulse_batches",
    "bursts",
    "taste_rules",
    "taste_evidence",
    "taste_snapshots",
    "lineage_nodes",
    "margin_cards",
    "edge_votes",
    "edge_walks",
    "scaffold_runs",
    "post_nodes_fts",
    "post_nodes_fts_config",
    "post_nodes_fts_content",
    "post_nodes_fts_data",
    "post_nodes_fts_docsize",
    "post_nodes_fts_idx",
];

const REQUIRED_INDEXES: [&str; 24] = [
    "posts_parent",
    "posts_board_visibility",
    "posts_author",
    "post_edges_source_status",
    "post_edges_target_status",
    "post_changes_post_tx",
    "pulse_batches_post_received",
    "bursts_post_high_friction",
    "taste_rules_scope",
    "taste_evidence_kind",
    "taste_snapshots_latest",
    "lineage_nodes_post",
    "lineage_nodes_burst",
    "margin_cards_post_status",
    "edge_votes_edge",
    "edge_walks_edge",
    "posts_source_ref",
    "posts_canonical_key",
    "post_edges_type_source_status",
    "post_edges_type_target_status",
    "post_edges_active_dedupe",
    "post_edges_alias_of_unique",
    "scaffold_runs_post_content",
    "scaffold_runs_status",
];

const REQUIRED_TRIGGERS: [&str; 19] = [
    "posts_no_cycle_on_insert",
    "posts_no_cycle_on_parent_update",
    "post_changes_no_update",
    "post_changes_no_delete",
    "bursts_no_update",
    "bursts_no_delete",
    "taste_evidence_no_update",
    "taste_evidence_no_delete",
    "taste_snapshots_no_update",
    "taste_snapshots_no_delete",
    "lineage_nodes_no_update",
    "lineage_nodes_no_delete",
    "margin_cards_content_immutable",
    "margin_cards_no_delete",
    "edge_walks_no_update",
    "edge_walks_no_delete",
    "scaffold_runs_content_immutable",
    "scaffold_runs_terminal_immutable",
    "scaffold_runs_no_delete",
];

fn key() -> Key {
    Key::from_bytes(KEY_BYTES)
}

fn vault_path(dir: &TempDir) -> PathBuf {
    dir.path().join("stet.db")
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// A second, raw SQLCipher connection with the test key. Only used to attempt SQL the store API
/// does not expose (invalid CHECK values, trigger probes, lock-holding observer).
fn raw_conn(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(&KEY_BYTES)))
        .unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    conn
}

fn human_actor() -> NewActor {
    NewActor {
        pubkey: HUMAN,
        kind: ActorKind::Human,
        label: "secret-human-label".into(),
        parent_pubkey: None,
        created_at: 1,
    }
}

fn bot_actor(pubkey: [u8; 32]) -> NewActor {
    NewActor {
        pubkey,
        kind: ActorKind::Bot,
        label: "bot child".into(),
        parent_pubkey: Some(HUMAN),
        created_at: 2,
    }
}

fn post(post_id: &str, parent: Option<&str>, vault_only: bool) -> NewPost {
    NewPost {
        post_id: post_id.into(),
        parent_post_id: parent.map(str::to_string),
        author_pubkey: HUMAN,
        board: "general".into(),
        visibility: Visibility::Canon,
        vault_only,
        created_at: 10,
    }
}

fn edge(
    edge_id: &str,
    source: &str,
    target: &str,
    author: [u8; 32],
    status: Option<EdgeStatus>,
) -> NewEdge {
    NewEdge {
        edge_id: edge_id.into(),
        source_post_id: source.into(),
        target_post_id: target.into(),
        edge_type: "supports".into(),
        author_pubkey: author,
        rationale: String::new(),
        status,
        anchor_node_id: None,
        data_json: "{}".into(),
        created_at: 20,
    }
}

fn node(
    node_id: &str,
    ordinal: i64,
    kind: NodeKind,
    text: &str,
    attribution_json: &str,
) -> NodeInput {
    NodeInput {
        node_id: node_id.into(),
        ordinal,
        kind,
        text: text.into(),
        attribution_json: attribution_json.into(),
    }
}

fn change(
    post_id: &str,
    hash_byte: u8,
    base_tx_id: Option<i64>,
    nodes: Option<Vec<NodeInput>>,
) -> NewChange {
    let mut change_hash = [0u8; 32];
    change_hash[0] = hash_byte;
    change_hash[31] = hash_byte.wrapping_add(0x40);
    NewChange {
        post_id: post_id.into(),
        author_pubkey: HUMAN,
        change_hash,
        heads: vec![format!("head-{hash_byte}")],
        change_bytes: vec![hash_byte, hash_byte.wrapping_add(1), 0, 255],
        created_at: 100,
        base_tx_id,
        nodes,
    }
}

fn pulse_value(post_id: &str, session_id: &str, batch_seq: i64, seqs: &[i64]) -> Value {
    let events: Vec<Value> = seqs
        .iter()
        .map(|seq| {
            json!({
                "session_id": session_id,
                "doc_id": post_id,
                "node_id": Value::Null,
                "seq": seq,
                "hw_ts_us": 1_000 + *seq * 10,
                "kind": "selectionchange",
                "payload": { "clock_source": "event_timeStamp", "range": null }
            })
        })
        .collect();
    json!({
        "schema": "stet.pulse.batch.v1",
        "session_id": session_id,
        "doc_id": post_id,
        "batch_seq": batch_seq,
        "adapter": "textarea",
        "flushed_at_hw_us": 2_000,
        "close_reason": "manual",
        "events": events,
        "dropped": []
    })
}

fn pulse_payload(post_id: &str, session_id: &str, batch_seq: i64, seqs: &[i64]) -> String {
    pulse_value(post_id, session_id, batch_seq, seqs).to_string()
}

fn burst_snapshot_value(
    post_id: &str,
    node_id: &str,
    tx_first: i64,
    tx_last: i64,
    close_reason: &str,
    high_friction: bool,
) -> Value {
    json!({
        "schema": "stet.burst.v1",
        "burst_id": 999,
        "post_id": post_id,
        "node_id": node_id,
        "tx_first": tx_first,
        "tx_last": tx_last,
        "t_start_hw_us": 1_000_000,
        "t_end_hw_us": 2_000_000,
        "close_reason": close_reason,
        "chars_inserted": 12,
        "chars_deleted": 3,
        "del_ins_ratio": 0.25,
        "rewrite_count": 1,
        "undo_count": 0,
        "redo_count": 0,
        "undo_redo_oscillations": 0,
        "dwell": { "n": 0, "min_us": null, "p50_us": null, "p95_us": null, "max_us": null },
        "flight": { "n": 0, "min_us": null, "p50_us": null, "p95_us": null, "max_us": null },
        "rollover_count": 0,
        "rollover_rate": null,
        "rhythm_breaks": 0,
        "stall_gaps": 0,
        "max_gap_us": 0,
        "high_friction": high_friction,
        "thresholds": {
            "pause_us": 4_000_000,
            "big_delete_chars": 20,
            "rewrite_window_us": 600_000_000,
            "stall_gap_us": 1_500_000,
            "rhythm_break_floor_us": 500_000,
            "rhythm_break_factor": 2,
            "high_friction_min_chars_inserted": 40,
            "high_friction_del_ins_ratio": 0.5,
            "high_friction_rewrite_count": 3,
            "high_friction_oscillations": 2,
            "high_friction_rhythm_breaks": 3,
            "high_friction_stall_gaps": 2
        }
    })
}

fn new_burst(
    post_id: &str,
    node_id: &str,
    tx_first: i64,
    tx_last: i64,
    close_reason: CloseReason,
    high_friction: bool,
) -> NewBurst {
    NewBurst {
        post_id: post_id.into(),
        node_id: node_id.into(),
        tx_first,
        tx_last,
        t_start_hw_us: 1_000_000,
        t_end_hw_us: 2_000_000,
        close_reason,
        high_friction,
        snapshot_json: burst_snapshot_value(
            post_id,
            node_id,
            tx_first,
            tx_last,
            close_reason.as_str(),
            high_friction,
        )
        .to_string(),
        created_at: 500,
    }
}

// ---------------------------------------------------------------------------------------------
// Keys, encryption at rest, pragmas, schema objects, user_version
// ---------------------------------------------------------------------------------------------

#[test]
fn wrong_or_missing_key_fails_closed_and_database_is_encrypted_at_rest() {
    let dir = tempfile::tempdir().unwrap();
    let path = vault_path(&dir);
    {
        let vault = Vault::open(&path, key()).unwrap();
        vault.create_actor(human_actor()).unwrap();
        vault.create_post(post("p_root", None, false)).unwrap();
        vault.close().unwrap();
    }

    // Wrong injected key: fail closed, never initialize or read.
    match Vault::open(&path, Key::from_bytes(WRONG_KEY_BYTES)) {
        Ok(_) => panic!("a wrong key must not open the vault"),
        Err(err) => assert!(
            matches!(err, StoreError::WrongKey),
            "expected WrongKey, got {err}"
        ),
    }

    // No PRAGMA key at all: plain SQLite cannot even read sqlite_master.
    {
        let conn = Connection::open(&path).unwrap();
        let result = conn.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
            row.get::<_, i64>(0)
        });
        assert!(result.is_err(), "SQLCipher file opened without a key");
    }

    // Degenerate keys are rejected by construction.
    assert!(matches!(
        Key::from_slice(&[0u8; 31]),
        Err(StoreError::KeyLength)
    ));
    assert!(matches!(Key::from_slice(&[]), Err(StoreError::KeyLength)));
    assert!(matches!(
        Key::from_hex("abcd"),
        Err(StoreError::InvalidKeyHex)
    ));
    let from_hex = Key::from_hex(&hex(&KEY_BYTES)).unwrap();
    assert_eq!(format!("{from_hex:?}"), "Key(<redacted>)");

    // At rest the file is not a plaintext SQLite database and does not expose row text.
    let bytes = std::fs::read(&path).unwrap();
    assert!(!bytes.starts_with(b"SQLite format 3\0"));
    let marker = b"secret-human-label";
    assert!(!bytes.windows(marker.len()).any(|window| window == marker));
    let post_marker = b"p_root";
    assert!(!bytes
        .windows(post_marker.len())
        .any(|window| window == post_marker));

    // The right key still opens and reads everything.
    let vault = Vault::open(&path, key()).unwrap();
    let actor = vault.get_actor(&HUMAN).unwrap().unwrap();
    assert_eq!(actor.label, "secret-human-label");
    assert!(vault.get_post("p_root").unwrap().is_some());
    vault.close().unwrap();
}

#[test]
fn pragmas_schema_objects_and_user_version_are_locked_and_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let path = vault_path(&dir);

    let vault = Vault::open(&path, key()).unwrap();
    let pragmas = vault.pragma_state().unwrap();
    assert_eq!(pragmas.journal_mode.to_ascii_lowercase(), "wal");
    assert_eq!(pragmas.synchronous, 2, "synchronous must be FULL (2)");
    assert!(pragmas.foreign_keys);
    assert_eq!(pragmas.user_version, SCHEMA_VERSION);
    assert_eq!(vault.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(Vault::expected_schema_version(), SCHEMA_VERSION);
    vault.create_actor(human_actor()).unwrap();
    vault.close().unwrap();

    // Reopening an initialized vault is idempotent: verify only, never re-create.
    let vault = Vault::open(&path, key()).unwrap();
    assert_eq!(vault.pragma_state().unwrap().user_version, SCHEMA_VERSION);
    assert!(vault.get_actor(&HUMAN).unwrap().is_some());
    vault.close().unwrap();

    // Inspect the emitted schema with a raw keyed connection.
    let raw = raw_conn(&path);
    let mut tables: Vec<String> = raw
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<Vec<String>, _>>()
        .unwrap();
    tables.sort();
    let mut expected_tables = REQUIRED_TABLES.to_vec();
    expected_tables.sort();
    assert_eq!(tables, expected_tables);

    for table in REQUIRED_TABLES {
        let sql: String = raw
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='table' AND name=?1",
                params![table],
                |row| row.get(0),
            )
            .unwrap();
        if table == "post_nodes_fts" {
            // The one virtual table: FTS5, never STRICT.
            assert!(
                sql.to_ascii_uppercase().contains("CREATE VIRTUAL TABLE") && sql.contains("fts5"),
                "search index is not an FTS5 virtual table: {sql}"
            );
            continue;
        }
        if table.starts_with("post_nodes_fts_") {
            continue;
        }
        assert!(
            sql.to_ascii_uppercase().contains("STRICT"),
            "table {table} is not STRICT: {sql}"
        );
    }
    for index in REQUIRED_INDEXES {
        let count: i64 = raw
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='index' AND name=?1",
                params![index],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "missing index {index}");
    }
    for trigger in REQUIRED_TRIGGERS {
        let count: i64 = raw
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='trigger' AND name=?1",
                params![trigger],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "missing trigger {trigger}");
    }
    drop(raw);

    // Unknown user_version fails closed and is not overwritten.
    let raw = raw_conn(&path);
    raw.execute_batch("PRAGMA user_version = 999;").unwrap();
    drop(raw);
    match Vault::open(&path, key()) {
        Ok(_) => panic!("mismatched user_version must not open"),
        Err(StoreError::SchemaVersion { found, expected }) => {
            assert_eq!(found, 999);
            assert_eq!(expected, SCHEMA_VERSION);
        }
        Err(other) => panic!("expected SchemaVersion, got {other}"),
    }

    // user_version 0 with existing user objects must not be adopted as a fresh vault.
    let raw = raw_conn(&path);
    raw.execute_batch("PRAGMA user_version = 0;").unwrap();
    drop(raw);
    assert!(
        matches!(
            Vault::open(&path, key()),
            Err(StoreError::UnversionedSchema)
        ),
        "unversioned non-empty schema must fail closed"
    );

    // A matching user_version is not enough if a required schema object disappeared.
    let raw = raw_conn(&path);
    raw.execute_batch(&format!(
        "PRAGMA user_version = {SCHEMA_VERSION}; DROP TRIGGER post_changes_no_delete;"
    ))
    .unwrap();
    drop(raw);
    assert!(
        matches!(
            Vault::open(&path, key()),
            Err(StoreError::SchemaIncomplete(_))
        ),
        "a versioned but incomplete schema must fail closed"
    );
}

#[test]
fn in_memory_vault_uses_the_same_pragmas_and_schema() {
    let vault = Vault::open_in_memory(key()).unwrap();
    let pragmas = vault.pragma_state().unwrap();
    assert_eq!(pragmas.journal_mode.to_ascii_lowercase(), "memory");
    assert_eq!(pragmas.synchronous, 2);
    assert!(pragmas.foreign_keys);
    assert_eq!(pragmas.user_version, SCHEMA_VERSION);
    vault.create_actor(human_actor()).unwrap();
    vault.create_post(post("p_mem", None, false)).unwrap();
    assert_eq!(vault.get_post("p_mem").unwrap().unwrap().post_id, "p_mem");
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Round-trip persistence after close/reopen
// ---------------------------------------------------------------------------------------------

#[test]
fn reopen_reloads_every_row_and_byte_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = vault_path(&dir);
    let vault = Vault::open(&path, key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault.create_actor(bot_actor(BOT)).unwrap();
    vault.create_post(post("p_root", None, false)).unwrap();
    vault
        .create_post(post("p_child", Some("p_root"), false))
        .unwrap();
    vault
        .create_edge(edge("e_human", "p_root", "p_child", HUMAN, None))
        .unwrap();
    vault
        .create_edge(edge("e_bot", "p_child", "p_root", BOT, None))
        .unwrap();

    let attribution = r#"{"spans":[{"from":0,"to":5,"origin":"human","nested":{"n":1}}]}"#;
    let ack1 = vault
        .append_change(change(
            "p_child",
            1,
            None,
            Some(vec![
                node("n_one", 0, NodeKind::Paragraph, "hello", attribution),
                node("n_two", 1, NodeKind::Heading, "Head", r#"{"spans":[]}"#),
            ]),
        ))
        .unwrap();
    let tx1 = ack1.tx_id().unwrap();
    let ack2 = vault
        .append_change(change("p_child", 2, Some(tx1), None))
        .unwrap();
    let tx2 = ack2.tx_id().unwrap();
    assert!(tx2 > tx1);
    vault
        .store_snapshot(NewSnapshot {
            post_id: "p_child".into(),
            tx_id: tx2,
            bytes: vec![9, 8, 7, 6, 5],
            created_at: 300,
        })
        .unwrap();

    let payload = pulse_payload("p_child", "sess-roundtrip", 1, &[1, 2]);
    vault
        .ingest_pulse_batch(NewPulseBatch {
            post_id: "p_child".into(),
            payload: payload.clone(),
            received_at: 400,
        })
        .unwrap();
    vault
        .insert_burst(new_burst(
            "p_child",
            "n_one",
            tx1,
            tx2,
            CloseReason::Pause,
            false,
        ))
        .unwrap();

    let actors = vault.list_actors().unwrap();
    let posts = vault.list_posts().unwrap();
    let edges = vault.list_edges().unwrap();
    let changes = vault.list_changes("p_child", None).unwrap();
    let nodes = vault.list_nodes("p_child").unwrap();
    let snapshot = vault.get_snapshot("p_child").unwrap();
    let pulses = vault.list_pulse_batches("p_child").unwrap();
    let bursts = vault.list_bursts("p_child").unwrap();
    let loaded = vault.load_post_state("p_child").unwrap();

    assert_eq!(actors.len(), 2);
    assert_eq!(posts.len(), 2);
    assert_eq!(edges.len(), 2);
    assert_eq!(changes.len(), 2);
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0].attribution_json, attribution);
    assert_eq!(snapshot.as_ref().unwrap().bytes, vec![9, 8, 7, 6, 5]);
    assert_eq!(pulses[0].payload, payload);
    assert_eq!(bursts.len(), 1);
    assert!(loaded.changes.is_empty(), "changes after the snapshot only");

    vault.close().unwrap();

    let vault = Vault::open(&path, key()).unwrap();
    assert_eq!(vault.list_actors().unwrap(), actors);
    assert_eq!(vault.list_posts().unwrap(), posts);
    assert_eq!(vault.list_edges().unwrap(), edges);
    assert_eq!(vault.list_changes("p_child", None).unwrap(), changes);
    assert_eq!(vault.list_nodes("p_child").unwrap(), nodes);
    assert_eq!(vault.get_snapshot("p_child").unwrap(), snapshot);
    assert_eq!(vault.list_pulse_batches("p_child").unwrap(), pulses);
    assert_eq!(vault.list_bursts("p_child").unwrap(), bursts);
    assert_eq!(vault.load_post_state("p_child").unwrap(), loaded);

    // Byte-for-byte evidence, not just structural equality.
    let reloaded_changes = vault.list_changes("p_child", None).unwrap();
    assert_eq!(reloaded_changes[0].change_bytes, vec![1, 2, 0, 255]);
    assert_eq!(reloaded_changes[0].heads_json, r#"["head-1"]"#);
    assert_eq!(reloaded_changes[0].author_pubkey, HUMAN);
    assert_eq!(reloaded_changes[0].change_hash[0], 1);
    assert_eq!(
        vault.list_pulse_batches("p_child").unwrap()[0].payload,
        payload
    );
    assert_eq!(
        vault.get_snapshot("p_child").unwrap().unwrap().bytes,
        vec![9, 8, 7, 6, 5]
    );

    // tx_id keeps strictly increasing after reopen.
    let tx3 = vault
        .append_change(change("p_child", 3, Some(tx2), None))
        .unwrap()
        .tx_id()
        .unwrap();
    assert!(tx3 > tx2);
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Tree trigger, associative edge cycles, reparenting
// ---------------------------------------------------------------------------------------------

#[test]
fn tree_triggers_abort_cycles_edges_allow_cycles_and_reparent_never_touches_edges() {
    let dir = tempfile::tempdir().unwrap();
    let path = vault_path(&dir);
    let vault = Vault::open(&path, key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault.create_actor(bot_actor(BOT)).unwrap();
    for (id, parent) in [
        ("p_root", None),
        ("p_a", Some("p_root")),
        ("p_b", Some("p_a")),
        ("p_c", Some("p_b")),
    ] {
        vault.create_post(post(id, parent, false)).unwrap();
    }

    // Self-parent on INSERT is aborted by the schema trigger.
    let err = vault
        .create_post(post("p_self", Some("p_self"), false))
        .unwrap_err();
    assert!(err.to_string().contains("cycle"), "unexpected error: {err}");
    assert!(vault.get_post("p_self").unwrap().is_none());

    // Missing parent is rejected by the foreign key.
    assert!(vault
        .create_post(post("p_orphan", Some("p_missing"), false))
        .is_err());
    assert!(vault.get_post("p_orphan").unwrap().is_none());

    // Indirect three-node cycle on reparent: root -> a -> b -> c, reparent root under c.
    let err = vault
        .reparent_post("p_root", Some("p_c"), &HUMAN)
        .unwrap_err();
    assert!(err.to_string().contains("cycle"), "unexpected error: {err}");
    // Self-parent on UPDATE is aborted by the same trigger family.
    let err = vault.reparent_post("p_a", Some("p_a"), &HUMAN).unwrap_err();
    assert!(err.to_string().contains("cycle"), "unexpected error: {err}");

    assert_eq!(
        vault.get_post("p_root").unwrap().unwrap().parent_post_id,
        None
    );
    assert_eq!(
        vault
            .get_post("p_a")
            .unwrap()
            .unwrap()
            .parent_post_id
            .as_deref(),
        Some("p_root")
    );
    assert_eq!(
        vault
            .get_post("p_b")
            .unwrap()
            .unwrap()
            .parent_post_id
            .as_deref(),
        Some("p_a")
    );
    assert_eq!(
        vault
            .get_post("p_c")
            .unwrap()
            .unwrap()
            .parent_post_id
            .as_deref(),
        Some("p_b")
    );

    // Authorization: only a stored human actor may reparent.
    assert!(matches!(
        vault.reparent_post("p_c", Some("p_root"), &BOT),
        Err(StoreError::ReparentRequiresHuman)
    ));
    assert!(matches!(
        vault.reparent_post("p_c", Some("p_root"), &[0x99; 32]),
        Err(StoreError::ActorNotFound(_))
    ));
    assert!(matches!(
        vault.reparent_post("p_missing", Some("p_root"), &HUMAN),
        Err(StoreError::PostNotFound(_))
    ));

    // Raw INSERT of an existing ancestor id under a descendant must be aborted by the
    // BEFORE INSERT cycle trigger too (before any PK conflict can be resolved).
    {
        let raw = raw_conn(&path);
        let raw_insert = raw.execute(
            "INSERT INTO posts (post_id, parent_post_id, author_pubkey, board, visibility, vault_only, created_at) \
             VALUES ('p_root', 'p_c', ?1, 'general', 'canon', 0, 10)",
            params![HUMAN.as_slice()],
        );
        let err = raw_insert.expect_err("an indirect cycle via raw INSERT must abort");
        assert!(
            err.to_string().contains("cycle"),
            "expected the BEFORE INSERT cycle trigger to abort, got: {err}"
        );
        let raw_replace = raw.execute(
            "INSERT OR REPLACE INTO posts (post_id, parent_post_id, author_pubkey, board, visibility, vault_only, created_at) \
             VALUES ('p_root', 'p_c', ?1, 'general', 'canon', 0, 10)",
            params![HUMAN.as_slice()],
        );
        let err = raw_replace.expect_err("an indirect cycle via INSERT OR REPLACE must abort");
        assert!(
            err.to_string().contains("cycle"),
            "expected the BEFORE INSERT cycle trigger to abort, got: {err}"
        );
    }

    // Associative edges may form a cycle; they are never tree ancestry.
    vault
        .create_edge(edge("e_ab", "p_a", "p_b", HUMAN, None))
        .unwrap();
    vault
        .create_edge(edge("e_bc", "p_b", "p_c", HUMAN, None))
        .unwrap();
    vault
        .create_edge(edge("e_ca", "p_c", "p_a", HUMAN, None))
        .unwrap();
    let edges_before = vault.list_edges().unwrap();
    assert_eq!(edges_before.len(), 3);
    assert!(edges_before.iter().all(|e| e.status == EdgeStatus::Canon));

    // Valid reparent succeeds and leaves every edge byte-for-byte untouched.
    vault.reparent_post("p_c", Some("p_a"), &HUMAN).unwrap();
    assert_eq!(
        vault
            .get_post("p_c")
            .unwrap()
            .unwrap()
            .parent_post_id
            .as_deref(),
        Some("p_a")
    );
    assert_eq!(vault.list_edges().unwrap(), edges_before);

    vault.reparent_post("p_c", Some("p_root"), &HUMAN).unwrap();
    assert_eq!(vault.list_edges().unwrap(), edges_before);
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Schema-enforced enum values via raw SQL
// ---------------------------------------------------------------------------------------------

#[test]
fn invalid_visibility_and_edge_status_are_rejected_by_the_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = vault_path(&dir);
    {
        let vault = Vault::open(&path, key()).unwrap();
        vault.create_actor(human_actor()).unwrap();
        vault.create_post(post("p_a", None, false)).unwrap();
        vault.create_post(post("p_b", None, false)).unwrap();
        vault
            .create_edge(edge("e_ok", "p_a", "p_b", HUMAN, None))
            .unwrap();
        vault.close().unwrap();
    }

    assert!(Visibility::parse("secret").is_err());
    assert!(EdgeStatus::parse("approved").is_err());

    let raw = raw_conn(&path);
    let err = raw
        .execute(
            "INSERT INTO posts (post_id, parent_post_id, author_pubkey, board, visibility, vault_only, created_at) \
             VALUES ('p_badvis', NULL, ?1, 'general', 'secret', 0, 10)",
            params![HUMAN.as_slice()],
        )
        .unwrap_err();
    assert!(err.to_string().contains("CHECK"), "unexpected: {err}");

    let err = raw
        .execute(
            "UPDATE posts SET visibility = 'secret' WHERE post_id = 'p_a'",
            [],
        )
        .unwrap_err();
    assert!(err.to_string().contains("CHECK"), "unexpected: {err}");

    let err = raw
        .execute(
            "INSERT INTO post_edges \
               (edge_id, source_post_id, target_post_id, edge_type, author_pubkey, rationale, status, created_at) \
             VALUES ('e_badstatus', 'p_a', 'p_b', 'supports', ?1, '', 'approved', 10)",
            params![HUMAN.as_slice()],
        )
        .unwrap_err();
    assert!(err.to_string().contains("CHECK"), "unexpected: {err}");

    let err = raw
        .execute(
            "UPDATE post_edges SET status = 'approved' WHERE edge_id = 'e_ok'",
            [],
        )
        .unwrap_err();
    assert!(err.to_string().contains("CHECK"), "unexpected: {err}");

    // Invalid vault_only values and post_nodes kinds are rejected by their CHECKs too.
    let err = raw
        .execute("UPDATE posts SET vault_only = 2 WHERE post_id = 'p_a'", [])
        .unwrap_err();
    assert!(err.to_string().contains("CHECK"), "unexpected: {err}");
    drop(raw);

    let vault = Vault::open(&path, key()).unwrap();
    let posts = vault.list_posts().unwrap();
    assert_eq!(posts.len(), 2);
    assert!(posts.iter().all(|p| p.visibility == Visibility::Canon));
    assert_eq!(vault.list_edges().unwrap().len(), 1);
    assert_eq!(
        vault.get_edge("e_ok").unwrap().unwrap().status,
        EdgeStatus::Canon
    );
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Bot edge rules
// ---------------------------------------------------------------------------------------------

#[test]
fn bot_edges_start_proposed_and_bots_cannot_change_edge_status() {
    let vault = Vault::open_in_memory(key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault.create_actor(bot_actor(BOT)).unwrap();
    vault.create_actor(bot_actor(BOT2)).unwrap();
    vault.create_post(post("p_a", None, false)).unwrap();
    vault.create_post(post("p_b", None, false)).unwrap();
    vault.create_post(post("p_c", None, false)).unwrap();

    // A human-created edge with no status defaults to canon.
    vault
        .create_edge(edge("e_human", "p_a", "p_b", HUMAN, None))
        .unwrap();
    assert_eq!(
        vault.get_edge("e_human").unwrap().unwrap().status,
        EdgeStatus::Canon
    );

    // A bot-created edge with no status is proposed. (It takes a different slot than the human
    // canon edge: since v6 one active Arrow per (source, target, edge_type, anchor).)
    vault
        .create_edge(edge("e_bot", "p_a", "p_c", BOT, None))
        .unwrap();
    assert_eq!(
        vault.get_edge("e_bot").unwrap().unwrap().status,
        EdgeStatus::Proposed
    );

    // A bot cannot start an edge as canon or pruned.
    for (edge_id, requested) in [
        ("e_bot_canon", EdgeStatus::Canon),
        ("e_bot_pruned", EdgeStatus::Pruned),
    ] {
        let err = vault
            .create_edge(edge(edge_id, "p_a", "p_c", BOT, Some(requested)))
            .unwrap_err();
        match err {
            StoreError::BotEdgeStatusForbidden { requested: got } => {
                assert_eq!(got, requested.as_str())
            }
            other => panic!("expected BotEdgeStatusForbidden, got {other}"),
        }
        assert!(vault.get_edge(edge_id).unwrap().is_none());
    }

    // Another bot's edge is proposed only as well.
    vault
        .create_edge(edge("e_bot2", "p_b", "p_c", BOT2, None))
        .unwrap();
    assert_eq!(
        vault.get_edge("e_bot2").unwrap().unwrap().status,
        EdgeStatus::Proposed
    );

    // A bot cannot promote its own edge, another bot's edge, or change any status.
    assert!(matches!(
        vault.set_edge_status("e_bot", &BOT, EdgeStatus::Canon),
        Err(StoreError::BotCannotChangeEdgeStatus)
    ));
    assert!(matches!(
        vault.set_edge_status("e_bot2", &BOT, EdgeStatus::Canon),
        Err(StoreError::BotCannotChangeEdgeStatus)
    ));
    assert!(matches!(
        vault.set_edge_status("e_bot2", &BOT2, EdgeStatus::Pruned),
        Err(StoreError::BotCannotChangeEdgeStatus)
    ));
    assert_eq!(
        vault.get_edge("e_bot").unwrap().unwrap().status,
        EdgeStatus::Proposed
    );
    assert_eq!(
        vault.get_edge("e_bot2").unwrap().unwrap().status,
        EdgeStatus::Proposed
    );

    // Unknown actors are not trusted as any kind.
    assert!(matches!(
        vault.create_edge(edge("e_unknown", "p_a", "p_b", [0x99; 32], None)),
        Err(StoreError::ActorNotFound(_))
    ));
    assert!(matches!(
        vault.set_edge_status("e_bot", &[0x99; 32], EdgeStatus::Canon),
        Err(StoreError::ActorNotFound(_))
    ));

    // A human canonizes one proposed bot edge and prunes another; that decision is the status.
    vault
        .set_edge_status("e_bot", &HUMAN, EdgeStatus::Canon)
        .unwrap();
    vault
        .set_edge_status("e_bot2", &HUMAN, EdgeStatus::Pruned)
        .unwrap();
    assert_eq!(
        vault.get_edge("e_bot").unwrap().unwrap().status,
        EdgeStatus::Canon
    );
    assert_eq!(
        vault.get_edge("e_bot2").unwrap().unwrap().status,
        EdgeStatus::Pruned
    );

    // A human decision on a missing edge is a typed error.
    assert!(matches!(
        vault.set_edge_status("e_missing", &HUMAN, EdgeStatus::Canon),
        Err(StoreError::EdgeNotFound(_))
    ));
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Automerge changes: authorship, tx_id, stale base, atomic projections, duplicate hashes
// ---------------------------------------------------------------------------------------------

#[test]
fn change_writes_require_human_authorship_and_enforce_tx_id_staleness() {
    let vault = Vault::open_in_memory(key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault.create_actor(bot_actor(BOT)).unwrap();
    vault.create_post(post("p", None, false)).unwrap();
    vault.create_post(post("q", None, false)).unwrap();

    // A bot may not author a body change; nothing is written.
    let err = vault
        .append_change(NewChange {
            author_pubkey: BOT,
            ..change("p", 9, None, None)
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::BotCannotAuthorChange));
    assert!(vault.list_changes("p", None).unwrap().is_empty());

    let err = vault
        .append_change(NewChange {
            author_pubkey: [0x99; 32],
            ..change("p", 9, None, None)
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::ActorNotFound(_)));

    // First change: base None means "this post has no changes yet".
    let ack1 = vault
        .append_change(change(
            "p",
            1,
            None,
            Some(vec![
                node("n_a", 0, NodeKind::Paragraph, "first", r#"{"spans":[]}"#),
                node("n_b", 1, NodeKind::Heading, "Second", r#"{"spans":[]}"#),
            ]),
        ))
        .unwrap();
    let tx1 = ack1.tx_id().unwrap();
    assert!(tx1 > 0);
    let nodes = vault.list_nodes("p").unwrap();
    assert_eq!(nodes.len(), 2);
    assert!(nodes.iter().all(|node| node.tx_id == tx1));
    assert_eq!(nodes[0].node_id, "n_a");

    // Reusing base None after a change exists is stale, not an unconditional append.
    match vault.append_change(change("p", 2, None, None)).unwrap_err() {
        StoreError::StaleBase {
            expected,
            actual,
            post_id,
        } => {
            assert_eq!(post_id, "p");
            assert_eq!(expected, None);
            assert_eq!(actual, Some(tx1));
        }
        other => panic!("expected StaleBase, got {other}"),
    }

    // base Some(tx1) is current; tx_id strictly increases. nodes None leaves projection alone.
    let ack2 = vault
        .append_change(change("p", 2, Some(tx1), None))
        .unwrap();
    let tx2 = ack2.tx_id().unwrap();
    assert!(tx2 > tx1);
    assert_eq!(vault.list_nodes("p").unwrap(), nodes);

    // Reusing the now-old base tx1 is stale and the error points at the current max.
    match vault
        .append_change(change("p", 3, Some(tx1), None))
        .unwrap_err()
    {
        StoreError::StaleBase {
            expected,
            actual,
            post_id,
        } => {
            assert_eq!(post_id, "p");
            assert_eq!(expected, Some(tx1));
            assert_eq!(actual, Some(tx2));
        }
        other => panic!("expected StaleBase, got {other}"),
    }

    // Nodes Some(list) replaces the complete projection at the new tx_id.
    let tx3 = vault
        .append_change(change(
            "p",
            3,
            Some(tx2),
            Some(vec![node(
                "n_b",
                0,
                NodeKind::Paragraph,
                "updated",
                r#"{"spans":[{"from":0,"to":7,"origin":"accepted_ai"}]}"#,
            )]),
        ))
        .unwrap()
        .tx_id()
        .unwrap();
    assert!(tx3 > tx2);
    let projected = vault.list_nodes("p").unwrap();
    assert_eq!(projected.len(), 1);
    assert_eq!(projected[0].node_id, "n_b");
    assert_eq!(projected[0].ordinal, 0);
    assert_eq!(projected[0].text, "updated");
    assert_eq!(projected[0].tx_id, tx3);

    // The staleness anchor is per post: another post's commit does not stale p's base.
    let tx_other = vault
        .append_change(change("q", 4, None, None))
        .unwrap()
        .tx_id()
        .unwrap();
    assert!(tx_other > tx3);
    let tx4 = vault
        .append_change(change("p", 4, Some(tx3), None))
        .unwrap()
        .tx_id()
        .unwrap();
    assert!(tx4 > tx_other);

    // Duplicate (post_id, change_hash) is rejected rather than silently re-acked.
    let err = vault
        .append_change(change("p", 2, Some(tx4), None))
        .unwrap_err();
    assert!(matches!(err, StoreError::DuplicateChange { .. }));

    // A failed node projection rolls back the change row and the old projection together.
    let err = vault
        .append_change(change(
            "p",
            5,
            Some(tx4),
            Some(vec![node(
                "n_bad",
                0,
                NodeKind::Paragraph,
                "bad",
                "not valid json",
            )]),
        ))
        .unwrap_err();
    assert!(matches!(err, StoreError::Sqlite(_)));
    assert_eq!(
        vault.list_changes("p", None).unwrap().last().unwrap().tx_id,
        tx4
    );
    assert_eq!(vault.list_nodes("p").unwrap(), projected);

    // The failed write did not consume the stale base: retrying tx4 base succeeds.
    let tx5 = vault
        .append_change(change("p", 6, Some(tx4), Some(vec![])))
        .unwrap()
        .tx_id()
        .unwrap();
    assert!(tx5 > tx4);
    assert!(vault.list_nodes("p").unwrap().is_empty());

    // Every stored change's tx_id is strictly increasing in commit order for the post.
    let tx_ids: Vec<i64> = vault
        .list_changes("p", None)
        .unwrap()
        .into_iter()
        .map(|change| change.tx_id)
        .collect();
    assert_eq!(tx_ids, vec![tx1, tx2, tx3, tx4, tx5]);
    assert!(tx_ids.windows(2).all(|pair| pair[0] < pair[1]));

    // after_tx_id is exclusive.
    let after_tx3: Vec<i64> = vault
        .list_changes("p", Some(tx3))
        .unwrap()
        .into_iter()
        .map(|change| change.tx_id)
        .collect();
    assert_eq!(after_tx3, vec![tx4, tx5]);
    vault.close().unwrap();
}

#[test]
fn post_changes_are_append_only_at_the_sql_layer() {
    let dir = tempfile::tempdir().unwrap();
    let path = vault_path(&dir);
    let tx_id;
    {
        let vault = Vault::open(&path, key()).unwrap();
        vault.create_actor(human_actor()).unwrap();
        vault.create_post(post("p", None, false)).unwrap();
        tx_id = vault
            .append_change(change("p", 7, None, None))
            .unwrap()
            .tx_id()
            .unwrap();
        vault.close().unwrap();
    }

    let raw = raw_conn(&path);
    let original: (Vec<u8>, String, i64) = raw
        .query_row(
            "SELECT change_bytes, heads_json, created_at FROM post_changes WHERE tx_id = ?1",
            params![tx_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();

    let err = raw
        .execute(
            "UPDATE post_changes SET created_at = created_at + 1 WHERE tx_id = ?1",
            params![tx_id],
        )
        .unwrap_err();
    assert!(err.to_string().contains("append-only"), "unexpected: {err}");

    let err = raw
        .execute("DELETE FROM post_changes WHERE tx_id = ?1", params![tx_id])
        .unwrap_err();
    assert!(err.to_string().contains("append-only"), "unexpected: {err}");

    let after: (Vec<u8>, String, i64) = raw
        .query_row(
            "SELECT change_bytes, heads_json, created_at FROM post_changes WHERE tx_id = ?1",
            params![tx_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(after, original);
    let count: i64 = raw
        .query_row("SELECT count(*) FROM post_changes", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
}

// ---------------------------------------------------------------------------------------------
// Recursive vault_only privacy gate
// ---------------------------------------------------------------------------------------------

#[test]
fn vault_only_ancestor_blocks_every_descendant_through_the_recursive_gate() {
    let vault = Vault::open_in_memory(key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault.create_post(post("p_public", None, false)).unwrap();
    vault
        .create_post(post("p_public_child", Some("p_public"), false))
        .unwrap();
    vault.create_post(post("p_private", None, true)).unwrap();
    vault
        .create_post(post("p_private_child", Some("p_private"), false))
        .unwrap();
    vault
        .create_post(post("p_private_grandchild", Some("p_private_child"), false))
        .unwrap();

    assert!(vault.vault_only_closure("p_private").unwrap());
    assert!(vault.vault_only_closure("p_private_child").unwrap());
    assert!(vault.vault_only_closure("p_private_grandchild").unwrap());
    assert!(!vault.vault_only_closure("p_public").unwrap());
    assert!(!vault.vault_only_closure("p_public_child").unwrap());

    assert!(matches!(
        vault.get_post_for_export("p_private"),
        Err(StoreError::VaultOnly(_))
    ));
    assert!(matches!(
        vault.get_post_for_export("p_private_child"),
        Err(StoreError::VaultOnly(_))
    ));
    assert!(matches!(
        vault.get_post_for_export("p_private_grandchild"),
        Err(StoreError::VaultOnly(_))
    ));
    assert_eq!(
        vault.get_post_for_export("p_public_child").unwrap().post_id,
        "p_public_child"
    );

    // Missing posts fail closed with an error, never a false "safe to export".
    assert!(matches!(
        vault.vault_only_closure("p_missing"),
        Err(StoreError::PostNotFound(_))
    ));
    assert!(matches!(
        vault.get_post_for_export("p_missing"),
        Err(StoreError::PostNotFound(_))
    ));

    // Edges never extend ancestry: a vault_only post linked to a public post does not taint it.
    vault
        .create_edge(edge("e_cross", "p_private", "p_public", HUMAN, None))
        .unwrap();
    vault
        .create_edge(edge(
            "e_cross_back",
            "p_public_child",
            "p_private_child",
            HUMAN,
            None,
        ))
        .unwrap();
    assert!(!vault.vault_only_closure("p_public").unwrap());
    assert!(!vault.vault_only_closure("p_public_child").unwrap());
    assert!(vault.get_post_for_export("p_public_child").is_ok());

    // Moving a public subtree under a private ancestor closes the gate immediately...
    vault
        .reparent_post("p_public_child", Some("p_private_grandchild"), &HUMAN)
        .unwrap();
    assert!(vault.vault_only_closure("p_public_child").unwrap());
    assert!(matches!(
        vault.get_post_for_export("p_public_child"),
        Err(StoreError::VaultOnly(_))
    ));
    // ...and moving it back out opens it again (no stale privacy flag cached).
    vault
        .reparent_post("p_public_child", Some("p_public"), &HUMAN)
        .unwrap();
    assert!(!vault.vault_only_closure("p_public_child").unwrap());
    assert!(vault.get_post_for_export("p_public_child").is_ok());
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// L0 pulse batch ingestion and validation
// ---------------------------------------------------------------------------------------------

fn assert_invalid_pulse(vault: &Vault, post_id: &str, value: Value) {
    let err = vault
        .ingest_pulse_batch(NewPulseBatch {
            post_id: post_id.into(),
            payload: value.to_string(),
            received_at: 1,
        })
        .unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidPulse(_)),
        "expected InvalidPulse, got {err}"
    );
}

#[test]
fn pulse_batches_validate_envelope_ordering_and_enums() {
    let vault = Vault::open_in_memory(key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault.create_post(post("p", None, false)).unwrap();
    vault.create_post(post("q", None, false)).unwrap();

    // Not JSON at all.
    let err = vault
        .ingest_pulse_batch(NewPulseBatch {
            post_id: "p".into(),
            payload: "{".into(),
            received_at: 1,
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::InvalidPulse(_)));

    // Every malformed envelope fails validation and writes nothing.
    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["schema"] = json!("stet.pulse.batch.v0");
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["doc_id"] = json!("q");
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["session_id"] = json!("");
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["batch_seq"] = json!(0);
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["adapter"] = json!("not-an-adapter");
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["close_reason"] = json!("coffee_break");
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["flushed_at_hw_us"] = json!(-1);
    assert_invalid_pulse(&vault, "p", bad);

    // Event seq must be strictly increasing inside a batch.
    let mut bad = pulse_value("p", "sess", 1, &[1, 2]);
    bad["events"][1]["seq"] = json!(1);
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1, 2]);
    bad["events"][1]["seq"] = json!(0);
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["events"][0]["doc_id"] = json!("q");
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["events"][0]["session_id"] = json!("another-session");
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["events"][0]["kind"] = json!("keypress");
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["events"][0]["payload"]["clock_source"] = json!("wall_clock");
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["events"][0]["hw_ts_us"] = json!(-5);
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["events"][0]["node_id"] = json!(42);
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad.as_object_mut().unwrap().remove("events");
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad.as_object_mut().unwrap().remove("dropped");
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["dropped"] = json!([{ "from_seq": 1, "to_seq": 2, "count": 1 }]);
    assert_invalid_pulse(&vault, "p", bad);

    let mut bad = pulse_value("p", "sess", 1, &[1]);
    bad["events"][0]["payload"] = json!({});
    assert_invalid_pulse(&vault, "p", bad);

    assert!(vault.list_pulse_batches("p").unwrap().is_empty());

    // A payload whose doc_id matches a missing post is a post error, not an insert.
    let missing = pulse_value("p_missing", "sess", 1, &[1]);
    let err = vault
        .ingest_pulse_batch(NewPulseBatch {
            post_id: "p_missing".into(),
            payload: missing.to_string(),
            received_at: 1,
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::PostNotFound(_)));
    vault.close().unwrap();
}

#[test]
fn pulse_batch_sequence_is_contiguous_per_session_and_event_seq_never_regresses() {
    let vault = Vault::open_in_memory(key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault.create_post(post("p", None, false)).unwrap();
    vault.create_post(post("q", None, false)).unwrap();

    let first = pulse_payload("p", "sess-A", 1, &[1, 2]);
    let ack = vault
        .ingest_pulse_batch(NewPulseBatch {
            post_id: "p".into(),
            payload: first.clone(),
            received_at: 111,
        })
        .unwrap();
    assert!(ack.tx_id().is_none());

    let rows = vault.list_pulse_batches("p").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].batch_id, 1);
    assert_eq!(rows[0].post_id, "p");
    assert_eq!(rows[0].session_id, "sess-A");
    assert_eq!(rows[0].batch_seq, 1);
    assert_eq!(rows[0].schema, "stet.pulse.batch.v1");
    assert_eq!(rows[0].payload, first);
    assert_eq!(rows[0].received_at, 111);

    // Duplicated / out-of-order batch_seq: expected 2, got 1.
    let err = vault
        .ingest_pulse_batch(NewPulseBatch {
            post_id: "p".into(),
            payload: pulse_payload("p", "sess-A", 1, &[4]),
            received_at: 112,
        })
        .unwrap_err();
    match err {
        StoreError::PulseSequenceOutOfOrder {
            session_id,
            expected,
            got,
        } => {
            assert_eq!(session_id, "sess-A");
            assert_eq!(expected, 2);
            assert_eq!(got, 1);
        }
        other => panic!("expected PulseSequenceOutOfOrder, got {other}"),
    }

    // Within a session, event seq cannot repeat or go backwards across batch boundaries.
    let err = vault
        .ingest_pulse_batch(NewPulseBatch {
            post_id: "p".into(),
            payload: pulse_payload("p", "sess-A", 2, &[2, 3]),
            received_at: 113,
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::InvalidPulse(_)));

    // Session batch_seq must start at 1.
    let err = vault
        .ingest_pulse_batch(NewPulseBatch {
            post_id: "p".into(),
            payload: pulse_payload("p", "sess-B", 2, &[1]),
            received_at: 114,
        })
        .unwrap_err();
    assert!(matches!(
        err,
        StoreError::PulseSequenceOutOfOrder {
            expected: 1,
            got: 2,
            ..
        }
    ));

    // A seq gap inside a delivered batch is legal (dropped ranges expose it).
    vault
        .ingest_pulse_batch(NewPulseBatch {
            post_id: "p".into(),
            payload: pulse_payload("p", "sess-A", 2, &[3, 5]),
            received_at: 115,
        })
        .unwrap();

    // The next batch's first seq must be greater than the previous batch's last seq (5).
    let err = vault
        .ingest_pulse_batch(NewPulseBatch {
            post_id: "p".into(),
            payload: pulse_payload("p", "sess-A", 3, &[5]),
            received_at: 116,
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::InvalidPulse(_)));
    vault
        .ingest_pulse_batch(NewPulseBatch {
            post_id: "p".into(),
            payload: pulse_payload("p", "sess-A", 3, &[6]),
            received_at: 117,
        })
        .unwrap();

    // A session id belongs to one post; reusing it on another post is rejected.
    let err = vault
        .ingest_pulse_batch(NewPulseBatch {
            post_id: "q".into(),
            payload: pulse_payload("q", "sess-A", 4, &[7]),
            received_at: 118,
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::PulseSessionPostMismatch { .. }));
    assert!(vault.list_pulse_batches("q").unwrap().is_empty());

    // A different session on the other post starts at batch_seq 1 independently.
    vault
        .ingest_pulse_batch(NewPulseBatch {
            post_id: "q".into(),
            payload: pulse_payload("q", "sess-Q", 1, &[1]),
            received_at: 119,
        })
        .unwrap();

    let rows = vault.list_pulse_batches("p").unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows.iter().map(|row| row.batch_seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(rows[1].payload, pulse_payload("p", "sess-A", 2, &[3, 5]));
    assert_eq!(vault.list_pulse_batches("q").unwrap().len(), 1);
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Snapshots and bursts
// ---------------------------------------------------------------------------------------------

#[test]
fn snapshots_replace_and_validate_post_ownership() {
    let vault = Vault::open_in_memory(key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault.create_post(post("p", None, false)).unwrap();
    vault.create_post(post("q", None, false)).unwrap();
    let tx1 = vault
        .append_change(change("p", 1, None, None))
        .unwrap()
        .tx_id()
        .unwrap();
    let tx2 = vault
        .append_change(change("p", 2, Some(tx1), None))
        .unwrap()
        .tx_id()
        .unwrap();
    let tx_q = vault
        .append_change(change("q", 3, None, None))
        .unwrap()
        .tx_id()
        .unwrap();

    assert!(vault.get_snapshot("p").unwrap().is_none());
    vault
        .store_snapshot(NewSnapshot {
            post_id: "p".into(),
            tx_id: tx1,
            bytes: vec![1, 1, 1],
            created_at: 1,
        })
        .unwrap();
    let snap = vault.get_snapshot("p").unwrap().unwrap();
    assert_eq!(snap.tx_id, tx1);
    assert_eq!(snap.bytes, vec![1, 1, 1]);

    // A snapshot is replaceable; loading after it only returns the later changes.
    vault
        .store_snapshot(NewSnapshot {
            post_id: "p".into(),
            tx_id: tx2,
            bytes: vec![2, 2, 2],
            created_at: 2,
        })
        .unwrap();
    let snap = vault.get_snapshot("p").unwrap().unwrap();
    assert_eq!(snap.tx_id, tx2);
    assert_eq!(snap.bytes, vec![2, 2, 2]);
    let loaded = vault.load_post_state("p").unwrap();
    assert_eq!(loaded.snapshot.as_ref().unwrap().tx_id, tx2);
    assert!(loaded.changes.is_empty());
    assert_eq!(loaded.post.post_id, "p");

    // A tx_id that belongs to another post is refused; no mixed-post snapshot is stored.
    let err = vault
        .store_snapshot(NewSnapshot {
            post_id: "p".into(),
            tx_id: tx_q,
            bytes: vec![3],
            created_at: 3,
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::TxPostMismatch { .. }));
    assert_eq!(vault.get_snapshot("p").unwrap().unwrap().tx_id, tx2);

    // Missing change / post and empty bytes are refused.
    assert!(matches!(
        vault.store_snapshot(NewSnapshot {
            post_id: "p".into(),
            tx_id: 999_999,
            bytes: vec![1],
            created_at: 1,
        }),
        Err(StoreError::ChangeNotFound(_))
    ));
    assert!(matches!(
        vault.store_snapshot(NewSnapshot {
            post_id: "missing".into(),
            tx_id: tx1,
            bytes: vec![1],
            created_at: 1,
        }),
        Err(StoreError::PostNotFound(_))
    ));
    assert!(matches!(
        vault.store_snapshot(NewSnapshot {
            post_id: "p".into(),
            tx_id: tx2,
            bytes: vec![],
            created_at: 1,
        }),
        Err(StoreError::Sqlite(_))
    ));
    assert_eq!(vault.get_snapshot("p").unwrap().unwrap().tx_id, tx2);
    vault.close().unwrap();
}

#[test]
fn bursts_are_validated_immutable_and_get_a_store_injected_burst_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = vault_path(&dir);
    let (tx1, tx2, tx_q);
    {
        let vault = Vault::open(&path, key()).unwrap();
        vault.create_actor(human_actor()).unwrap();
        vault.create_post(post("p", None, false)).unwrap();
        vault.create_post(post("q", None, false)).unwrap();
        tx1 = vault
            .append_change(change("p", 1, None, None))
            .unwrap()
            .tx_id()
            .unwrap();
        tx2 = vault
            .append_change(change("p", 2, Some(tx1), None))
            .unwrap()
            .tx_id()
            .unwrap();
        tx_q = vault
            .append_change(change("q", 3, None, None))
            .unwrap()
            .tx_id()
            .unwrap();

        vault
            .insert_burst(new_burst("p", "n_one", tx1, tx2, CloseReason::Pause, false))
            .unwrap();
        let rows = vault.list_bursts("p").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].burst_id, 1);
        assert_eq!(rows[0].post_id, "p");
        assert_eq!(rows[0].node_id, "n_one");
        assert_eq!(rows[0].tx_first, tx1);
        assert_eq!(rows[0].tx_last, tx2);
        assert_eq!(rows[0].t_start_hw_us, 1_000_000);
        assert_eq!(rows[0].t_end_hw_us, 2_000_000);
        assert_eq!(rows[0].close_reason, CloseReason::Pause);
        assert!(!rows[0].high_friction);
        let stored: Value = serde_json::from_str(&rows[0].snapshot_json).unwrap();
        assert_eq!(stored["burst_id"], json!(1), "store injects burst id");
        assert_eq!(stored["schema"], json!("stet.burst.v1"));
        assert_eq!(stored["post_id"], json!("p"));
        assert_eq!(stored["tx_first"], json!(tx1));
        assert_eq!(stored["tx_last"], json!(tx2));
        assert_eq!(stored["close_reason"], json!("pause"));
        assert_eq!(stored["high_friction"], json!(false));
        assert!(stored["thresholds"]["pause_us"] == json!(4_000_000));

        // A second burst gets id 2 even if the caller's JSON carried another id.
        let mut second = new_burst("p", "n_one", tx1, tx2, CloseReason::NodeJump, true);
        let mut value: Value = serde_json::from_str(&second.snapshot_json).unwrap();
        value["burst_id"] = json!(77);
        second.snapshot_json = value.to_string();
        vault.insert_burst(second).unwrap();
        let rows = vault.list_bursts("p").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].burst_id, 2);
        assert!(rows[1].high_friction);
        let stored: Value = serde_json::from_str(&rows[1].snapshot_json).unwrap();
        assert_eq!(stored["burst_id"], json!(2));

        // Redundant columns must agree with the snapshot JSON.
        let mut mismatch = new_burst("p", "n_one", tx1, tx2, CloseReason::Enter, false);
        mismatch.high_friction = true;
        let err = vault.insert_burst(mismatch).unwrap_err();
        assert!(
            matches!(err, StoreError::BurstSnapshotMismatch { ref column } if column == "high_friction"),
            "got {err}"
        );

        let mut mismatch = new_burst("p", "n_one", tx1, tx2, CloseReason::Enter, false);
        let mut value: Value = serde_json::from_str(&mismatch.snapshot_json).unwrap();
        value["close_reason"] = json!("pause");
        mismatch.snapshot_json = value.to_string();
        let err = vault.insert_burst(mismatch).unwrap_err();
        assert!(
            matches!(err, StoreError::BurstSnapshotMismatch { ref column } if column == "close_reason"),
            "got {err}"
        );

        assert!(matches!(
            vault.insert_burst(new_burst("p", "n_one", tx1, tx_q, CloseReason::Undo, false)),
            Err(StoreError::TxPostMismatch { .. })
        ));
        assert!(matches!(
            vault.insert_burst(new_burst(
                "p",
                "n_one",
                tx1,
                987_654,
                CloseReason::Undo,
                false
            )),
            Err(StoreError::ChangeNotFound(_))
        ));
        assert!(matches!(
            vault.insert_burst(new_burst("p", "n_one", tx2, tx1, CloseReason::Undo, false)),
            Err(StoreError::InvalidInput(_))
        ));
        let mut bad_schema = new_burst("p", "n_one", tx1, tx2, CloseReason::Undo, false);
        let mut value: Value = serde_json::from_str(&bad_schema.snapshot_json).unwrap();
        value["schema"] = json!("stet.burst.v0");
        bad_schema.snapshot_json = value.to_string();
        assert!(matches!(
            vault.insert_burst(bad_schema),
            Err(StoreError::InvalidInput(_))
        ));

        let rows = vault.list_bursts("p").unwrap();
        assert_eq!(rows.len(), 2);
        let original_snapshot = rows[0].snapshot_json.clone();
        vault.close().unwrap();

        // Immutable rows: raw UPDATE/DELETE are aborted by the bursts triggers.
        let raw = raw_conn(&path);
        let err = raw
            .execute(
                "UPDATE bursts SET snapshot_json = '{}' WHERE burst_id = 1",
                [],
            )
            .unwrap_err();
        assert!(err.to_string().contains("append-only"), "unexpected: {err}");
        let err = raw
            .execute("DELETE FROM bursts WHERE burst_id = 1", [])
            .unwrap_err();
        assert!(err.to_string().contains("append-only"), "unexpected: {err}");
        let count: i64 = raw
            .query_row("SELECT count(*) FROM bursts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2);
        drop(raw);

        let vault = Vault::open(&path, key()).unwrap();
        let rows = vault.list_bursts("p").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].snapshot_json, original_snapshot);
        vault.close().unwrap();
    }
}

// ---------------------------------------------------------------------------------------------
// Single-writer queue: DurableAck only after commit
// ---------------------------------------------------------------------------------------------

#[test]
fn durable_ack_is_returned_only_after_the_transaction_commits() {
    let dir = tempfile::tempdir().unwrap();
    let path = vault_path(&dir);
    let vault = Vault::open(&path, key()).unwrap();
    vault.create_actor(human_actor()).unwrap();

    // Another connection holds the write lock. The queued writer transaction cannot commit
    // until we release it, so any ack observed before COMMIT would be a durability lie.
    let raw = raw_conn(&path);
    raw.execute_batch("BEGIN IMMEDIATE").unwrap();

    let (done_tx, done_rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let ack = vault.create_post(post("p_queued", None, false));
        let _ = done_tx.send(ack);
        vault
    });

    thread::sleep(Duration::from_millis(250));
    assert!(
        done_rx.try_recv().is_err(),
        "DurableAck arrived while the write lock was still held"
    );
    let visible: i64 = raw
        .query_row(
            "SELECT count(*) FROM posts WHERE post_id = 'p_queued'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(visible, 0, "uncommitted row must not be observable");

    raw.execute_batch("COMMIT").unwrap();
    let ack = done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("writer must finish after the lock is released")
        .expect("queued write must commit");
    assert!(ack.tx_id().is_none());

    // Only now is the row observable, on both the raw observer and through the vault.
    let visible: i64 = raw
        .query_row(
            "SELECT count(*) FROM posts WHERE post_id = 'p_queued'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(visible, 1, "row must be committed when the ack arrives");

    let vault = handle.join().unwrap();
    assert!(vault.get_post("p_queued").unwrap().is_some());
    drop(raw);
    vault.close().unwrap();
}

#[test]
fn lineage_nodes_bind_to_a_real_burst_tx_post_and_respect_vault_only() {
    let vault = Vault::open_in_memory(key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault.create_post(post("p_lineage", None, false)).unwrap();
    let tx = vault
        .append_change(change(
            "p_lineage",
            91,
            None,
            Some(vec![node(
                "n_lineage",
                0,
                NodeKind::Paragraph,
                "After text",
                "[]",
            )]),
        ))
        .unwrap()
        .tx_id()
        .unwrap();
    vault
        .insert_burst(new_burst(
            "p_lineage",
            "n_lineage",
            tx,
            tx,
            CloseReason::Pause,
            true,
        ))
        .unwrap();
    let burst_id = vault.list_bursts("p_lineage").unwrap()[0].burst_id;

    let new_row = |id: &str| NewLineageNode {
        lineage_id: id.into(),
        post_id: "p_lineage".into(),
        node_id: "n_lineage".into(),
        burst_id,
        tx_id: tx,
        kind: LineageKind::Refinement,
        before_text: "Before text".into(),
        after_text: "After text".into(),
        summary: "Kept the meaning, tightened the sentence.".into(),
        detail_json: r#"{"reason":"shorter"}"#.into(),
        created_at: 700,
    };
    vault.add_lineage_node(new_row("l_one")).unwrap();
    let rows = vault.list_lineage_nodes("p_lineage").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, LineageKind::Refinement);
    assert_eq!(rows[0].before_text, "Before text");
    assert_eq!(rows[0].after_text, "After text");
    assert_eq!(rows[0].burst_id, burst_id);
    assert_eq!(rows[0].tx_id, tx);

    let mut missing_burst = new_row("l_bad_burst");
    missing_burst.burst_id = 9999;
    assert!(matches!(
        vault.add_lineage_node(missing_burst),
        Err(StoreError::InvalidInput(_))
    ));
    let mut missing_tx = new_row("l_bad_tx");
    missing_tx.tx_id = tx + 50;
    assert!(matches!(
        vault.add_lineage_node(missing_tx),
        Err(StoreError::ChangeNotFound(_))
    ));
    let mut bad_json = new_row("l_bad_json");
    bad_json.detail_json = "{".into();
    assert!(matches!(
        vault.add_lineage_node(bad_json),
        Err(StoreError::InvalidInput(_))
    ));

    vault
        .create_post(post("p_lineage_private", None, true))
        .unwrap();
    let private_tx = vault
        .append_change(change(
            "p_lineage_private",
            92,
            None,
            Some(vec![node(
                "n_private",
                0,
                NodeKind::Paragraph,
                "Private",
                "[]",
            )]),
        ))
        .unwrap()
        .tx_id()
        .unwrap();
    vault
        .insert_burst(new_burst(
            "p_lineage_private",
            "n_private",
            private_tx,
            private_tx,
            CloseReason::Pause,
            true,
        ))
        .unwrap();
    let private_burst = vault.list_bursts("p_lineage_private").unwrap()[0].burst_id;
    let mut private_row = new_row("l_private");
    private_row.post_id = "p_lineage_private".into();
    private_row.node_id = "n_private".into();
    private_row.burst_id = private_burst;
    private_row.tx_id = private_tx;
    assert!(matches!(
        vault.add_lineage_node(private_row),
        Err(StoreError::VaultOnly(_))
    ));
    assert!(matches!(
        vault.list_lineage_nodes("p_lineage_private"),
        Err(StoreError::VaultOnly(_))
    ));
    vault.close().unwrap();
}

#[test]
fn v2_vault_migrates_to_v4_and_lineage_rows_are_immutable() {
    let dir = tempdir().unwrap();
    let path = vault_path(&dir);
    let vault = Vault::open(&path, key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault.create_post(post("p_migrate", None, false)).unwrap();
    let tx = vault
        .append_change(change(
            "p_migrate",
            93,
            None,
            Some(vec![node(
                "n_migrate",
                0,
                NodeKind::Paragraph,
                "After",
                "[]",
            )]),
        ))
        .unwrap()
        .tx_id()
        .unwrap();
    vault
        .insert_burst(new_burst(
            "p_migrate",
            "n_migrate",
            tx,
            tx,
            CloseReason::Pause,
            true,
        ))
        .unwrap();
    let burst_id = vault.list_bursts("p_migrate").unwrap()[0].burst_id;
    vault.close().unwrap();

    let raw = raw_conn(&path);
    common::strip_v6(&raw).unwrap();
    raw.execute_batch(
        "DROP TABLE lineage_nodes; DROP TABLE margin_cards; \
         DROP TABLE edge_votes; DROP TABLE edge_walks; PRAGMA user_version = 2;",
    )
    .unwrap();
    drop(raw);

    let vault = Vault::open(&path, key()).unwrap();
    assert_eq!(SCHEMA_VERSION, 7);
    assert_eq!(vault.schema_version().unwrap(), 7);
    assert_eq!(vault.list_lineage_nodes("p_migrate").unwrap(), Vec::new());
    vault
        .add_lineage_node(NewLineageNode {
            lineage_id: "l_after_migrate".into(),
            post_id: "p_migrate".into(),
            node_id: "n_migrate".into(),
            burst_id,
            tx_id: tx,
            kind: LineageKind::StructuralCut,
            before_text: "Before".into(),
            after_text: "After".into(),
            summary: "Came through the migration.".into(),
            detail_json: "{}".into(),
            created_at: 800,
        })
        .unwrap();
    assert_eq!(vault.list_lineage_nodes("p_migrate").unwrap().len(), 1);
    vault.close().unwrap();

    let raw = raw_conn(&path);
    assert!(raw
        .execute(
            "UPDATE lineage_nodes SET summary = 'changed' WHERE lineage_id = 'l_after_migrate'",
            [],
        )
        .is_err());
    assert!(raw
        .execute(
            "DELETE FROM lineage_nodes WHERE lineage_id = 'l_after_migrate'",
            [],
        )
        .is_err());
}

// ---------------------------------------------------------------------------------------------
// v6 Arrow anchor / evidence columns and the active-slot indexes
// ---------------------------------------------------------------------------------------------

#[test]
fn edge_anchor_and_data_json_round_trip_and_are_checked() {
    let dir = tempdir().unwrap();
    let path = vault_path(&dir);
    let vault = Vault::open(&path, key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault.create_actor(bot_actor(BOT)).unwrap();
    vault.create_post(post("p_src", None, false)).unwrap();
    vault.create_post(post("p_dst", None, false)).unwrap();

    let data = r#"{"quote":"grace is unearned","confidence":0.82,"hash":"ab12"}"#;
    vault
        .create_edge(NewEdge {
            anchor_node_id: Some("n_7".into()),
            data_json: data.to_string(),
            ..edge("e_anchored", "p_src", "p_dst", HUMAN, None)
        })
        .unwrap();
    // A bot proposal may carry anchor and evidence as well.
    vault
        .create_edge(NewEdge {
            anchor_node_id: Some("n_1".into()),
            data_json: "{\"quote\":\"other\"}".into(),
            ..edge("e_bot_anchored", "p_src", "p_dst", BOT, None)
        })
        .unwrap();
    vault
        .create_edge(edge("e_plain", "p_dst", "p_src", HUMAN, None))
        .unwrap();
    vault.close().unwrap();

    // Reopen: anchor and data survive close/reopen byte for byte, on point reads and lists.
    let vault = Vault::open(&path, key()).unwrap();
    let anchored = vault.get_edge("e_anchored").unwrap().unwrap();
    assert_eq!(anchored.anchor_node_id.as_deref(), Some("n_7"));
    assert_eq!(anchored.data_json, data);
    let bot_anchored = vault.get_edge("e_bot_anchored").unwrap().unwrap();
    assert_eq!(bot_anchored.anchor_node_id.as_deref(), Some("n_1"));
    assert_eq!(bot_anchored.data_json, "{\"quote\":\"other\"}");
    assert_eq!(bot_anchored.status, EdgeStatus::Proposed);
    let plain = vault.get_edge("e_plain").unwrap().unwrap();
    assert_eq!(plain.anchor_node_id, None);
    assert_eq!(plain.data_json, "{}");
    let listed = vault.list_edges().unwrap();
    assert_eq!(
        listed
            .iter()
            .find(|edge| edge.edge_id == "e_anchored")
            .map(|edge| (edge.anchor_node_id.clone(), edge.data_json.clone())),
        Some((Some("n_7".into()), data.to_string()))
    );

    // Schema CHECKs: a blank anchor and a non-object data_json are refused by the store.
    let blank_anchor = vault
        .create_edge(NewEdge {
            anchor_node_id: Some("   ".into()),
            ..edge(
                "e_blank_anchor",
                "p_src",
                "p_dst",
                HUMAN,
                Some(EdgeStatus::Pruned),
            )
        })
        .unwrap_err();
    assert!(
        matches!(blank_anchor, StoreError::Sqlite(_)),
        "got {blank_anchor}"
    );
    for (edge_id, bad) in [
        ("e_array", "[]"),
        ("e_scalar", "42"),
        ("e_text", "not json"),
    ] {
        let err = vault
            .create_edge(NewEdge {
                data_json: bad.to_string(),
                ..edge(edge_id, "p_src", "p_dst", HUMAN, Some(EdgeStatus::Pruned))
            })
            .unwrap_err();
        assert!(matches!(err, StoreError::Sqlite(_)), "{bad}: got {err}");
        assert!(vault.get_edge(edge_id).unwrap().is_none());
    }
    assert!(vault.get_edge("e_blank_anchor").unwrap().is_none());
    vault.close().unwrap();
}

#[test]
fn active_edge_slot_is_unique_per_anchor_and_pruning_frees_it() {
    let vault = Vault::open_in_memory(key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault.create_actor(bot_actor(BOT)).unwrap();
    vault.create_post(post("p_a", None, false)).unwrap();
    vault.create_post(post("p_b", None, false)).unwrap();

    vault
        .create_edge(edge("e_first", "p_a", "p_b", HUMAN, None))
        .unwrap();
    // The same (source, target, edge_type, anchor) slot cannot hold a second active Arrow, no
    // matter who asks (a bot's proposal collides just like a human's canon row). The store names
    // the occupant; the partial unique index is only the schema backstop.
    for (edge_id, author) in [("e_dup_human", HUMAN), ("e_dup_bot", BOT)] {
        let err = vault
            .create_edge(edge(edge_id, "p_a", "p_b", author, None))
            .unwrap_err();
        match err {
            StoreError::EdgeConflict(reason) => {
                assert!(reason.contains("e_first"), "names the occupant: {reason}")
            }
            other => panic!("{edge_id}: expected EdgeConflict, got {other}"),
        }
        assert!(vault.get_edge(edge_id).unwrap().is_none());
    }
    // A human may file a row straight into `pruned`; pruned rows never occupy a slot.
    vault
        .create_edge(edge(
            "e_pruned_direct",
            "p_a",
            "p_b",
            HUMAN,
            Some(EdgeStatus::Pruned),
        ))
        .unwrap();
    assert_eq!(
        vault.get_edge("e_pruned_direct").unwrap().unwrap().status,
        EdgeStatus::Pruned
    );
    // A different anchor or edge type is a different slot.
    vault
        .create_edge(NewEdge {
            anchor_node_id: Some("n_1".into()),
            ..edge("e_anchored", "p_a", "p_b", HUMAN, None)
        })
        .unwrap();
    vault
        .create_edge(NewEdge {
            edge_type: "echoes".into(),
            ..edge("e_other_type", "p_a", "p_b", HUMAN, None)
        })
        .unwrap();
    // Reversed direction is a different slot too.
    vault
        .create_edge(edge("e_reverse", "p_b", "p_a", HUMAN, None))
        .unwrap();

    // Pruning frees the slot; the old row stays (pruned rows never occupy a slot).
    vault
        .set_edge_status("e_first", &HUMAN, EdgeStatus::Pruned)
        .unwrap();
    vault
        .create_edge(edge("e_again", "p_a", "p_b", HUMAN, None))
        .unwrap();
    assert_eq!(
        vault.get_edge("e_again").unwrap().unwrap().status,
        EdgeStatus::Canon
    );
    // Un-pruning the retired Arrow would collide with the live one; the store rechecks and
    // refuses, leaving the row pruned.
    match vault.set_edge_status("e_first", &HUMAN, EdgeStatus::Canon) {
        Err(StoreError::EdgeConflict(reason)) => {
            assert!(reason.contains("e_again"), "names the occupant: {reason}")
        }
        other => panic!("expected EdgeConflict, got {other:?}"),
    }
    assert_eq!(
        vault.get_edge("e_first").unwrap().unwrap().status,
        EdgeStatus::Pruned
    );
    // Several pruned rows may share a slot.
    vault
        .set_edge_status("e_again", &HUMAN, EdgeStatus::Pruned)
        .unwrap();
    vault
        .create_edge(edge(
            "e_third",
            "p_a",
            "p_b",
            HUMAN,
            Some(EdgeStatus::Pruned),
        ))
        .unwrap();
    let slot: Vec<EdgeStatus> = vault
        .list_edges()
        .unwrap()
        .iter()
        .filter(|edge| {
            edge.source_post_id == "p_a"
                && edge.target_post_id == "p_b"
                && edge.edge_type == "supports"
                && edge.anchor_node_id.is_none()
        })
        .map(|edge| edge.status)
        .collect();
    assert_eq!(slot.len(), 4);
    assert!(slot.iter().all(|status| *status == EdgeStatus::Pruned));
    // The anchored Arrow on the same pair is untouched and still active.
    assert_eq!(
        vault.get_edge("e_anchored").unwrap().unwrap().status,
        EdgeStatus::Canon
    );
    vault.close().unwrap();
}

#[test]
fn alias_of_keeps_one_active_target_per_source() {
    let vault = Vault::open_in_memory(key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault.create_post(post("variant", None, false)).unwrap();
    vault.create_post(post("canonical", None, false)).unwrap();
    vault.create_post(post("canonical_2", None, false)).unwrap();
    let alias = |edge_id: &str, target: &str| NewEdge {
        edge_type: "alias_of".into(),
        ..edge(edge_id, "variant", target, HUMAN, None)
    };

    vault.create_edge(alias("e_alias", "canonical")).unwrap();
    let second = vault
        .create_edge(alias("e_alias_2", "canonical_2"))
        .unwrap_err();
    match second {
        StoreError::EdgeConflict(reason) => {
            assert!(reason.contains("e_alias"), "names the occupant: {reason}")
        }
        other => panic!("expected EdgeConflict, got {other:?}"),
    }
    assert!(vault.get_edge("e_alias_2").unwrap().is_none());

    // The constraint is per source: another variant may point at the same canonical post.
    vault.create_post(post("variant_2", None, false)).unwrap();
    vault
        .create_edge(NewEdge {
            edge_type: "alias_of".into(),
            ..edge("e_alias_other", "variant_2", "canonical", HUMAN, None)
        })
        .unwrap();
    // Non-alias types on the same source are unaffected.
    vault
        .create_edge(edge("e_supports", "variant", "canonical_2", HUMAN, None))
        .unwrap();

    // A pruned alias frees the slot for a replacement; un-pruning both is impossible.
    vault
        .set_edge_status("e_alias", &HUMAN, EdgeStatus::Pruned)
        .unwrap();
    vault
        .create_edge(alias("e_alias_2", "canonical_2"))
        .unwrap();
    assert!(matches!(
        vault.set_edge_status("e_alias", &HUMAN, EdgeStatus::Canon),
        Err(StoreError::EdgeConflict(_))
    ));
    // The alias is acyclic too: canonical_2 -> variant would walk back to variant.
    assert!(matches!(
        vault.create_edge(NewEdge {
            edge_type: "alias_of".into(),
            ..edge("e_alias_back", "canonical_2", "variant", HUMAN, None)
        }),
        Err(StoreError::EdgeConflict(_))
    ));
    vault.close().unwrap();
}

#[test]
fn post_facet_columns_default_through_create_post_and_are_unique_when_set() {
    let dir = tempdir().unwrap();
    let path = vault_path(&dir);
    let vault = Vault::open(&path, key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault.create_post(post("p_plain", None, false)).unwrap();
    let created = vault.get_post("p_plain").unwrap().unwrap();
    assert_eq!(created.role, PostRole::Post);
    assert_eq!(created.canonical_key, None);
    assert_eq!(created.data_json, "{}");
    assert_eq!(created.source_ref, None);
    assert_eq!(created.source_meta_json, "{}");
    vault
        .create_post(post("p_concept", Some("p_plain"), false))
        .unwrap();
    vault
        .create_post(post("p_concept_pruned", Some("p_plain"), false))
        .unwrap();
    vault
        .create_post(post("p_message", Some("p_plain"), false))
        .unwrap();
    vault
        .set_post_visibility("p_concept_pruned", &HUMAN, Visibility::Pruned)
        .unwrap();
    vault.close().unwrap();

    // The typed API has no metadata setter yet this slice; raw SQL proves the schema contract.
    let raw = raw_conn(&path);
    raw.execute(
        "UPDATE posts SET role = 'concept', canonical_key = 'grace', data_json = '{\"aliases\":[\"gracia\"]}' \
         WHERE post_id = 'p_concept'",
        [],
    )
    .unwrap();
    raw.execute(
        "UPDATE posts SET role = 'concept', canonical_key = 'grace' WHERE post_id = 'p_concept_pruned'",
        [],
    )
    .unwrap();
    // A pruned concept does not occupy the canonical key.
    raw.execute(
        "UPDATE posts SET role = 'dsh_response', source_ref = 'dsh:v1:s1:t4:response', \
                source_meta_json = '{\"session\":\"s1\",\"turn\":4}' \
         WHERE post_id = 'p_message'",
        [],
    )
    .unwrap();
    // Pruning the pruned duplicate frees nothing: the live concept still owns 'grace'.
    let second_live = raw.execute(
        "UPDATE posts SET role = 'concept', canonical_key = 'grace' WHERE post_id = 'p_message'",
        [],
    );
    assert!(
        second_live.is_err(),
        "a second live concept may not share a canonical key"
    );
    let second_ref = raw.execute(
        "UPDATE posts SET source_ref = 'dsh:v1:s1:t4:response' WHERE post_id = 'p_concept'",
        [],
    );
    assert!(second_ref.is_err(), "source_ref is unique when set");
    // CHECKs: the role vocabulary and the JSON-object shape.
    for (sql, why) in [
        (
            "UPDATE posts SET role = 'bogus' WHERE post_id = 'p_message'",
            "unknown role",
        ),
        (
            "UPDATE posts SET data_json = '[]' WHERE post_id = 'p_message'",
            "data_json must be an object",
        ),
        (
            "UPDATE posts SET source_meta_json = 'nope' WHERE post_id = 'p_message'",
            "source_meta_json must be JSON",
        ),
        (
            "UPDATE posts SET source_meta_json = '3' WHERE post_id = 'p_message'",
            "source_meta_json must be an object",
        ),
    ] {
        assert!(raw.execute(sql, []).is_err(), "{why} must be refused");
    }
    // Distinct keys and refs are fine; NULL canonical_key / source_ref never collide.
    raw.execute(
        "UPDATE posts SET role = 'skill', canonical_key = 'skill:stet', data_json = '{}' WHERE post_id = 'p_message'",
        [],
    )
    .unwrap();
    drop(raw);

    let vault = Vault::open(&path, key()).unwrap();
    let concept = vault.get_post("p_concept").unwrap().unwrap();
    assert_eq!(concept.role, PostRole::Concept);
    assert_eq!(concept.canonical_key.as_deref(), Some("grace"));
    assert_eq!(concept.data_json, "{\"aliases\":[\"gracia\"]}");
    let skill = vault.get_post("p_message").unwrap().unwrap();
    assert_eq!(skill.role, PostRole::Skill);
    assert_eq!(skill.source_ref.as_deref(), Some("dsh:v1:s1:t4:response"));
    assert_eq!(skill.source_meta_json, "{\"session\":\"s1\",\"turn\":4}");
    assert_eq!(
        vault
            .list_posts()
            .unwrap()
            .iter()
            .find(|p| p.post_id == "p_concept")
            .unwrap()
            .role,
        PostRole::Concept
    );
    vault.close().unwrap();
}

#[test]
fn edge_votes_and_walks_are_human_only_and_aggregate_per_edge() {
    let vault = Vault::open_in_memory(key()).unwrap();
    let second_human = [0x13; 32];
    vault.create_actor(human_actor()).unwrap();
    vault
        .create_actor(NewActor {
            pubkey: second_human,
            kind: ActorKind::Human,
            label: "second author".into(),
            parent_pubkey: None,
            created_at: 3,
        })
        .unwrap();
    vault.create_actor(bot_actor(BOT)).unwrap();
    vault.create_post(post("p_a", None, false)).unwrap();
    vault.create_post(post("p_b", None, false)).unwrap();
    vault
        .create_edge(edge("e_ab", "p_a", "p_b", HUMAN, None))
        .unwrap();

    // No votes initially: the aggregate is the default zero-valued tally.
    assert_eq!(
        vault.edge_vote_tally("e_ab", &HUMAN).unwrap(),
        EdgeVoteTally::default()
    );
    vault.vote_edge("e_ab", &HUMAN, 1, 100).unwrap();
    let tally = vault.edge_vote_tally("e_ab", &HUMAN).unwrap();
    assert_eq!(
        (tally.up, tally.down, tally.score, tally.mine),
        (1, 0, 1, 1)
    );

    vault.vote_edge("e_ab", &HUMAN, -1, 101).unwrap();
    vault.vote_edge("e_ab", &second_human, 1, 102).unwrap();
    let tally = vault.edge_vote_tally("e_ab", &HUMAN).unwrap();
    assert_eq!(
        (tally.up, tally.down, tally.score, tally.mine),
        (1, 1, 0, -1)
    );
    assert_eq!(
        vault.edge_vote_tally("e_ab", &second_human).unwrap().mine,
        1
    );

    // Clearing removes only that human's vote.
    vault.vote_edge("e_ab", &HUMAN, 0, 103).unwrap();
    let tally = vault.edge_vote_tally("e_ab", &HUMAN).unwrap();
    assert_eq!(
        (tally.up, tally.down, tally.score, tally.mine),
        (1, 0, 1, 0)
    );

    // Voting never changes the Arrow's standing.
    assert_eq!(
        vault.get_edge("e_ab").unwrap().unwrap().status,
        EdgeStatus::Canon
    );
    assert!(matches!(
        vault.vote_edge("e_ab", &BOT, 1, 104),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.vote_edge("e_ab", &HUMAN, 2, 105),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.vote_edge("e_missing", &HUMAN, 1, 106),
        Err(StoreError::EdgeNotFound(_))
    ));

    // Walks are append-only, direction-scoped counts; they do not affect votes or standing.
    assert_eq!(
        vault.edge_walk_tally("e_ab").unwrap(),
        EdgeWalkTally::default()
    );
    vault.record_edge_walk("e_ab", &HUMAN, "out", 200).unwrap();
    vault.record_edge_walk("e_ab", &HUMAN, "out", 201).unwrap();
    vault.record_edge_walk("e_ab", &HUMAN, "in", 202).unwrap();
    let walks = vault.edge_walk_tally("e_ab").unwrap();
    assert_eq!((walks.outbound, walks.inbound, walks.total), (2, 1, 3));
    assert!(matches!(
        vault.record_edge_walk("e_ab", &BOT, "out", 203),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.record_edge_walk("e_ab", &HUMAN, "sideways", 204),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.record_edge_walk("e_missing", &HUMAN, "out", 205),
        Err(StoreError::EdgeNotFound(_))
    ));
}
