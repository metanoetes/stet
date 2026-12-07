use std::sync::LazyLock;

use rusqlite::Connection;
use rusqlite_migration::{Migrations, M};

use super::Result;

/// Append-only list; index + 1 is the `user_version` after that migration applies.
const SCRIPTS: &[&str] = &[
    include_str!("../../migrations/0001_init.sql"),
    include_str!("../../migrations/0002_commit_seq.sql"),
    include_str!("../../migrations/0003_model_configs.sql"),
    include_str!("../../migrations/0004_taste.sql"),
    include_str!("../../migrations/0005_agent.sql"),
    include_str!("../../migrations/0006_thread_dag.sql"),
    include_str!("../../migrations/0007_vault_only.sql"),
    include_str!("../../migrations/0008_node_text.sql"),
    include_str!("../../migrations/0009_node_attribution.sql"),
    include_str!("../../migrations/0010_tool_calls.sql"),
];

static MIGRATIONS: LazyLock<Migrations<'static>> =
    LazyLock::new(|| Migrations::new(SCRIPTS.iter().map(|s| M::up(s)).collect()));

/// Apply pending migrations; tracked in `PRAGMA user_version`. A second call is a no-op.
pub fn to_latest(conn: &mut Connection) -> Result<()> {
    MIGRATIONS.to_latest(conn)?;
    Ok(())
}

/// Apply migrations up to and including `version` (1-based). For tests that assert what ONE migration
/// did: migrating all the way to latest lets a later migration's objects pollute the comparison.
pub fn to_version(conn: &mut Connection, version: usize) -> Result<()> {
    MIGRATIONS.to_version(conn, version)?;
    Ok(())
}

pub fn user_version(conn: &Connection) -> Result<i64> {
    Ok(conn.pragma_query_value(None, "user_version", |r| r.get(0))?)
}

/// Number of migrations compiled in (== `user_version` of a fully migrated database).
pub fn latest_version() -> usize {
    SCRIPTS.len()
}
