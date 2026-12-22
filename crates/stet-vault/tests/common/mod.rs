//! Shared fixture helpers for the integration tests (not a test crate itself).
//!
//! The migration tests simulate a live older vault by creating a current vault and stripping the
//! objects the newer versions added. For v6 that includes the facet columns: a real v5 file does not
//! have `posts.role` or `post_edges.anchor_node_id`, and the migration's `ALTER TABLE ... ADD
//! COLUMN` must be exercised against that shape.

#![allow(dead_code)]

use rusqlite::Connection;

/// Remove every v6 object from a vault created by this build, leaving the v5 shape behind:
/// the facet columns, the v6 indexes, and the `scaffold_runs` ledger. Rows are kept. The caller
/// sets `PRAGMA user_version` afterwards (to `5`, or lower after dropping older objects too).
pub fn strip_v6(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "DROP INDEX posts_source_ref; \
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
