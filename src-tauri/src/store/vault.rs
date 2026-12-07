//! The vault: one encrypted database, one writer thread, one identity, and the operations the webview needs.
//!
//! This is the headless persistence core. `commands/` wraps it in `#[tauri::command]`s and nothing else, so everything
//! an ack or a burst query means can be proven headlessly (`tests/relaunch.rs`, `workers::l2`).
//!
//! - Writes go through the S1 `WriteQueue`: the returned receiver resolves with a `DurableAck` only after the
//!   transaction COMMITTED under `synchronous=FULL`. There is no other way to obtain one (`DurableAck`'s field is
//!   private to `queue.rs`).
//! - Reads (`load_doc`, `l2_bursts`, and the Layer 2 worker's `l1_events` reader) use separate `query_only`
//!   connections, so reads never queue behind (or block) the writer.
//! - The `Key` is injected. This module never reads a keychain; `commands/` builds the key (guardrail G2).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use super::model_configs::{self, ModelConfigRecord};
use super::wire::{BurstDto, ChangeMetaIn, EventsBatchIn, ModelConfigIn, ValidBatch, WireError};
use super::{batch, bursts, changes, open, open_reader, DurableAck, Key, PostCommitHook, StoreError, WriteHandle, WriteQueue};
use crate::core::burst::{structural_reason, BurstConfig, EventKind, L1Event, OpType};
use crate::core::doc_id_from_bytes;
use crate::core::identity::{ensure_identity, export_mnemonic, Identity, IdentityError};
use crate::keychain::KeyStore;
use crate::workers::l2::{self, ClockFn, L2Worker};

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Identity(#[from] IdentityError),
}

/// What `load_doc` returns: the latest snapshot (none until compaction exists) and the changes after it, in ingest
/// order. Replaying them into an empty Automerge doc reproduces the document.
#[derive(Debug, PartialEq, Eq)]
pub struct LoadedDoc {
    pub snapshot: Option<Vec<u8>>,
    pub changes: Vec<Vec<u8>>,
}

pub type AckRx = oneshot::Receiver<Result<DurableAck, StoreError>>;

/// What a background worker needs to read and write this vault without owning it: where the database is, a copy of
/// the (zeroize-on-drop) key for its own `query_only` readers, and a handle onto the single writer. It names no
/// network type, so `store/` stays free of `crate::net`; the Layer 3 worker brings its own transport.
pub struct StoreAccess {
    pub path: PathBuf,
    pub key: Key,
    pub writer: WriteHandle,
}

pub struct Vault {
    queue: WriteQueue,
    path: PathBuf,
    key: Key,
    identity: Identity,
    default_doc_id: String,
    l2_config: BurstConfig,
    l2_wake: Mutex<Option<PostCommitHook>>,
}

impl Vault {
    /// Open (creating if absent) the database at `path` with `key`, make sure the identity exists, and start the writer.
    ///
    /// `fresh_doc` is 16 random bytes the CALLER supplies (this crate's `core` takes no rng): used only when the
    /// database has no document yet, and not stored until that document's first change is appended.
    pub fn open(path: &Path, key: Key, ks: &dyn KeyStore, now_ms: i64, fresh_doc: [u8; 16]) -> Result<Vault, VaultError> {
        Self::open_with_l2_config(path, key, ks, now_ms, fresh_doc, BurstConfig::default())
    }

    pub fn open_with_l2_config(
        path: &Path,
        key: Key,
        ks: &dyn KeyStore,
        now_ms: i64,
        fresh_doc: [u8; 16],
        l2_config: BurstConfig,
    ) -> Result<Vault, VaultError> {
        let mut conn = open(path, &key)?;
        // Writes the seed rows on first run, so it must precede the writer thread (S2 note).
        let identity = ensure_identity(&mut conn, ks, now_ms)?;
        let default_doc_id = latest_doc(&conn)?.unwrap_or_else(|| doc_id_from_bytes(fresh_doc));
        Ok(Vault {
            queue: WriteQueue::spawn(conn),
            path: path.to_path_buf(),
            key,
            identity,
            default_doc_id,
            l2_config,
            l2_wake: Mutex::new(None),
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn default_doc_id(&self) -> &str {
        &self.default_doc_id
    }

    pub fn l2_config(&self) -> &BurstConfig {
        &self.l2_config
    }

    /// Spawn the background Layer 2 worker thread over a `query_only` reader and wire its wake hook so any
    /// structural event committed through `append_events` triggers an immediate pass after `COMMIT`.
    pub fn spawn_l2_worker(&self, tick_interval: Duration, clock: ClockFn) -> Result<L2Worker, StoreError> {
        let writer = self.queue.handle()?;
        let worker = L2Worker::spawn(
            self.path.clone(),
            self.key.duplicate(),
            writer,
            self.l2_config.clone(),
            tick_interval,
            clock,
        );
        *self.l2_wake.lock().unwrap() = Some(worker.wake_hook());
        Ok(worker)
    }

    /// Everything a background worker (Layer 3) needs to open readers and enqueue writes. Starts nothing.
    pub fn store_access(&self) -> Result<StoreAccess, StoreError> {
        Ok(StoreAccess { path: self.path.clone(), key: self.key.duplicate(), writer: self.queue.handle()? })
    }

    /// Run one synchronous, deterministic Layer 2 pass at `now_ms` (reads via `open_reader`, writes closed bursts only).
    pub fn run_l2_pass(&self, now_ms: i64) -> Result<usize, StoreError> {
        let writer = self.queue.handle()?;
        l2::run_pass(&self.path, &self.key, &writer, &self.l2_config, now_ms)
    }

    /// Queue one Automerge change. Idempotent on its hash. The receiver resolves only after COMMIT.
    pub fn append_change(&self, meta: ChangeMetaIn, bytes: Vec<u8>) -> Result<AckRx, WireError> {
        let change = meta.into_new_change(bytes)?;
        Ok(self.queue.enqueue(Box::new(move |tx| {
            changes::ensure_doc(tx, &change.doc_id, change.ingested_ms)?;
            changes::append(tx, &change)?;
            Ok(())
        })))
    }

    /// Queue one change's derived Layer 1 rows and node births/ends, atomically.
    /// If the batch carries a structural boundary (`enter`, `paste`, `big_delete`, `ai_resolution`), the L2 worker
    /// (when running) is woken immediately after `COMMIT`.
    pub fn append_events(&self, batch_in: EventsBatchIn) -> Result<AckRx, WireError> {
        let b = batch_in.validate()?;
        let post_commit = if batch_has_structural_event(&b, &self.l2_config) {
            self.l2_wake.lock().unwrap().clone()
        } else {
            None
        };
        Ok(self.queue.enqueue_with_post_commit(Box::new(move |tx| batch::append_batch(tx, &b)), post_commit))
    }

    /// Everything stored for `doc_id`, read through a separate read-only connection.
    pub fn load_doc(&self, doc_id: &str) -> Result<LoadedDoc, StoreError> {
        let conn = open_reader(&self.path, &self.key)?;
        let snap: Option<(i64, Vec<u8>)> = conn
            .query_row(
                "SELECT covers_ord, bytes FROM am_snapshots WHERE doc_id = ?1 ORDER BY covers_ord DESC LIMIT 1",
                [doc_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let after = snap.as_ref().map_or(0, |s| s.0);
        let changes = changes::load_since(&conn, doc_id, after)?.into_iter().map(|c| c.bytes).collect();
        Ok(LoadedDoc { snapshot: snap.map(|s| s.1), changes })
    }

    /// Persisted Layer 2 bursts for `doc_id` overlapping `[from_tx, to_tx]`, read through a `query_only` connection.
    pub fn l2_bursts(
        &self,
        doc_id: &str,
        from_tx: Option<i64>,
        to_tx: Option<i64>,
    ) -> Result<Vec<BurstDto>, StoreError> {
        let conn = open_reader(&self.path, &self.key)?;
        let rows = bursts::query_bursts(&conn, doc_id, from_tx, to_tx)?;
        Ok(rows.into_iter().map(BurstDto::from).collect())
    }

    /// Both model slots (`background`, then `agent`), read through a `query_only` connection. Phase 3: no key is
    /// read here; the command layer asks the keychain for `key_present`.
    pub fn model_configs(&self) -> Result<Vec<ModelConfigRecord>, StoreError> {
        let conn = open_reader(&self.path, &self.key)?;
        model_configs::load_all(&conn)
    }

    /// Queue an upsert of one model slot after validating it at the boundary. The receiver resolves only after
    /// COMMIT, like every other write.
    pub fn set_model_config(&self, cfg: ModelConfigIn) -> Result<AckRx, WireError> {
        let rec = cfg.into_record()?;
        Ok(self.queue.enqueue(Box::new(move |tx| model_configs::upsert(tx, &rec))))
    }

    /// The BIP-39 recovery phrase of this vault's identity (guardrail G1: Settings-only, behind a confirm).
    /// Reads through a `query_only` connection, never logs, and hands the `Zeroizing<String>` straight back.
    pub fn export_mnemonic(&self, ks: &dyn KeyStore) -> Result<Zeroizing<String>, VaultError> {
        let conn = open_reader(&self.path, &self.key)?;
        Ok(export_mnemonic(&conn, ks)?)
    }
}

fn batch_has_structural_event(b: &ValidBatch, config: &BurstConfig) -> bool {
    b.rows.iter().any(|r| {
        let Some(op_type) = OpType::from_sql(&r.op_type) else {
            return false;
        };
        let probe = L1Event {
            tx_id: 0,
            kind: EventKind::Change,
            t_ms: r.t_ms,
            node_id: r.node_id.clone(),
            op_type,
            chars_ins: r.chars_ins,
            chars_del: r.chars_del,
            inserted: r.inserted.clone(),
        };
        structural_reason(&probe, config).is_some()
    })
}

/// The most recently created document, if any.
fn latest_doc(conn: &Connection) -> Result<Option<String>, StoreError> {
    Ok(conn
        .query_row("SELECT doc_id FROM docs ORDER BY created_ms DESC, rowid DESC LIMIT 1", [], |r| r.get(0))
        .optional()?)
}
