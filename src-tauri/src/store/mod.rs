//! SQLite persistence. Encrypted at rest (SQLCipher); one writer thread; JS owns the live Automerge doc.

pub mod changes;
pub mod events;
pub mod migrate;
pub mod open;
pub mod queue;

// Included, not `mod tests`, so the tests are addressable as `store::<name>`.
#[cfg(test)]
include!("tests.rs");

pub use open::{open, open_memory, Key, PragmaState};
pub use queue::{DurableAck, WriteJob, WriteQueue};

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
}

pub type Result<T> = std::result::Result<T, StoreError>;
