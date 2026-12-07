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
];

static MIGRATIONS: LazyLock<Migrations<'static>> =
    LazyLock::new(|| Migrations::new(SCRIPTS.iter().map(|s| M::up(s)).collect()));

/// Apply pending migrations; tracked in `PRAGMA user_version`. A second call is a no-op.
pub fn to_latest(conn: &mut Connection) -> Result<()> {
    MIGRATIONS.to_latest(conn)?;
    Ok(())
}

pub fn user_version(conn: &Connection) -> Result<i64> {
    Ok(conn.pragma_query_value(None, "user_version", |r| r.get(0))?)
}

/// Number of migrations compiled in (== `user_version` of a fully migrated database).
pub fn latest_version() -> usize {
    SCRIPTS.len()
}
