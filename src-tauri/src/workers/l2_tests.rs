// Included into `workers::l2` via `include!` so tests are addressable as `workers::l2::<name>`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;

use crate::core::burst::{CloseReason, L1Event};
use crate::keychain::{KeyStore, KeychainError};
use crate::store::bursts::{insert_raw_burst, query_bursts};
use crate::store::vault::Vault;
use crate::store::wire::{hex_encode, ChangeMetaIn, EventsBatchIn, L1RowIn, NodeBirthIn};
use crate::store::open;

#[derive(Default)]
pub(crate) struct MemKs(Mutex<HashMap<String, Vec<u8>>>);

impl KeyStore for MemKs {
    fn load_kek(&self, r: &str) -> Result<Option<Vec<u8>>, KeychainError> {
        Ok(self.0.lock().unwrap().get(r).cloned())
    }
    fn store_kek(&self, r: &str, kek: &[u8]) -> Result<(), KeychainError> {
        self.0.lock().unwrap().insert(r.to_string(), kek.to_vec());
        Ok(())
    }
    fn delete_kek(&self, r: &str) -> Result<bool, KeychainError> {
        Ok(self.0.lock().unwrap().remove(r).is_some())
    }
}

// `pub(crate)` so `workers::l3`'s tests seed real Layer 1 rows through the same path the app uses.
pub(crate) fn append_step(
    vault: &Vault,
    seq: i64,
    t_ms: i64,
    node_id: &str,
    op_type: &str,
    chars_ins: i64,
    chars_del: i64,
    inserted: &str,
    born: Option<(&str, Option<&str>)>,
) {
    let doc_id = vault.default_doc_id().to_string();
    let human_hex = hex_encode(&vault.identity().human_pubkey);
    let mut hash_bytes = [0u8; 32];
    hash_bytes[..8].copy_from_slice(&(seq as u64).to_be_bytes());
    let hash_hex = hex_encode(&hash_bytes);

    vault
        .append_change(
            ChangeMetaIn {
                heads: vec![],
                texts: vec![],
                doc_id: doc_id.clone(),
                hash: hash_hex.clone(),
                actor: "11".repeat(16),
                seq,
                author: Some(human_hex.clone()),
                am_time_s: t_ms / 1_000,
                deps: vec![],
                ingested_ms: t_ms,
            },
            format!("change-bytes-{seq}").into_bytes(),
        )
        .unwrap()
        .blocking_recv()
        .unwrap()
        .unwrap();

    let births = match born {
        Some((born_kind, parent_id)) => vec![NodeBirthIn {
            node_id: node_id.to_string(),
            born_kind: born_kind.to_string(),
            parent_id: parent_id.map(str::to_string),
            born_row: Some(0),
        }],
        None => vec![],
    };

    vault
        .append_events(EventsBatchIn {
            doc_id,
            rows: vec![L1RowIn {
                kind: "change".to_string(),
                change_hash: hash_hex,
                ord: 0,
                t_ms,
                actor_pubkey: human_hex,
                node_id: node_id.to_string(),
                op_type: op_type.to_string(),
                chars_ins,
                chars_del,
                inserted: inserted.to_string(),
                deleted: "x".repeat(chars_del as usize),
            }],
            births,
            ends: vec![],
        })
        .unwrap()
        .blocking_recv()
        .unwrap()
        .unwrap();
}

#[test]
fn seeded_store_pass_closes_expected_bursts_leaves_tail_open_and_reads_query_only() {
    #[derive(serde::Deserialize)]
    struct Golden {
        now_ms: i64,
        config: BurstConfig,
        events: Vec<L1Event>,
        expected_bursts: Vec<Burst>,
    }

    let raw = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../contract/fixtures/l2_session.json"),
    )
    .unwrap();
    let golden: Golden = serde_json::from_str(&raw).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("stet.db");
    let raw_key = [0x33u8; 32];
    let ks = MemKs::default();
    let vault = Vault::open_with_l2_config(
        &db_path,
        Key::from_bytes(raw_key),
        &ks,
        500,
        [0x01; 16],
        golden.config.clone(),
    )
    .unwrap();
    let doc_id = vault.default_doc_id().to_string();

    // Verify `open_reader` is genuinely `query_only`: any write attempt on the reader connection errors out.
    let reader_probe = open_reader(&db_path, &Key::from_bytes(raw_key)).unwrap();
    let write_on_reader = reader_probe.execute("INSERT INTO docs (doc_id, created_ms) VALUES (?1, 1)", [&doc_id]);
    assert!(write_on_reader.is_err(), "open_reader must enforce PRAGMA query_only = ON");
    drop(reader_probe);

    // Seed all 9 events from the golden session into the store.
    let mut seen_nodes = std::collections::HashSet::new();
    for (idx, e) in golden.events.iter().enumerate() {
        let born = if seen_nodes.insert(e.node_id.clone()) {
            Some(("init", None))
        } else {
            None
        };
        append_step(
            &vault,
            (idx + 1) as i64,
            e.t_ms,
            &e.node_id,
            e.op_type.as_str(),
            e.chars_ins,
            e.chars_del,
            &e.inserted,
            born,
        );
    }

    // Pass 1 at `golden.now_ms` (14_500): closes exactly the 4 expected bursts; events 8..=9 stay open!
    let inserted = vault.run_l2_pass(golden.now_ms).unwrap();
    assert_eq!(inserted, 4);

    let persisted = vault.l2_bursts(&doc_id, None, None).unwrap();
    assert_eq!(persisted.len(), 4);
    for (dto, exp) in persisted.iter().zip(golden.expected_bursts.iter()) {
        assert_eq!(dto.doc_id, doc_id);
        assert_eq!(dto.node_id, exp.node_id);
        assert_eq!(dto.tx_first, exp.tx_first);
        assert_eq!(dto.tx_last, exp.tx_last);
        assert_eq!(dto.t_start_ms, exp.t_start_ms);
        assert_eq!(dto.t_end_ms, exp.t_end_ms);
        assert_eq!(dto.close_reason, exp.close_reason.as_str());
        assert_eq!(dto.chars_ins, exp.chars_ins);
        assert_eq!(dto.chars_del, exp.chars_del);
        assert_eq!(dto.del_ins_ratio, exp.del_ins_ratio);
        assert_eq!(dto.rewrite_count, exp.rewrite_count);
        assert_eq!(dto.stall_ms, exp.stall_ms);
        assert_eq!(dto.high_friction, exp.high_friction);
        assert_eq!(dto.config_json, exp.config_json);
    }

    // Range filter check on `l2_bursts(doc_id, from_tx, to_tx)`: [3, 6] returns bursts 2 (`3..=4`) and 3 (`5..=6`).
    let subrange = vault.l2_bursts(&doc_id, Some(3), Some(6)).unwrap();
    assert_eq!(subrange.iter().map(|b| (b.tx_first, b.tx_last)).collect::<Vec<_>>(), vec![(3, 4), (5, 6)]);

    // Re-running at the same `now_ms` is idempotent and enqueues ZERO writes (commit_seq does not advance!).
    let seq_before: i64 = open_reader(&db_path, &Key::from_bytes(raw_key))
        .unwrap()
        .query_row("SELECT v FROM store_meta WHERE k = 'commit_seq'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(vault.run_l2_pass(golden.now_ms).unwrap(), 0);
    let seq_after: i64 = open_reader(&db_path, &Key::from_bytes(raw_key))
        .unwrap()
        .query_row("SELECT v FROM store_meta WHERE k = 'commit_seq'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(seq_after, seq_before, "idle pass with no newly closed bursts must not enqueue a write");
    assert_eq!(vault.l2_bursts(&doc_id, None, None).unwrap(), persisted);
}

#[test]
fn rebuild_from_scratch_equals_incremental_and_idempotency_surfaces_check_errors() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("stet.db");
    let raw_key = [0x44u8; 32];
    let ks = MemKs::default();
    let cfg = BurstConfig::default();

    let incremental_rows = {
        let vault = Vault::open_with_l2_config(
            &db_path,
            Key::from_bytes(raw_key),
            &ks,
            100,
            [0x02; 16],
            cfg.clone(),
        )
        .unwrap();
        let doc_id = vault.default_doc_id().to_string();

        // Incremental session with intermediate worker passes (including a live idle-pause close!).
        append_step(&vault, 1, 1_000, "n_node00000001", "insert", 10, 0, "hello test", Some(("init", None)));
        assert_eq!(vault.run_l2_pass(2_000).unwrap(), 0, "open tail stays open at +1000 ms");
        assert_eq!(vault.run_l2_pass(5_005).unwrap(), 1, "idle tick at +4005 ms closes as pause");

        append_step(&vault, 2, 6_000, "n_node00000001", "insert", 45, 0, &"w".repeat(45), None);
        append_step(&vault, 3, 6_500, "n_node00000001", "delete", 0, 25, "", None);
        assert_eq!(vault.run_l2_pass(6_500).unwrap(), 1, "big_delete closes immediately");

        append_step(&vault, 4, 7_000, "n_node00000002", "paste", 18, 0, "\n\npasted paragraph", Some(("paste", None)));
        assert_eq!(vault.run_l2_pass(7_000).unwrap(), 1, "paste closes immediately");

        vault.l2_bursts(&doc_id, None, None).unwrap()
    };
    assert_eq!(incremental_rows.len(), 3);

    // Delete EVERY row in `l2_bursts` (derived table, no delete trigger), then re-chunk from `l1_events`.
    {
        let mut conn = open(&db_path, &Key::from_bytes(raw_key)).unwrap();
        let tx = conn.transaction().unwrap();
        let deleted = tx.execute("DELETE FROM l2_bursts", []).unwrap();
        assert_eq!(deleted, 3);

        // Also verify `write_bursts` idempotency (no duplicates, no mutation) AND that CHECK violations surface!
        let bad_burst = Burst {
            node_id: "n_node00000001".to_string(),
            tx_first: 99,
            tx_last: 50, // violates CHECK (tx_last >= tx_first)
            t_start_ms: 1_000,
            t_end_ms: 1_000,
            close_reason: CloseReason::Pause,
            chars_ins: 1,
            chars_del: 0,
            del_ins_ratio: Some(0.0),
            rewrite_count: 0,
            stall_ms: 0,
            high_friction: false,
            config_json: cfg.to_config_json(),
        };
        let err = write_bursts(&tx, &incremental_rows[0].doc_id, &[bad_burst], &cfg)
            .expect_err("CHECK (tx_last >= tx_first) must surface, never be swallowed by INSERT OR IGNORE");
        assert!(err.to_string().contains("CHECK"), "expected CHECK error, got {err}");

        let bad_reason = insert_raw_burst(
            &tx,
            &incremental_rows[0].doc_id,
            "n_node00000001",
            1,
            1,
            1_000,
            1_000,
            "not_a_valid_reason",
            1,
            0,
            Some(0.0),
            0,
            0,
            0,
            &cfg.to_config_json(),
        )
        .expect_err("invalid close_reason CHECK must surface");
        assert!(bad_reason.to_string().contains("CHECK"), "expected CHECK error, got {bad_reason}");

        tx.commit().unwrap();
    }

    // Reopen Vault and rebuild `l2_bursts` from `l1_events` alone.
    let vault = Vault::open_with_l2_config(
        &db_path,
        Key::from_bytes(raw_key),
        &ks,
        10_000,
        [0x02; 16],
        cfg.clone(),
    )
    .unwrap();
    let doc_id = vault.default_doc_id().to_string();
    assert!(vault.l2_bursts(&doc_id, None, None).unwrap().is_empty());

    assert_eq!(vault.run_l2_pass(10_000).unwrap(), 3);
    let rebuilt_rows = vault.l2_bursts(&doc_id, None, None).unwrap();
    assert_eq!(rebuilt_rows.len(), incremental_rows.len());

    // Compare every derived column (`burst_id` is SQLite rowid; compare all semantic/metric/config columns).
    for (inc, reb) in incremental_rows.iter().zip(rebuilt_rows.iter()) {
        assert_eq!(reb.doc_id, inc.doc_id);
        assert_eq!(reb.node_id, inc.node_id);
        assert_eq!(reb.tx_first, inc.tx_first);
        assert_eq!(reb.tx_last, inc.tx_last);
        assert_eq!(reb.t_start_ms, inc.t_start_ms);
        assert_eq!(reb.t_end_ms, inc.t_end_ms);
        assert_eq!(reb.close_reason, inc.close_reason);
        assert_eq!(reb.chars_ins, inc.chars_ins);
        assert_eq!(reb.chars_del, inc.chars_del);
        assert_eq!(reb.del_ins_ratio, inc.del_ins_ratio);
        assert_eq!(reb.rewrite_count, inc.rewrite_count);
        assert_eq!(reb.stall_ms, inc.stall_ms);
        assert_eq!(reb.high_friction, inc.high_friction);
        assert_eq!(reb.config_json, inc.config_json);
    }
    drop(vault);

    // Re-running `write_bursts` directly with mutated metrics for an existing `(doc_id, tx_first)` must Neither
    // duplicate NOR mutate the existing row.
    let mut conn = open(&db_path, &Key::from_bytes(raw_key)).unwrap();
    let tx = conn.transaction().unwrap();
    let duplicate_attempt = Burst {
        node_id: rebuilt_rows[0].node_id.clone(),
        tx_first: rebuilt_rows[0].tx_first,
        tx_last: rebuilt_rows[0].tx_last,
        t_start_ms: rebuilt_rows[0].t_start_ms,
        t_end_ms: rebuilt_rows[0].t_end_ms,
        close_reason: CloseReason::BigDelete, // different from stored `pause`
        chars_ins: 999_999,                   // different from stored `10`
        chars_del: 999_999,
        del_ins_ratio: Some(1.0),
        rewrite_count: 99,
        stall_ms: 99,
        high_friction: true,
        config_json: cfg.to_config_json(),
    };
    assert_eq!(write_bursts(&tx, &doc_id, &[duplicate_attempt], &cfg).unwrap(), 0);
    tx.commit().unwrap();

    let after_dup = query_bursts(&conn, &doc_id, None, None).unwrap();
    assert_eq!(after_dup.len(), 3);
    assert_eq!(after_dup[0].close_reason, "pause", "existing row must not be mutated on re-run");
    assert_eq!(after_dup[0].chars_ins, 10, "existing row must not be mutated on re-run");
}

#[test]
fn background_worker_wakes_on_structural_event_and_ticks_on_pause() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("stet.db");
    let raw_key = [0x55u8; 32];
    let ks = MemKs::default();
    let fake_now = Arc::new(AtomicI64::new(1_000));
    let clock_for_worker = Arc::clone(&fake_now);

    let vault = Vault::open(&db_path, Key::from_bytes(raw_key), &ks, 1_000, [0x03; 16]).unwrap();
    let doc_id = vault.default_doc_id().to_string();

    // Long 60s tick interval proves the structural event wakes the thread via `post_commit` rather than waiting for a tick.
    let worker = vault
        .spawn_l2_worker(Duration::from_secs(60), Arc::new(move || clock_for_worker.load(Ordering::SeqCst)))
        .unwrap();

    append_step(&vault, 1, 1_000, "n_live00000001", "insert", 6, 0, "hello ", Some(("init", None)));
    append_step(&vault, 2, 1_200, "n_live00000001", "split", 2, 0, "\n\n", None);

    // Wait briefly for the post-commit wake on `stet-l2` to persist the `enter` burst.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let bursts = vault.l2_bursts(&doc_id, None, None).unwrap();
        if bursts.len() == 1 {
            assert_eq!(bursts[0].close_reason, "enter");
            assert_eq!((bursts[0].tx_first, bursts[0].tx_last), (1, 2));
            break;
        }
        assert!(std::time::Instant::now() < deadline, "L2 worker did not wake on structural event");
        std::thread::sleep(Duration::from_millis(10));
    }
    worker.shutdown();

    // Now spawn with a fast 15ms tick to verify the idle timer closes a `pause` burst only once `clock` crosses `pause_ms`.
    let clock_for_tick = Arc::clone(&fake_now);
    fake_now.store(2_000, Ordering::SeqCst);
    let tick_worker = vault
        .spawn_l2_worker(Duration::from_millis(15), Arc::new(move || clock_for_tick.load(Ordering::SeqCst)))
        .unwrap();

    append_step(&vault, 3, 2_000, "n_live00000001", "insert", 5, 0, "tail!", None);
    fake_now.store(5_999, Ordering::SeqCst); // 3999 ms gap: must stay open across ticks
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(vault.l2_bursts(&doc_id, None, None).unwrap().len(), 1, "open tail must stay unpersisted at 3999 ms");

    fake_now.store(6_001, Ordering::SeqCst); // 4001 ms gap: next tick closes as `pause`
    let deadline2 = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let bursts = vault.l2_bursts(&doc_id, None, None).unwrap();
        if bursts.len() == 2 {
            assert_eq!(bursts[1].close_reason, "pause");
            assert_eq!((bursts[1].tx_first, bursts[1].tx_last), (3, 3));
            assert_eq!(bursts[1].t_end_ms, 2_000);
            break;
        }
        assert!(std::time::Instant::now() < deadline2, "L2 worker tick did not close paused burst");
        std::thread::sleep(Duration::from_millis(10));
    }

    tick_worker.shutdown();
}

#[test]
fn l2_has_zero_network_or_llm_dependency_surface() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo_toml = std::fs::read_to_string(manifest_dir.join("Cargo.toml")).unwrap();
    let cargo_lock = std::fs::read_to_string(manifest_dir.join("Cargo.lock")).unwrap();

    // 1. Dependency surface, scoped to what Layer 2 can reach.
    //
    //    Phase 3 added ONE optional HTTP client for the Settings/model transport (`net/http.rs`), so the Phase 2
    //    crate-wide claim "no HTTP crate anywhere in Cargo.toml" is no longer the right one. What must still hold,
    //    and is asserted here, is strictly stronger for Layer 2 and for the test build:
    //    (a) the client is OPTIONAL and reachable only through `desktop` (via `net`): `default = []`, `net` names
    //        nothing but the client, no other feature names it, `desktop` pulls in `net`. So the default
    //        `cargo test` build still compiles no HTTP client — the same mechanism that keeps `keyring` out of test
    //        binaries (guardrail G2).
    //    (b) every OTHER HTTP client and every LLM SDK stays out of the manifest and out of `stet`'s Cargo.lock
    //        stanza: one client, exactly one. (Cargo.lock lists target-specific transitive entries of optional
    //        `tauri` for other OSes, so we inspect `stet`'s own resolved package stanza plus the entire Cargo.toml.)
    //    (c) tokio stays `default-features = false` with `sync` only (no `net`, no `rt`, no `process`).
    //    (d) No file outside `net/http.rs` may name the client or the standard library's socket module, and nothing
    //        outside `commands/`, `net/` and (since slice B1) the Layer 3 worker `workers/l3.rs` + its tests may name
    //        `crate::net` at all — so no Layer 2 module (or anything it imports) can reach the transport even
    //        indirectly. Checked in step 3 below over every `.rs` file in `src/`; what `workers/l3.rs` may name is
    //        pinned narrowly by `workers::l3::l3_names_the_complete_door_and_never_the_wire`.
    let stet_stanza = cargo_lock
        .split("[[package]]")
        .find(|block| block.contains("name = \"stet\""))
        .expect("stet package stanza in Cargo.lock");

    let http_client = concat!("ur", "eq");
    let client_line = cargo_toml
        .lines()
        .find(|l| l.trim_start().starts_with(&format!("{http_client} = ")))
        .unwrap_or_else(|| panic!("Cargo.toml must declare the one HTTP client ({http_client})"));
    assert!(client_line.contains("optional = true"), "the client must be optional: {client_line}");
    assert!(client_line.contains("default-features = false"), "the client must not bring default features: {client_line}");

    let forbidden_crates = [
        concat!("req", "west"),
        concat!("hy", "per"),
        concat!("isah", "c"),
        concat!("atto", "httpc"),
        concat!("min", "req"),
        concat!("open", "ai"),
        concat!("anthro", "pic"),
        concat!("oll", "ama"),
    ];
    for c in forbidden_crates {
        assert!(!cargo_toml.contains(c), "Cargo.toml must not depend on {c}");
        assert!(!stet_stanza.contains(c), "stet package in Cargo.lock must not depend on {c}");
    }
    // The one client appears in the stanza only as the optional dependency declared above (its transitive
    // entries live in their own stanzas, not `stet`'s).
    assert_eq!(stet_stanza.matches(http_client).count(), 1, "{stet_stanza}");

    let features = cargo_toml.split("[features]").nth(1).expect("[features] section in Cargo.toml");
    let feature_line = |name: &str| {
        features
            .lines()
            .find(|l| l.trim_start().starts_with(&format!("{name} = ")))
            .unwrap_or_else(|| panic!("feature {name} must exist in Cargo.toml"))
    };
    assert_eq!(feature_line("default").trim(), "default = []", "nothing is on by default");
    assert!(feature_line("net").contains(&format!("\"dep:{http_client}\"")), "the net feature is the client");
    assert!(feature_line("desktop").contains("\"net\""), "desktop pulls in net");
    assert!(feature_line("keychain").contains("keyring") && !feature_line("keychain").contains("net"), "keychain alone brings no network");
    let names_client: Vec<&str> = features.lines().filter(|l| l.contains(&format!("dep:{http_client}"))).collect();
    assert_eq!(names_client, [feature_line("net")], "only the net feature may name the HTTP client");

    // `tokio` in Cargo.toml must remain `default-features = false` with `sync` only (no `net`, no `rt`, no `process`).
    let tokio_line = cargo_toml
        .lines()
        .find(|l| l.trim_start().starts_with("tokio"))
        .expect("tokio line in Cargo.toml");
    assert!(tokio_line.contains("default-features = false"), "{tokio_line}");
    assert!(tokio_line.contains("features = [\"sync\"]"), "{tokio_line}");

    // 2. Strict import allowlist + forbidden token scan on the Layer 2 modules (`core/burst.rs`, `store/bursts.rs`, `workers/l2.rs`):
    //    every `use` path must come from std (non-net/non-process), serde, rusqlite, or internal core/store modules.
    let allowed_use_prefixes = [
        "use std::path::",
        "use std::sync::",
        "use std::thread::",
        "use std::time::",
        "use serde::",
        "use rusqlite::",
        "use super::",
        "use crate::core::burst::",
        "use crate::store::",
    ];
    let l2_files = [
        ("core/burst.rs", manifest_dir.join("src/core/burst.rs")),
        ("store/bursts.rs", manifest_dir.join("src/store/bursts.rs")),
        ("workers/l2.rs", manifest_dir.join("src/workers/l2.rs")),
    ];
    let forbidden_source_tokens = [
        concat!("std::", "net"),
        concat!("Tcp", "Stream"),
        concat!("Udp", "Socket"),
        concat!("req", "west"),
        concat!("ur", "eq"),
        concat!("http", "://"),
        concat!("https", "://"),
        concat!("Command::", "new"),
        concat!("std::process::", "Command"),
    ];
    for (label, path) in &l2_files {
        let src = std::fs::read_to_string(path).unwrap();
        for line in src.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("use ") {
                assert!(
                    allowed_use_prefixes.iter().any(|p| trimmed.starts_with(p)),
                    "{label} imports outside the L2 allowlist: {trimmed}"
                );
            }
        }
        for tok in forbidden_source_tokens {
            assert!(!src.contains(tok), "{label} contains forbidden network/process token {tok}");
        }
    }

    let burst_src = std::fs::read_to_string(manifest_dir.join("src/core/burst.rs")).unwrap();
    let hidden_clock = [concat!("System", "Time"), concat!("Instant::", "now")];
    for tok in hidden_clock {
        assert!(!burst_src.contains(tok), "core/burst.rs must be pure and clock-free (found {tok})");
    }

    // 3. The network surface is reachable from exactly one file, and Layer 2 cannot reach it even indirectly.
    //    Mirrors the G2 scan in `keychain_tests.rs`:
    //    - only `net/http.rs` may name the HTTP client, the standard library's socket module, or a TCP/UDP socket type;
    //    - only `commands/` (the desktop runtime) and `net/` itself may name `crate::net`;
    //    - `lib.rs` declares the module and nothing else in `src/` declares or re-exports it.
    let mut all_files = Vec::new();
    rs_files_under(&manifest_dir.join("src"), &mut all_files);
    assert!(all_files.len() > 10, "scan found too few files: {all_files:?}");
    let network_tokens = [
        concat!("std::", "net"),
        concat!("Tcp", "Stream"),
        concat!("Udp", "Socket"),
        http_client,
        concat!("req", "west"),
    ];
    let mut saw_http_rs = false;
    for f in &all_files {
        let rel = f.strip_prefix(manifest_dir.join("src")).unwrap().to_string_lossy().replace('\\', "/");
        let text = std::fs::read_to_string(f).unwrap();
        let is_transport = rel == "net/http.rs";
        saw_http_rs |= is_transport;
        for tok in network_tokens {
            if is_transport {
                continue;
            }
            assert!(!text.contains(tok), "{rel}: network token {tok} outside net/http.rs");
        }
        // Phase 3 slice B1: the Layer 3 worker is the one other place that calls a model, through `net::complete`
        // and an injected `Transport`. What it may NOT name is pinned separately by
        // `workers::l3::l3_names_the_complete_door_and_never_the_wire`; the network tokens above still apply to it.
        // Phase 4 slice A: the proposal worker is the second place that calls a model, through `net::complete` and an
        // injected `Transport`. What it may NOT name is pinned separately by
        // `workers::propose::propose_names_the_complete_door_and_never_the_wire`.
        // Phase 4 slice B: the margin agent's runner is the third, through the same door; pinned by
        // `workers::agent::agent_names_the_complete_door_and_never_the_wire`.
        let may_name_net =
            rel.starts_with("commands/")
                || rel.starts_with("net/")
                || rel == "workers/l3.rs"
                || rel == "workers/l3_tests.rs"
                || rel == "workers/propose.rs"
                || rel == "workers/propose_tests.rs"
                || rel == "workers/agent.rs"
                || rel == "workers/agent_tests.rs";
        if !may_name_net {
            // Doc comments may *mention* `net::complete`; code may not reach it. Only code lines are checked.
            // Needles are assembled with `concat!` so this scanner does not trip over its own source.
            let code = text.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
            let needles = [
                concat!("crate::", "net"),
                concat!("net::", "complete"),
                concat!("net::", "catalog"),
                concat!("net::", "test_connection"),
            ];
            for needle in needles {
                assert!(!code.contains(needle), "{rel}: reaches the network module ({needle}); only commands/ may");
            }
            // Including through a grouped import (`use crate::{core, net};`).
            for line in code.lines().filter(|l| l.trim_start().starts_with("use crate")) {
                let segments: Vec<&str> = line.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|s| !s.is_empty()).collect();
                assert!(!segments.contains(&"net"), "{rel}: {line}");
            }
        }
        if rel != "lib.rs" {
            assert!(!text.contains(concat!("mod ", "net;")), "{rel}: only lib.rs declares the net module");
        }
    }
    assert!(saw_http_rs, "net/http.rs must exist");
    // And the Layer 2 files specifically name neither the module nor its types (belt and braces over step 2).
    for (label, path) in &l2_files {
        let src = std::fs::read_to_string(path).unwrap();
        let needles = [concat!("crate::", "net"), "Transport", "HttpRequest", "HttpResponse"];
        for needle in needles {
            assert!(!src.contains(needle), "{label}: names {needle}");
        }
    }
}

/// Every `.rs` file under `dir`, recursively.
fn rs_files_under(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let p = entry.unwrap().path();
        if p.is_dir() {
            rs_files_under(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
}
