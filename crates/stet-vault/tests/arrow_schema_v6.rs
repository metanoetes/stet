//! Schema v6 migration acceptance: a live v5 file (no facet columns, `tag` Arrows, no ledger) is
//! migrated in one transaction to the same layout a fresh vault has, old rows are converted rather
//! than rewritten, the migration refuses cleanly on duplicates it is not allowed to resolve, and
//! the `scaffold_runs` ledger guards its contract even while unused.
//!
//! Raw `rusqlite` connections are used only as an external observer/attacker.

mod common;

use std::path::Path;

use rusqlite::{params, Connection};
use stet_vault::store::*;
use tempfile::tempdir;

const KEY_BYTES: [u8; 32] = [0x9c; 32];
const HUMAN: [u8; 32] = [0x11; 32];
const BOT: [u8; 32] = [0x21; 32];

fn key() -> Key {
    Key::from_bytes(KEY_BYTES)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn raw_conn(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(&KEY_BYTES)))
        .unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    conn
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

fn post(post_id: &str) -> NewPost {
    NewPost {
        post_id: post_id.into(),
        parent_post_id: None,
        author_pubkey: HUMAN,
        board: "stet".into(),
        visibility: Visibility::Canon,
        vault_only: false,
        created_at: 10,
    }
}

fn arrow(edge_id: &str, edge_type: &str, source: &str, target: &str, author: [u8; 32]) -> NewEdge {
    NewEdge {
        edge_id: edge_id.into(),
        source_post_id: source.into(),
        target_post_id: target.into(),
        edge_type: edge_type.into(),
        author_pubkey: author,
        rationale: format!("why {edge_id}"),
        status: None,
        anchor_node_id: None,
        data_json: "{}".into(),
        created_at: 20,
    }
}

fn change(post_id: &str, text: &str) -> NewChange {
    NewChange {
        post_id: post_id.into(),
        author_pubkey: HUMAN,
        change_hash: [7; 32],
        heads: vec!["head".into()],
        change_bytes: text.as_bytes().to_vec(),
        created_at: 30,
        base_tx_id: None,
        nodes: Some(vec![NodeInput {
            node_id: "n_0".into(),
            ordinal: 0,
            kind: NodeKind::Paragraph,
            text: text.into(),
            attribution_json: "[]".into(),
        }]),
    }
}

/// `(name, type, notnull, default, pk)` for every column of `table`, in column order.
fn columns(raw: &Connection, table: &str) -> Vec<(String, String, i64, Option<String>, i64)> {
    raw.prepare(&format!("PRAGMA table_info({table})"))
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn objects(raw: &Connection, kind: &str, names: &[&str]) -> Vec<(String, String)> {
    let mut stmt = raw
        .prepare(&format!(
            "SELECT name, sql FROM sqlite_master WHERE type = '{kind}' AND name IN ({}) ORDER BY name",
            names.iter().map(|n| format!("'{n}'")).collect::<Vec<_>>().join(",")
        ))
        .unwrap();
    stmt.query_map([], |row| {
        Ok((row.get(0)?, row.get::<_, Option<String>>(1)?))
    })
    .unwrap()
    .map(|row| {
        let (name, sql) = row.unwrap();
        (name, sql.unwrap_or_default())
    })
    .collect()
}

const V6_INDEXES: [&str; 8] = [
    "posts_source_ref",
    "posts_canonical_key",
    "post_edges_type_source_status",
    "post_edges_type_target_status",
    "post_edges_active_dedupe",
    "post_edges_alias_of_unique",
    "scaffold_runs_post_content",
    "scaffold_runs_status",
];

/// A current vault seeded like a live v5 file: two `tag` Arrows (both directions of the old "tag
/// points at a concept post" habit), one `supports` Arrow, a bot `tag` proposal, a pruned `tag`,
/// a vote and a walk. This build's store refuses `tag`, so the old rows are inserted with raw SQL
/// in the exact v5 column layout after the v6 objects are stripped.
fn seeded_v5(path: &Path) -> (String, String, String) {
    let vault = Vault::open(path, key()).unwrap();
    vault.create_actor(actor(ActorKind::Human, HUMAN)).unwrap();
    vault.create_actor(actor(ActorKind::Bot, BOT)).unwrap();
    for post_id in ["p_a", "p_b", "p_grace"] {
        vault.create_post(post(post_id)).unwrap();
    }
    vault
        .append_change(change("p_a", "Grace is unearned."))
        .unwrap();
    vault.close().unwrap();

    // Make it a live v5 file: no facet columns, no v6 indexes, no ledger, old version marker.
    let raw = raw_conn(path);
    common::strip_v6(&raw).unwrap();
    raw.pragma_update(None, "user_version", common::V5).unwrap();
    let has_role: i64 = raw
        .query_row(
            "SELECT count(*) FROM pragma_table_info('posts') WHERE name = 'role'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        has_role, 0,
        "the fixture must not carry the v6 facet columns"
    );
    let ledger: i64 = raw
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'scaffold_runs'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(ledger, 0);
    for (edge_id, source, target, edge_type, author, status) in [
        ("e_tag_a", "p_a", "p_grace", "tag", HUMAN, "canon"),
        ("e_tag_b", "p_b", "p_grace", "tag", HUMAN, "canon"),
        ("e_supports", "p_a", "p_b", "supports", HUMAN, "canon"),
        ("e_tag_bot", "p_a", "p_b", "tag", BOT, "proposed"),
        ("e_tag_pruned", "p_grace", "p_a", "tag", HUMAN, "pruned"),
    ] {
        raw.execute(
            "INSERT INTO post_edges \
               (edge_id, source_post_id, target_post_id, edge_type, author_pubkey, rationale, status, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 20)",
            params![edge_id, source, target, edge_type, author.as_slice(), format!("why {edge_id}"), status],
        )
        .unwrap();
    }
    raw.execute(
        "INSERT INTO edge_votes (edge_id, actor_pubkey, value, created_at) VALUES ('e_tag_a', ?1, 1, 40)",
        params![HUMAN.as_slice()],
    )
    .unwrap();
    raw.execute(
        "INSERT INTO edge_walks (edge_id, actor_pubkey, direction, created_at) \
         VALUES ('e_tag_a', ?1, 'out', 41)",
        params![HUMAN.as_slice()],
    )
    .unwrap();
    let tag_rows: i64 = raw
        .query_row(
            "SELECT count(*) FROM post_edges WHERE edge_type = 'tag'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tag_rows, 4);
    drop(raw);
    ("p_a".into(), "p_grace".into(), "e_tag_a".into())
}

#[test]
fn v5_vault_migrates_to_v6_converts_tag_and_matches_a_fresh_layout() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("v5.sqlite");
    let (p_a, p_grace, e_tag_a) = seeded_v5(&path);

    let vault = Vault::open(&path, key()).unwrap();
    assert_eq!(SCHEMA_VERSION, 7);
    assert_eq!(vault.schema_version().unwrap(), 7);
    assert_eq!(Vault::expected_schema_version(), 7);

    // Old rows are converted, not rewritten: same ids, authors, standing, rationale, timestamps.
    let edges = vault.list_edges().unwrap();
    assert_eq!(edges.len(), 5);
    let by_id = |id: &str| edges.iter().find(|edge| edge.edge_id == id).unwrap();
    let converted = by_id("e_tag_a");
    assert_eq!(converted.edge_type, "subtag_of");
    assert_eq!(converted.source_post_id, p_a);
    assert_eq!(converted.target_post_id, p_grace);
    assert_eq!(converted.status, EdgeStatus::Canon);
    assert_eq!(converted.rationale, "why e_tag_a");
    assert_eq!(converted.created_at, 20);
    assert_eq!(converted.author_pubkey, HUMAN);
    assert_eq!(converted.anchor_node_id, None);
    assert_eq!(converted.data_json, "{}");
    assert_eq!(by_id("e_tag_b").edge_type, "subtag_of");
    assert_eq!(by_id("e_tag_bot").edge_type, "subtag_of");
    assert_eq!(by_id("e_tag_bot").status, EdgeStatus::Proposed);
    assert_eq!(by_id("e_tag_bot").author_pubkey, BOT);
    let pruned = by_id("e_tag_pruned");
    assert_eq!(pruned.edge_type, "subtag_of");
    assert_eq!(pruned.status, EdgeStatus::Pruned);
    assert_eq!(
        by_id("e_supports").edge_type,
        "supports",
        "unrelated types are untouched"
    );
    assert!(
        edges.iter().all(|edge| edge.edge_type != "tag"),
        "no tag Arrow survives the migration"
    );
    // Votes and walks keep pointing at the same edge ids.
    let tally = vault.edge_vote_tally(&e_tag_a, &HUMAN).unwrap();
    assert_eq!((tally.up, tally.score, tally.mine), (1, 1, 1));
    assert_eq!(vault.edge_walk_tally(&e_tag_a).unwrap().total, 1);
    // Posts keep their content and read back with the v6 defaults.
    for post_id in ["p_a", "p_b", "p_grace"] {
        let stored = vault.get_post(post_id).unwrap().unwrap();
        assert_eq!(stored.role, PostRole::Post);
        assert_eq!(stored.canonical_key, None);
        assert_eq!(stored.data_json, "{}");
        assert_eq!(stored.source_ref, None);
        assert_eq!(stored.source_meta_json, "{}");
    }
    assert_eq!(
        vault.list_nodes(&p_a).unwrap()[0].text,
        "Grace is unearned."
    );
    // New `tag` writes are refused by the store-invariant slice: the vocabulary is `subtag_of`.
    match vault.create_edge(arrow("e_tag_after", "tag", "p_b", "p_a", HUMAN)) {
        Err(StoreError::EdgeTypeRejected(rejected)) => assert_eq!(rejected, "tag"),
        other => panic!("expected EdgeTypeRejected, got {other:?}"),
    }
    assert!(vault.get_edge("e_tag_after").unwrap().is_none());
    vault.close().unwrap();

    // Reopening is an idempotent verify, not a second conversion pass.
    let vault = Vault::open(&path, key()).unwrap();
    assert_eq!(vault.schema_version().unwrap(), 7);
    assert_eq!(vault.list_edges().unwrap().len(), 5);
    assert_eq!(
        vault.get_edge("e_tag_a").unwrap().unwrap().edge_type,
        "subtag_of"
    );
    vault.close().unwrap();

    // The migrated file has exactly the layout a fresh vault emits: column order, types, NOT
    // NULL, defaults, keys, and the v6 index definitions and ledger triggers.
    let reference_dir = tempdir().unwrap();
    let reference_path = reference_dir.path().join("fresh.sqlite");
    Vault::open(&reference_path, key())
        .unwrap()
        .close()
        .unwrap();
    let migrated = raw_conn(&path);
    let fresh = raw_conn(&reference_path);
    for table in ["posts", "post_edges", "scaffold_runs"] {
        assert_eq!(
            columns(&migrated, table),
            columns(&fresh, table),
            "{table} layout differs between a migrated and a fresh vault"
        );
    }
    assert_eq!(
        objects(&migrated, "index", &V6_INDEXES),
        objects(&fresh, "index", &V6_INDEXES)
    );
    assert_eq!(
        objects(&migrated, "index", &V6_INDEXES).len(),
        V6_INDEXES.len()
    );
    assert_eq!(
        objects(
            &migrated,
            "trigger",
            &[
                "scaffold_runs_content_immutable",
                "scaffold_runs_terminal_immutable",
                "scaffold_runs_no_delete"
            ]
        ),
        objects(
            &fresh,
            "trigger",
            &[
                "scaffold_runs_content_immutable",
                "scaffold_runs_terminal_immutable",
                "scaffold_runs_no_delete"
            ]
        )
    );
    let ledger_sql: String = migrated
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'scaffold_runs'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(ledger_sql.contains("STRICT"), "{ledger_sql}");
}

#[test]
fn v5_migration_is_refused_cleanly_on_duplicate_active_arrows_and_leaves_the_file_at_v5() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("dup.sqlite");
    seeded_v5(&path);

    // v5 allowed the same (source, target, tag) slot to repeat. Insert the duplicate with raw
    // SQL because this build's store already refuses it.
    let raw = raw_conn(&path);
    let human_blob: Vec<u8> = raw
        .query_row("SELECT pubkey FROM actors LIMIT 1", [], |row| row.get(0))
        .unwrap();
    raw.execute(
        "INSERT INTO post_edges (edge_id, source_post_id, target_post_id, edge_type, author_pubkey, rationale, status, created_at) \
         VALUES ('e_tag_a_again', 'p_a', 'p_grace', 'tag', ?1, 'repeat', 'proposed', 21)",
        params![human_blob],
    )
    .unwrap();
    drop(raw);

    match Vault::open(&path, key()) {
        Err(StoreError::MigrationBlocked { from, to, reason }) => {
            // The migration runs v5 -> v6 -> v7 in one transaction; the target is the current
            // version and the whole transaction rolls back together.
            assert_eq!((from, to), (5, 7));
            assert!(
                reason.contains("p_a -> p_grace subtag_of x2"),
                "the reason names the slot after conversion: {reason}"
            );
        }
        Ok(_) => panic!("a duplicate-active v5 vault must not open"),
        Err(err) => panic!("expected MigrationBlocked, got {err:?}"),
    }

    // Nothing was changed: still v5, still `tag`, still no facet columns or ledger.
    let raw = raw_conn(&path);
    let version: i64 = raw
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 5);
    assert!(!columns(&raw, "posts").iter().any(|c| c.0 == "role"));
    assert!(!columns(&raw, "post_edges")
        .iter()
        .any(|c| c.0 == "anchor_node_id"));
    let tag_rows: i64 = raw
        .query_row(
            "SELECT count(*) FROM post_edges WHERE edge_type = 'tag'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tag_rows, 5);
    let ledger: i64 = raw
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name IN ('scaffold_runs', 'post_edges_active_dedupe')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(ledger, 0);
    // The human retires the redundant Arrow; the migration then goes through and keeps both rows.
    raw.execute(
        "UPDATE post_edges SET status = 'pruned' WHERE edge_id = 'e_tag_a_again'",
        [],
    )
    .unwrap();
    drop(raw);

    let vault = Vault::open(&path, key()).unwrap();
    assert_eq!(vault.schema_version().unwrap(), 7);
    let again = vault.get_edge("e_tag_a_again").unwrap().unwrap();
    assert_eq!(
        (again.edge_type.as_str(), again.status),
        ("subtag_of", EdgeStatus::Pruned)
    );
    assert_eq!(
        vault.get_edge("e_tag_a").unwrap().unwrap().status,
        EdgeStatus::Canon
    );
    vault.close().unwrap();
}

#[test]
fn v5_migration_is_refused_when_a_source_keeps_two_active_alias_of_arrows() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("alias.sqlite");
    let vault = Vault::open(&path, key()).unwrap();
    vault.create_actor(actor(ActorKind::Human, HUMAN)).unwrap();
    for post_id in ["p_variant", "p_x", "p_y"] {
        vault.create_post(post(post_id)).unwrap();
    }
    vault
        .create_edge(arrow("e_alias_x", "alias_of", "p_variant", "p_x", HUMAN))
        .unwrap();
    vault.close().unwrap();
    let raw = raw_conn(&path);
    common::strip_v6(&raw).unwrap();
    let human_blob: Vec<u8> = raw
        .query_row("SELECT pubkey FROM actors LIMIT 1", [], |row| row.get(0))
        .unwrap();
    raw.execute(
        "INSERT INTO post_edges (edge_id, source_post_id, target_post_id, edge_type, author_pubkey, rationale, status, created_at) \
         VALUES ('e_alias_y', 'p_variant', 'p_y', 'alias_of', ?1, '', 'canon', 22)",
        params![human_blob],
    )
    .unwrap();
    raw.pragma_update(None, "user_version", common::V5).unwrap();
    drop(raw);

    match Vault::open(&path, key()) {
        Err(StoreError::MigrationBlocked { from, to, reason }) => {
            assert_eq!((from, to), (5, 7));
            assert!(
                reason.contains("p_variant x2") && reason.contains("alias_of"),
                "{reason}"
            );
        }
        Ok(_) => panic!("a duplicate-active v5 vault must not open"),
        Err(err) => panic!("expected MigrationBlocked, got {err:?}"),
    }
    let raw = raw_conn(&path);
    let version: i64 = raw
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 5);
}

#[test]
fn scaffold_runs_ledger_is_strict_and_guards_its_lifecycle() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("ledger.sqlite");
    let vault = Vault::open(&path, key()).unwrap();
    vault.create_actor(actor(ActorKind::Human, HUMAN)).unwrap();
    for post_id in ["p_a", "p_pair", "p_other"] {
        vault.create_post(post(post_id)).unwrap();
    }
    let tx_id = vault
        .append_change(change("p_a", "Body."))
        .unwrap()
        .tx_id()
        .unwrap();
    vault.close().unwrap();

    let raw = raw_conn(&path);
    // Probes embed the seeded tx_id and a 32-byte hash literally so every statement binds nothing;
    // rusqlite would otherwise reject a mismatched parameter count for the wrong reason.
    let hash = format!("x'{}'", "09".repeat(32));
    let probe = |run_id: &str, sql: String| {
        assert!(
            raw.execute(&sql, []).is_err(),
            "{run_id} must be refused: {sql}"
        );
    };

    // A run starts as `running` with the revision it read pinned.
    raw.execute(
        "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, pair_post_id, trigger_kind, status, model, created_at) \
         VALUES ('r_1', 'p_a', ?1, ?2, 'p_pair', 'save', 'running', 'model-x', 100)",
        params![tx_id, [9u8; 32]],
    )
    .unwrap();
    // Even while running, the content columns are immutable (a retry is a new row).
    for sql in [
        "UPDATE scaffold_runs SET model = 'other' WHERE run_id = 'r_1'",
        "UPDATE scaffold_runs SET attempt = 2 WHERE run_id = 'r_1'",
        "UPDATE scaffold_runs SET post_id = 'p_other' WHERE run_id = 'r_1'",
        "UPDATE scaffold_runs SET pair_post_id = 'p_other' WHERE run_id = 'r_1'",
    ] {
        assert!(raw.execute(sql, []).is_err(), "{sql} must be refused");
    }
    // The row is finished exactly once: running -> committed with tokens and a result.
    raw.execute(
        "UPDATE scaffold_runs SET status = 'committed', finished_at = 105, tokens_in = 120, tokens_out = 40, \
                result_json = '{\"placements\":2}' WHERE run_id = 'r_1'",
        [],
    )
    .unwrap();
    let stored: (String, i64, i64, i64, String, i64) = raw
        .query_row(
            "SELECT status, tokens_in, tokens_out, finished_at, result_json, attempt FROM scaffold_runs WHERE run_id = 'r_1'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )
        .unwrap();
    assert_eq!(
        stored,
        (
            "committed".into(),
            120,
            40,
            105,
            "{\"placements\":2}".into(),
            1
        )
    );
    // Terminal rows are immutable and nothing is ever deleted.
    for sql in [
        "UPDATE scaffold_runs SET status = 'failed', error_code = 'late' WHERE run_id = 'r_1'",
        "UPDATE scaffold_runs SET result_json = '{}' WHERE run_id = 'r_1'",
        "DELETE FROM scaffold_runs WHERE run_id = 'r_1'",
    ] {
        assert!(raw.execute(sql, []).is_err(), "{sql} must be refused");
    }
    // A failed run carries an error code and a finish time; then it is terminal too.
    raw.execute(
        "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at) \
         VALUES ('r_2', 'p_a', ?1, ?2, 'turn_import', 'running', 200)",
        params![tx_id, [9u8; 32]],
    )
    .unwrap();
    raw.execute(
        "UPDATE scaffold_runs SET status = 'failed', finished_at = 201, error_code = 'llm_timeout' WHERE run_id = 'r_2'",
        [],
    )
    .unwrap();
    assert!(raw
        .execute(
            "UPDATE scaffold_runs SET error_code = 'other' WHERE run_id = 'r_2'",
            []
        )
        .is_err());

    // Lifecycle CHECKs.
    let probes: [(&str, &str); 12] = [
        (
            "r_running_finished",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at, finished_at) \
             VALUES ('r_running_finished', 'p_a', {tx}, {hash}, 'save', 'running', 300, 301)",
        ),
        (
            "r_terminal_unfinished",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at) \
             VALUES ('r_terminal_unfinished', 'p_a', {tx}, {hash}, 'save', 'committed', 300)",
        ),
        (
            "r_failed_no_code",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at, finished_at) \
             VALUES ('r_failed_no_code', 'p_a', {tx}, {hash}, 'save', 'failed', 300, 301)",
        ),
        (
            "r_committed_with_code",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at, finished_at, error_code) \
             VALUES ('r_committed_with_code', 'p_a', {tx}, {hash}, 'save', 'committed', 300, 301, 'x')",
        ),
        (
            "r_skipped_with_tokens",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at, finished_at, tokens_in) \
             VALUES ('r_skipped_with_tokens', 'p_a', {tx}, {hash}, 'save', 'skipped', 300, 301, 5)",
        ),
        (
            "r_attempt_zero",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at, attempt) \
             VALUES ('r_attempt_zero', 'p_a', {tx}, {hash}, 'save', 'running', 300, 0)",
        ),
        (
            "r_self_pair",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, pair_post_id, trigger_kind, status, created_at) \
             VALUES ('r_self_pair', 'p_a', {tx}, {hash}, 'p_a', 'save', 'running', 300)",
        ),
        (
            "r_array_result",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at, finished_at, result_json) \
             VALUES ('r_array_result', 'p_a', {tx}, {hash}, 'save', 'committed', 300, 301, '[]')",
        ),
        (
            "r_blank_trigger",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at) \
             VALUES ('r_blank_trigger', 'p_a', {tx}, {hash}, '  ', 'running', 300)",
        ),
        (
            "r_unknown_status",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at) \
             VALUES ('r_unknown_status', 'p_a', {tx}, {hash}, 'save', 'done', 300)",
        ),
        (
            "r_finished_before_created",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at, finished_at) \
             VALUES ('r_finished_before_created', 'p_a', {tx}, {hash}, 'save', 'committed', 300, 299)",
        ),
        (
            "r_negative_tokens",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at, finished_at, tokens_out) \
             VALUES ('r_negative_tokens', 'p_a', {tx}, {hash}, 'save', 'committed', 300, 301, -1)",
        ),
    ];
    for (run_id, sql) in probes {
        probe(
            run_id,
            sql.replace("{tx}", &tx_id.to_string())
                .replace("{hash}", &hash),
        );
    }
    // Foreign keys and the hash width.
    for (run_id, sql) in [
        (
            "r_missing_post",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at) \
             VALUES ('r_missing_post', 'p_nope', {tx}, {hash}, 'save', 'running', 300)",
        ),
        (
            "r_missing_tx",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at) \
             VALUES ('r_missing_tx', 'p_a', 999999, {hash}, 'save', 'running', 300)",
        ),
        (
            "r_missing_pair",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, pair_post_id, trigger_kind, status, created_at) \
             VALUES ('r_missing_pair', 'p_a', {tx}, {hash}, 'p_nope', 'save', 'running', 300)",
        ),
        (
            "r_short_hash",
            "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at) \
             VALUES ('r_short_hash', 'p_a', {tx}, x'0102', 'save', 'running', 300)",
        ),
    ] {
        probe(run_id, sql.replace("{tx}", &tx_id.to_string()).replace("{hash}", &hash));
    }
    let rows: i64 = raw
        .query_row("SELECT count(*) FROM scaffold_runs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 2, "only the two legitimate runs were stored");
    // A skipped run (vault_only, cap, suppressed) is legitimate with no model and no tokens.
    raw.execute(
        "INSERT INTO scaffold_runs (run_id, post_id, content_tx_id, content_hash, trigger_kind, status, created_at, finished_at, result_json) \
         VALUES ('r_3', 'p_a', ?1, ?2, 'save', 'skipped', 400, 400, '{\"reason\":\"vault_only\"}')",
        params![tx_id, [9u8; 32]],
    )
    .unwrap();
}

#[test]
fn a_v7_stamped_vault_missing_a_facet_column_fails_closed() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("stamp.sqlite");
    let vault = Vault::open(&path, key()).unwrap();
    vault.create_actor(actor(ActorKind::Human, HUMAN)).unwrap();
    vault.create_post(post("p_a")).unwrap();
    vault.close().unwrap();

    // Someone re-stamped or hand-repaired the file: the version says 7, a facet column is gone.
    // (source_meta_json is the one facet column no index covers, so this isolates the column check.)
    let raw = raw_conn(&path);
    raw.execute_batch("ALTER TABLE posts DROP COLUMN source_meta_json;")
        .unwrap();
    drop(raw);
    match Vault::open(&path, key()) {
        Err(StoreError::SchemaIncomplete(what)) => {
            assert_eq!(what, "column posts.source_meta_json");
        }
        other => match other {
            Ok(_) => panic!("a vault without posts.source_meta_json must not open"),
            Err(err) => panic!("expected SchemaIncomplete, got {err:?}"),
        },
    }
    // The file is untouched by the refusal and still opens for a raw reader at the same version.
    let raw = raw_conn(&path);
    let version: i64 = raw
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 7);
}
