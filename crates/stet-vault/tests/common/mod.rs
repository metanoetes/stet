//! Shared fixture helpers for the integration tests (not a test crate itself).
//!
//! The migration tests simulate a live older vault by creating a current vault and stripping the
//! objects the newer versions added. For v6 that includes the facet columns: a real v5 file does not
//! have `posts.role` or `post_edges.anchor_node_id`, and the migration's `ALTER TABLE ... ADD
//! COLUMN` must be exercised against that shape. For v7 it is the FTS5 index: a real v6 file has
//! no `post_nodes_fts`, and the migration must build it from the projection rows already there.

#![allow(dead_code)]

pub mod retrieval;

use rusqlite::Connection;

/// Remove every v7 object from a vault created by this build: the FTS5 search index (dropping
/// the virtual table removes its shadow tables). Rows of `post_nodes` are kept.
pub fn strip_v7(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch("DROP TABLE post_nodes_fts;")
}

/// Remove every v6 **and v7** object from a vault created by this build, leaving the v5 shape
/// behind: the search index, the facet columns, the v6 indexes, and the `scaffold_runs` ledger.
/// Rows are kept. The caller sets `PRAGMA user_version` afterwards (to `5`, or lower after
/// dropping older objects too).
pub fn strip_v6(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "DROP TABLE post_nodes_fts; \
         DROP INDEX posts_source_ref; \
         DROP INDEX posts_canonical_key; \
         DROP INDEX post_edges_type_source_status; \
         DROP INDEX post_edges_type_target_status; \
         DROP INDEX post_edges_active_dedupe; \
         DROP INDEX post_edges_alias_of_unique; \
         DROP TABLE scaffold_runs; \
         ALTER TABLE posts DROP COLUMN role; \
         ALTER TABLE posts DROP COLUMN canonical_key; \
         ALTER TABLE posts DROP COLUMN data_json; \
         ALTER TABLE posts DROP COLUMN source_ref; \
         ALTER TABLE posts DROP COLUMN source_meta_json; \
         ALTER TABLE post_edges DROP COLUMN anchor_node_id; \
         ALTER TABLE post_edges DROP COLUMN data_json;",
    )
}

/// The `user_version` the v5 schema carried.
pub const V5: i64 = 5;

/// The `user_version` the v6 schema carried.
pub const V6: i64 = 6;
