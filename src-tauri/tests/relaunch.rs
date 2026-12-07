//! S5 headless durability & relaunch proof (Guardrails G2 & G3).
//!
//! Runs under plain `cargo test` with NO `desktop` feature, NO webview, and NO OS keychain:
//! 1. Opens a file-backed SQLCipher `Vault` at a temp path with an injected 32-byte `Key` and an in-memory `KeyStore`.
//! 2. Appends one Automerge change and one derived Layer 1 batch (1 node birth + 1 `l1_events` row) THROUGH the
//!    `WriteQueue`, awaiting each `DurableAck` (`synchronous=FULL` commit).
//! 3. Drops the `Vault` completely (stopping the writer thread and closing all connections).
//! 4. Reopens a fresh `Vault` at the same path with the same `Key` and `KeyStore`, and proves:
//!    - identity (`human_pubkey`, `agent_pubkey`) and `default_doc_id` survive;
//!    - `load_doc` returns the exact change bytes;
//!    - the `l1_events` row and `nodes` row survive on disk with `born_tx == tx_id`;
//!    - `commit_seq` continues monotonically from 2 -> 3 across the relaunch (and does not skip on a rolled-back job);
//!    - reopening with a different `Key` fails closed as `undecryptable`.

use std::collections::HashMap;
use std::sync::Mutex;

use stet_lib::keychain::{KeyStore, KeychainError};
use stet_lib::store::vault::Vault;
use stet_lib::store::wire::{
    hex_encode, ApiError, ChangeMetaIn, EventsBatchIn, L1RowIn, NodeBirthIn, NodeEndIn,
};
use stet_lib::store::{open_reader, Key, StoreError};

#[derive(Default)]
struct MemoryKeyStore(Mutex<HashMap<String, Vec<u8>>>);

impl KeyStore for MemoryKeyStore {
    fn load_kek(&self, reference: &str) -> Result<Option<Vec<u8>>, KeychainError> {
        Ok(self.0.lock().unwrap().get(reference).cloned())
    }

    fn store_kek(&self, reference: &str, kek: &[u8]) -> Result<(), KeychainError> {
        self.0.lock().unwrap().insert(reference.to_string(), kek.to_vec());
        Ok(())
    }

    fn delete_kek(&self, reference: &str) -> Result<bool, KeychainError> {
        Ok(self.0.lock().unwrap().remove(reference).is_some())
    }
}

#[test]
fn relaunch_persists_change_l1_row_and_commit_seq_continuity() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("stet.db");
    let raw_key = [0x42u8; 32];
    let ks = MemoryKeyStore::default();

    let change_1_bytes = b"automerge-change-1-raw-bytes".to_vec();
    let change_1_hash = "aa".repeat(32);
    let change_2_bytes = b"automerge-change-2-raw-bytes".to_vec();
    let change_2_hash = "bb".repeat(32);
    let node_id = "n_abcdefgh2345".to_string();

    let (first_doc_id, first_human_hex, first_agent_hex) = {
        let vault = Vault::open(&db_path, Key::from_bytes(raw_key), &ks, 1_000, [0x11; 16]).unwrap();
        let doc_id = vault.default_doc_id().to_string();
        let human_hex = hex_encode(&vault.identity().human_pubkey);
        let agent_hex = hex_encode(&vault.identity().agent_pubkey);

        let ack_change = vault
            .append_change(
                ChangeMetaIn {
                    doc_id: doc_id.clone(),
                    hash: change_1_hash.clone(),
                    actor: "77".repeat(16),
                    seq: 1,
                    author: Some(human_hex.clone()),
                    am_time_s: 1_700_000_000,
                    deps: vec![],
                    ingested_ms: 1_001,
                    heads: vec![],
                texts: vec![],
                },
                change_1_bytes.clone(),
            )
            .unwrap()
            .blocking_recv()
            .unwrap()
            .unwrap();
        assert_eq!(ack_change.commit_seq(), 1);

        let ack_events = vault
            .append_events(EventsBatchIn {
                doc_id: doc_id.clone(),
                rows: vec![L1RowIn {
                    kind: "change".to_string(),
                    change_hash: change_1_hash.clone(),
                    ord: 0,
                    t_ms: 1_001,
                    actor_pubkey: human_hex.clone(),
                    node_id: node_id.clone(),
                    op_type: "insert".to_string(),
                    chars_ins: 11,
                    chars_del: 0,
                    inserted: "hello world".to_string(),
                    deleted: String::new(),
                }],
                births: vec![NodeBirthIn {
                    node_id: node_id.clone(),
                    born_kind: "init".to_string(),
                    parent_id: None,
                    born_row: Some(0),
                }],
                ends: vec![],
            })
            .unwrap()
            .blocking_recv()
            .unwrap()
            .unwrap();
        assert_eq!(ack_events.commit_seq(), 2);

        (doc_id, human_hex, agent_hex)
        // `vault` drops here: writer thread drains, joins, and closes its connection.
    };

    // Wrong key must be rejected as `undecryptable` and never return rows.
    let wrong_err = Vault::open(&db_path, Key::from_bytes([0x99; 32]), &ks, 2_000, [0x22; 16])
        .err()
        .expect("wrong key must fail");
    assert_eq!(ApiError::from_vault_open(&wrong_err).code, "undecryptable");

    // Reopen with the same key (passing a different `fresh_doc` proves the stored doc_id is recovered).
    let reopened = Vault::open(&db_path, Key::from_bytes(raw_key), &ks, 2_000, [0x22; 16]).unwrap();
    assert_eq!(reopened.default_doc_id(), first_doc_id);
    assert_eq!(hex_encode(&reopened.identity().human_pubkey), first_human_hex);
    assert_eq!(hex_encode(&reopened.identity().agent_pubkey), first_agent_hex);

    let loaded = reopened.load_doc(&first_doc_id).unwrap();
    assert_eq!(loaded.snapshot, None);
    assert_eq!(loaded.changes, vec![change_1_bytes]);

    // Verify the L1 row and node birth survived on disk with exact FK/born_tx linkage.
    let reader = open_reader(&db_path, &Key::from_bytes(raw_key)).unwrap();
    let (tx_id, got_node, got_op, got_ins, got_chars): (i64, String, String, String, i64) = reader
        .query_row(
            "SELECT tx_id, node_id, op_type, inserted, chars_ins FROM l1_events WHERE doc_id = ?1",
            [&first_doc_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(got_node, node_id);
    assert_eq!(got_op, "insert");
    assert_eq!(got_ins, "hello world");
    assert_eq!(got_chars, 11);

    let (born_kind, born_tx, end_kind): (String, i64, Option<String>) = reader
        .query_row(
            "SELECT born_kind, born_tx, end_kind FROM nodes WHERE node_id = ?1",
            [&node_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(born_kind, "init");
    assert_eq!(born_tx, tx_id);
    assert_eq!(end_kind, None);
    drop(reader);

    // `commit_seq` continuity across relaunch: next commit must be 3, not 1.
    let ack_after_relaunch = reopened
        .append_change(
            ChangeMetaIn {
                doc_id: first_doc_id.clone(),
                hash: change_2_hash.clone(),
                actor: "77".repeat(16),
                seq: 2,
                author: Some(first_human_hex),
                am_time_s: 1_700_000_001,
                deps: vec![change_1_hash],
                ingested_ms: 2_001,
                heads: vec![],
                texts: vec![],
                },
            change_2_bytes.clone(),
        )
        .unwrap()
        .blocking_recv()
        .unwrap()
        .unwrap();
    assert_eq!(ack_after_relaunch.commit_seq(), 3);

    // A rolled-back job (ending a node that was never born) must NOT advance commit_seq.
    let bad_batch = reopened
        .append_events(EventsBatchIn {
            doc_id: first_doc_id.clone(),
            rows: vec![],
            births: vec![],
            ends: vec![NodeEndIn {
                node_id: "n_neverborn234".to_string(),
                end_kind: "deleted".to_string(),
                merged_into: None,
                end_row: None,
            }],
        })
        .unwrap()
        .blocking_recv()
        .unwrap();
    assert!(matches!(bad_batch, Err(StoreError::Integrity(_))));

    // Re-delivering change 2 is idempotent and commits as seq 4 (no gap from the failed job).
    let ack_four = reopened
        .append_change(
            ChangeMetaIn {
                doc_id: first_doc_id.clone(),
                hash: change_2_hash,
                actor: "77".repeat(16),
                seq: 2,
                author: None,
                am_time_s: 1_700_000_001,
                deps: vec![],
                ingested_ms: 2_002,
                heads: vec![],
                texts: vec![],
                },
            change_2_bytes.clone(),
        )
        .unwrap()
        .blocking_recv()
        .unwrap()
        .unwrap();
    assert_eq!(ack_four.commit_seq(), 4);
    assert_eq!(reopened.load_doc(&first_doc_id).unwrap().changes.len(), 2);
}
