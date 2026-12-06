//! The vault: one encrypted database, one writer thread, one identity, and the three operations the webview needs.
//!
//! This is the whole non-Tauri half of S5. `commands/` wraps it in `#[tauri::command]`s and nothing else, so everything
//! an ack means can be proven headlessly (`tests/relaunch.rs`).
//!
//! - Writes go through the S1 `WriteQueue`: the returned receiver resolves with a `DurableAck` only after the
//!   transaction COMMITTED under `synchronous=FULL`. There is no other way to obtain one (`DurableAck`'s field is
//!   private to `queue.rs`).
//! - Reads use a separate read-only connection, so a long read never queues behind (or blocks) the writer.
//! - The `Key` is injected. This module never reads a keychain; `commands/` builds the key (guardrail G2).

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension};
use tokio::sync::oneshot;

use super::wire::{ChangeMetaIn, EventsBatchIn, WireError};
use super::{batch, changes, open, open_reader, DurableAck, Key, StoreError, WriteQueue};
use crate::core::doc_id_from_bytes;
use crate::core::identity::{ensure_identity, Identity, IdentityError};
use crate::keychain::KeyStore;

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

pub struct Vault {
    queue: WriteQueue,
    path: PathBuf,
    key: Key,
    identity: Identity,
    default_doc_id: String,
}

impl Vault {
    /// Open (creating if absent) the database at `path` with `key`, make sure the identity exists, and start the writer.
    ///
    /// `fresh_doc` is 16 random bytes the CALLER supplies (this crate's `core` takes no rng): used only when the
    /// database has no document yet, and not stored until that document's first change is appended.
    pub fn open(path: &Path, key: Key, ks: &dyn KeyStore, now_ms: i64, fresh_doc: [u8; 16]) -> Result<Vault, VaultError> {
        let mut conn = open(path, &key)?;
        // Writes the seed rows on first run, so it must precede the writer thread (S2 note).
        let identity = ensure_identity(&mut conn, ks, now_ms)?;
        let default_doc_id = latest_doc(&conn)?.unwrap_or_else(|| doc_id_from_bytes(fresh_doc));
        Ok(Vault { queue: WriteQueue::spawn(conn), path: path.to_path_buf(), key, identity, default_doc_id })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn default_doc_id(&self) -> &str {
        &self.default_doc_id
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
    pub fn append_events(&self, batch_in: EventsBatchIn) -> Result<AckRx, WireError> {
        let b = batch_in.validate()?;
        Ok(self.queue.enqueue(Box::new(move |tx| batch::append_batch(tx, &b))))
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
}

/// The most recently created document, if any.
fn latest_doc(conn: &Connection) -> Result<Option<String>, StoreError> {
    Ok(conn
        .query_row("SELECT doc_id FROM docs ORDER BY created_ms DESC, rowid DESC LIMIT 1", [], |r| r.get(0))
        .optional()?)
}
