//! SQLite persistence. Encrypted at rest (SQLCipher); one writer thread; JS owns the live Automerge doc.

pub mod agent;
pub mod batch;
pub mod bursts;
pub mod changes;
pub mod events;
pub mod ghost;
pub mod lineage;
pub mod migrate;
pub mod model_configs;
pub mod open;
pub mod policy;
pub mod proposals;
pub mod queue;
pub mod taste;
pub mod text;
pub mod tools;
pub mod vault;
pub mod wire;

// Included, not `mod tests`, so the tests are addressable as `store::<name>`.
#[cfg(test)]
include!("tests.rs");

pub use open::{open, open_memory, open_reader, Key, PragmaState};
pub use queue::{DurableAck, PostCommitHook, WriteHandle, WriteJob, WriteQueue};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("migration: {0}")]
    Migration(#[from] rusqlite_migration::Error),
    #[error("database key rejected: wrong key, or the file is not a SQLCipher database")]
    BadKey,
    #[error("SQLCipher is not linked into this build (PRAGMA cipher_version is empty)")]
    NotSqlcipher,
    #[error("PRAGMA {pragma} = {expected} was not honoured (got {got})")]
    Pragma { pragma: &'static str, expected: &'static str, got: String },
    #[error("key must be exactly 32 bytes")]
    KeyLength,
    #[error("write queue is closed")]
    QueueClosed,
    /// A write referred to a row that does not exist (e.g. ending a node that was never born).
    #[error("integrity: {0}")]
    Integrity(String),
    /// A taste-profile request the profile's own rules refuse (a trait of another scope, a full cap, empty text).
    #[error("{0}")]
    Taste(#[from] crate::core::taste::TasteError),
    /// A margin request the proposal rules refuse (stale, already resolved, not human-authored, malformed).
    #[error("{0}")]
    Proposal(#[from] crate::core::proposals::ProposalError),
}

pub type Result<T> = std::result::Result<T, StoreError>;
