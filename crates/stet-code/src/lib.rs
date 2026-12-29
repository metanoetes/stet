//! `stet-code` — Plane 3 Disposable Code Intelligence Engine.
//!
//! Physically and architecturally isolated from `stet-vault` (Plane 1 personal thought-field and
//! Plane 2 project memory):
//! - Zero SQLCipher, zero BIP-340 signing, zero `stet-vault` dependency, zero JVM dependency.
//! - Stores disposable per-worktree WAL SQLite DBs under `~/.stet/code/<worktree_hash>.db`
//!   tracked by `~/.stet/code/registry.db` with D3 automated pruning.
//! - Native `tree-sitter` C extractors (Rust, Python, TS/TSX, JS/JSX, Go, C, C++, Java) plus a
//!   pure-Rust S-expression extractor for Clojure and Lisp dialects.
//! - Supports optional Phase 3 semantic `code_vec` embeddings (`sqlite-vec`) and SCIP
//!   compiler-exact call-graph imports.

pub mod daemon;
pub mod embed;
pub mod extract;
pub mod query;
pub mod registry;
pub mod schema;
pub mod scip;
pub mod sync;

use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, thiserror::Error)]
pub enum CodeError {
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("worktree not indexed: {0}")]
    NotIndexed(String),
    #[error("embedding error: {0}")]
    Embed(String),
    #[error("SCIP error: {0}")]
    Scip(String),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
