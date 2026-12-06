//! `model_configs` persistence (migration `0003_model_configs.sql`): the two provider slots.
//!
//! Pure SQL over a `Connection` / `Transaction`, like `store::bursts`. Exactly two rows exist (`background`,
//! `agent`), seeded by the migration with `enabled = 0`; `upsert` is the only writer and `load_all` the only
//! reader. No key is ever read or written here: whether a key exists is asked of the keychain
//! (`keychain::model_key_present`) by the command layer, so the row cannot carry a flag that drifts.

use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use super::{Result, StoreError};
use crate::core::models::{ConfigId, ModelConfig, ProviderKind};

/// One `model_configs` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelConfigRecord {
    pub config: ModelConfig,
    pub updated_ms: i64,
}

/// `background` first: it is the slot the author is most likely to configure first.
const SLOT_ORDER: &str = "ORDER BY CASE config_id WHEN 'background' THEN 0 ELSE 1 END";

const COLUMNS: &str = "config_id, kind, base_url, model_id, enabled, updated_ms";

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<ModelConfigRecord> {
    let config_id: String = row.get(0)?;
    let kind: String = row.get(1)?;
    let base_url: Option<String> = row.get(2)?;
    let model_id: String = row.get(3)?;
    let enabled: i64 = row.get(4)?;
    let updated_ms: i64 = row.get(5)?;
    // Only a future migration could write an unknown slot or provider; fail loudly rather than guess.
    let unknown = || {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            format!("model_configs row {config_id:?}/{kind:?} is not a known slot and provider").into(),
        )
    };
    Ok(ModelConfigRecord {
        config: ModelConfig {
            config_id: ConfigId::from_sql(&config_id).ok_or_else(unknown)?,
            kind: ProviderKind::from_sql(&kind).ok_or_else(unknown)?,
            base_url,
            model_id,
            enabled: enabled == 1,
        },
        updated_ms,
    })
}

/// Both slots, `background` then `agent`.
pub fn load_all(conn: &Connection) -> Result<Vec<ModelConfigRecord>> {
    let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM model_configs {SLOT_ORDER}"))?;
    let rows = stmt.query_map([], row_to_record)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// One slot, or `None` if the id is not one of the two.
pub fn load(conn: &Connection, config_id: ConfigId) -> Result<Option<ModelConfigRecord>> {
    Ok(conn
        .query_row(&format!("SELECT {COLUMNS} FROM model_configs WHERE config_id = ?1"), [config_id.as_str()], row_to_record)
        .optional()?)
}

/// Insert or replace the slot's settings. `config_id` is fixed by the PRIMARY KEY; every other column is written.
/// The row's `model_id`/`base_url`/`kind`/`enabled`/`updated_ms` are validated by the caller (`wire`), and the
/// CHECK constraints here are the second line of defence.
pub fn upsert(tx: &Transaction<'_>, rec: &ModelConfigRecord) -> Result<()> {
    let n = tx.execute(
        "INSERT INTO model_configs (config_id, kind, base_url, model_id, enabled, updated_ms)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(config_id) DO UPDATE SET
           kind = excluded.kind, base_url = excluded.base_url, model_id = excluded.model_id,
           enabled = excluded.enabled, updated_ms = excluded.updated_ms",
        rusqlite::params![
            rec.config.config_id.as_str(),
            rec.config.kind.as_str(),
            rec.config.base_url,
            rec.config.model_id,
            rec.config.enabled as i64,
            rec.updated_ms,
        ],
    )?;
    if n != 1 {
        return Err(StoreError::Integrity(format!("model_configs upsert touched {n} rows")));
    }
    Ok(())
}
