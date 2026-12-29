//! Disposable plaintext SQLite WAL schemas for Plane 3 (`stet-code`):
//! - Per-worktree index DB (`~/.stet/code/<worktree_hash>.db`)
//! - Central worktree registry DB (`~/.stet/code/registry.db`)
//!
//! Zero SQLCipher, zero BIP-340 signing, zero `vault.db` coupling.

use std::sync::Once;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use crate::CodeError;

pub const CODE_SCHEMA_VERSION: i64 = 1;
pub const REGISTRY_SCHEMA_VERSION: i64 = 1;

static SQLITE_VEC_INIT: Once = Once::new();

/// Register `sqlite-vec` auto-extension once per process so `vec0` tables work in `stet-code`.
pub fn ensure_sqlite_vec() {
    SQLITE_VEC_INIT.call_once(|| unsafe {
        rusqlite::ffi::sqlite3_auto_extension(Some(std::mem::transmute::<
            *const (),
            unsafe extern "C" fn(
                *mut rusqlite::ffi::sqlite3,
                *mut *mut std::ffi::c_char,
                *const rusqlite::ffi::sqlite3_api_routines,
            ) -> std::os::raw::c_int,
        >(
            sqlite_vec::sqlite3_vec_init as *const ()
        )));
    });
}

pub const WORKTREE_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS code_meta (
  key   TEXT PRIMARY KEY CHECK (length(key) > 0),
  value TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS files (
  path         TEXT PRIMARY KEY CHECK (length(path) > 0),
  mtime_ns     INTEGER NOT NULL,
  size_bytes   INTEGER NOT NULL CHECK (size_bytes >= 0),
  content_hash TEXT NOT NULL CHECK (length(content_hash) = 64),
  lang         TEXT NOT NULL CHECK (length(lang) > 0),
  indexed_at   INTEGER NOT NULL CHECK (indexed_at >= 0)
) STRICT;

CREATE TABLE IF NOT EXISTS symbols (
  id              TEXT PRIMARY KEY CHECK (length(id) > 0),
  file_path       TEXT NOT NULL REFERENCES files(path) ON DELETE CASCADE,
  name            TEXT NOT NULL CHECK (length(name) > 0),
  qualified_name  TEXT NOT NULL CHECK (length(qualified_name) > 0),
  kind            TEXT NOT NULL CHECK (kind IN (
                    'fn','method','struct','enum','trait','impl','class',
                    'interface','type','const','module','macro','protocol','record'
                  )),
  parent_id       TEXT,
  start_line      INTEGER NOT NULL CHECK (start_line >= 1),
  end_line        INTEGER NOT NULL CHECK (end_line >= start_line),
  signature       TEXT NOT NULL,
  doc_comment     TEXT NOT NULL DEFAULT '',
  body_hash       TEXT NOT NULL CHECK (length(body_hash) = 64),
  source_backend  TEXT NOT NULL DEFAULT 'tree_sitter'
                    CHECK (source_backend IN ('tree_sitter','scip'))
) STRICT;
CREATE INDEX IF NOT EXISTS idx_symbols_name ON symbols(name, kind);
CREATE INDEX IF NOT EXISTS idx_symbols_qname ON symbols(qualified_name);
CREATE INDEX IF NOT EXISTS idx_symbols_file ON symbols(file_path, start_line);

CREATE TABLE IF NOT EXISTS refs (
  id                INTEGER PRIMARY KEY,
  file_path         TEXT NOT NULL REFERENCES files(path) ON DELETE CASCADE,
  source_symbol_id  TEXT REFERENCES symbols(id) ON DELETE CASCADE,
  target_name       TEXT NOT NULL CHECK (length(target_name) > 0),
  target_symbol_id  TEXT REFERENCES symbols(id) ON DELETE SET NULL,
  line              INTEGER NOT NULL CHECK (line >= 1),
  col               INTEGER NOT NULL CHECK (col >= 0),
  kind              TEXT NOT NULL CHECK (kind IN ('call','import','type_ref','impl','export')),
  confidence        TEXT NOT NULL DEFAULT 'name_match'
                      CHECK (confidence IN ('compiler_exact','scoped','name_match')),
  source_backend    TEXT NOT NULL DEFAULT 'tree_sitter'
                      CHECK (source_backend IN ('tree_sitter','scip'))
) STRICT;
CREATE INDEX IF NOT EXISTS idx_refs_target_name ON refs(target_name, kind);
CREATE INDEX IF NOT EXISTS idx_refs_target_id ON refs(target_symbol_id, kind);
CREATE INDEX IF NOT EXISTS idx_refs_source_id ON refs(source_symbol_id, kind);
CREATE INDEX IF NOT EXISTS idx_refs_file ON refs(file_path);

CREATE VIRTUAL TABLE IF NOT EXISTS code_fts USING fts5(
  symbol_id UNINDEXED,
  file_path,
  name_tokens,
  signature,
  doc_comment,
  body_snippet,
  tokenize = 'unicode61'
);

CREATE TABLE IF NOT EXISTS code_embed_meta (
  symbol_id  TEXT PRIMARY KEY REFERENCES symbols(id) ON DELETE CASCADE,
  model      TEXT NOT NULL CHECK (length(trim(model)) > 0),
  body_hash  TEXT NOT NULL CHECK (length(body_hash) = 64),
  updated_at INTEGER NOT NULL CHECK (updated_at >= 0)
) STRICT;
"#;

pub const REGISTRY_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS registry_meta (
  key   TEXT PRIMARY KEY CHECK (length(key) > 0),
  value TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS worktrees (
  worktree_hash    TEXT PRIMARY KEY CHECK (length(worktree_hash) = 64),
  canonical_root   TEXT NOT NULL UNIQUE CHECK (length(canonical_root) > 0),
  project_slug     TEXT NOT NULL DEFAULT '',
  git_head         TEXT NOT NULL DEFAULT '',
  db_path          TEXT NOT NULL CHECK (length(db_path) > 0),
  file_count       INTEGER NOT NULL DEFAULT 0 CHECK (file_count >= 0),
  symbol_count     INTEGER NOT NULL DEFAULT 0 CHECK (symbol_count >= 0),
  size_bytes       INTEGER NOT NULL DEFAULT 0 CHECK (size_bytes >= 0),
  last_synced_at   INTEGER NOT NULL DEFAULT 0 CHECK (last_synced_at >= 0),
  last_accessed_at INTEGER NOT NULL DEFAULT 0 CHECK (last_accessed_at >= 0)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_worktrees_accessed ON worktrees(last_accessed_at ASC);
"#;

/// Open a writable WAL SQLite connection for a per-worktree code DB, initializing schema.
pub fn open_worktree_rw(path: &std::path::Path) -> Result<Connection, CodeError> {
    ensure_sqlite_vec();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_millis(5_000))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;\n\
         PRAGMA synchronous = NORMAL;\n\
         PRAGMA foreign_keys = ON;\n\
         PRAGMA temp_store = MEMORY;\n\
         PRAGMA cache_size = -16384;",
    )?;
    conn.execute_batch(WORKTREE_DDL)?;
    conn.pragma_update(None, "user_version", CODE_SCHEMA_VERSION)?;
    Ok(conn)
}

/// Open a concurrent read-only WAL SQLite connection for a per-worktree code DB.
pub fn open_worktree_ro(path: &std::path::Path) -> Result<Connection, CodeError> {
    ensure_sqlite_vec();
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_millis(5_000))?;
    conn.execute_batch(
        "PRAGMA query_only = ON;\n\
         PRAGMA temp_store = MEMORY;\n\
         PRAGMA cache_size = -8192;",
    )?;
    Ok(conn)
}

/// Open the central `~/.stet/code/registry.db` writable WAL SQLite connection.
pub fn open_registry_rw(path: &std::path::Path) -> Result<Connection, CodeError> {
    ensure_sqlite_vec();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_millis(5_000))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;\n\
         PRAGMA synchronous = NORMAL;\n\
         PRAGMA foreign_keys = ON;",
    )?;
    conn.execute_batch(REGISTRY_DDL)?;
    conn.pragma_update(None, "user_version", REGISTRY_SCHEMA_VERSION)?;
    Ok(conn)
}

/// Lazily ensure `code_vec` (`sqlite-vec` `vec0`) exists with the requested dimension.
/// If an existing `code_vec` has a different dimension, drops and recreates it cleanly.
pub fn ensure_code_vec_table(conn: &Connection, dim: usize) -> Result<(), CodeError> {
    if !(1..=8192).contains(&dim) {
        return Err(CodeError::InvalidInput(format!(
            "invalid embedding dimension {dim} (expected 1..=8192)"
        )));
    }
    let existing_dim: Option<usize> = conn
        .query_row(
            "SELECT value FROM code_meta WHERE key = 'embedding_dim'",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .and_then(|s| s.parse::<usize>().ok());
    let table_exists = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'code_vec'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
        > 0;
    if table_exists && existing_dim == Some(dim) {
        return Ok(());
    }
    if table_exists {
        conn.execute_batch("DROP TABLE IF EXISTS code_vec; DELETE FROM code_embed_meta;")?;
    }
    conn.execute_batch(&format!(
        "CREATE VIRTUAL TABLE code_vec USING vec0(\
           symbol_id TEXT PRIMARY KEY, \
           embedding float[{dim}]\
         );"
    ))?;
    conn.execute(
        "INSERT INTO code_meta(key, value) VALUES ('embedding_dim', ?1) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![dim.to_string()],
    )?;
    Ok(())
}

/// Check if `code_vec` table exists (safe on read-only connections).
pub fn code_vec_exists(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE name = 'code_vec'",
        [],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0)
        > 0
}
