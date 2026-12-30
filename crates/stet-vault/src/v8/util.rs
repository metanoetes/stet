//! Small shared pure/SQLite utilities used across `v8` submodules.

use std::collections::BTreeSet;

use rusqlite::{params, Connection};
use serde_json::Value;

use crate::store::StoreError;

/// Return `true` if a SQLite table with `name` exists in `sqlite_master`.
pub(crate) fn table_exists(conn: &Connection, name: &str) -> Result<bool, StoreError> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        params![name],
        |row| row.get(0),
    )?;
    Ok(exists != 0)
}

/// Round an `f64` score/ratio to four decimal places for deterministic JSON output.
pub(crate) fn round4(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

/// Return `true` iff `text` is exactly 64 lowercase hexadecimal characters.
pub(crate) fn is_hex64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Interpret a JSON boolean/numeric flag with exact SQLite `COALESCE(json_extract(...), 0) <> 0`
/// fail-closed parity: `null`, `false`, and numeric `0` are false; `true`, non-zero numbers, and
/// unexpected non-null JSON values fail closed as true.
pub(crate) fn json_flag_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n
            .as_i64()
            .map(|v| v != 0)
            .or_else(|| n.as_u64().map(|v| v != 0))
            .or_else(|| n.as_f64().map(|v| v != 0.0 && !v.is_nan()))
            .unwrap_or(true),
        _ => true,
    }
}

/// Extract a non-empty `session_id` from parsed `meta_json` (`meta.session_id` or `meta.dsh.session_id`).
pub(crate) fn extract_node_session_id(meta: Option<&Value>) -> Option<String> {
    let obj = meta?;
    obj.get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            obj.get("dsh")
                .and_then(|d| d.get("session_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(ToOwned::to_owned)
}

/// Extract a non-empty `session_id` directly from a raw `meta_json` string.
pub(crate) fn extract_node_session_id_str(meta_json: &str) -> Option<String> {
    let val: Value = serde_json::from_str(meta_json).ok()?;
    extract_node_session_id(Some(&val))
}

/// Read the `agent_blocks` set from `local_meta_json` (supports both array and `{id: true}` map forms).
pub(crate) fn read_agent_blocks_from_local_meta(local_meta_json: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(local_meta_json) else {
        return out;
    };
    match map.get("agent_blocks") {
        Some(Value::Array(arr)) => {
            for item in arr {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    out.insert(s.to_owned());
                }
            }
        }
        Some(Value::Object(obj)) => {
            for (k, v) in obj {
                if v.as_bool() == Some(true) && !k.trim().is_empty() {
                    out.insert(k.trim().to_owned());
                }
            }
        }
        _ => {}
    }
    out
}
