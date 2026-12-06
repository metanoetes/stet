//! Layer 2 burst persistence and read queries over `l1_events` and `l2_bursts`.
//!
//! - Readers (`docs_with_unchunked_events`, `load_prior_bursts`, `load_events_after`, `query_bursts`) run on
//!   `query_only` connections (`store::open_reader`), never touching the single writer.
//! - `write_bursts` checks `EXISTS (SELECT 1 FROM l2_bursts WHERE doc_id = ?1 AND tx_first = ?2)` explicitly
//!   before `INSERT INTO l2_bursts`. It **never** uses `INSERT OR IGNORE` or `ON CONFLICT DO NOTHING`, so
//!   re-running is idempotent (no duplicates, no mutation of existing rows) while any `CHECK` or FK violation
//!   surfaces immediately and rolls back the transaction.

use rusqlite::{params, Connection, Transaction};

use super::{Result, StoreError};
use crate::core::burst::{Burst, BurstConfig, EventKind, L1Event, OpType, PriorBurst};

#[derive(Debug, Clone, PartialEq)]
pub struct StoredBurst {
    pub burst_id: i64,
    pub doc_id: String,
    pub node_id: String,
    pub tx_first: i64,
    pub tx_last: i64,
    pub t_start_ms: i64,
    pub t_end_ms: i64,
    pub close_reason: String,
    pub chars_ins: i64,
    pub chars_del: i64,
    pub del_ins_ratio: Option<f64>,
    pub rewrite_count: i64,
    pub stall_ms: i64,
    pub high_friction: bool,
    pub config_json: String,
}

/// Every `doc_id` that has at least one `l1_events` row after its latest persisted `l2_bursts.tx_last`.
pub fn docs_with_unchunked_events(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT e.doc_id
         FROM l1_events e
         WHERE e.tx_id > COALESCE((SELECT MAX(b.tx_last) FROM l2_bursts b WHERE b.doc_id = e.doc_id), 0)
         ORDER BY e.doc_id ASC",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Returns `(max_tx_last, prior_bursts)` for `doc_id`, ordered by `tx_first ASC`.
pub fn load_prior_bursts(conn: &Connection, doc_id: &str) -> Result<(i64, Vec<PriorBurst>)> {
    let mut stmt = conn.prepare(
        "SELECT node_id, tx_last, t_end_ms
         FROM l2_bursts
         WHERE doc_id = ?1
         ORDER BY tx_first ASC",
    )?;
    let mut max_tx_last = 0i64;
    let mut prior = Vec::new();
    let rows = stmt.query_map([doc_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
    })?;
    for row in rows {
        let (node_id, tx_last, t_end_ms) = row?;
        max_tx_last = max_tx_last.max(tx_last);
        prior.push(PriorBurst { node_id, t_end_ms });
    }
    Ok((max_tx_last, prior))
}

/// Load committed `l1_events` for `doc_id` with `tx_id > after_tx`, ordered by `tx_id ASC`.
pub fn load_events_after(conn: &Connection, doc_id: &str, after_tx: i64) -> Result<Vec<L1Event>> {
    let mut stmt = conn.prepare(
        "SELECT tx_id, kind, t_ms, node_id, op_type, chars_ins, chars_del, inserted
         FROM l1_events
         WHERE doc_id = ?1 AND tx_id > ?2
         ORDER BY tx_id ASC",
    )?;
    let rows = stmt.query_map(params![doc_id, after_tx], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, String>(7)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (tx_id, kind_raw, t_ms, node_id, op_raw, chars_ins, chars_del, inserted) = row?;
        let kind = EventKind::from_sql(&kind_raw)
            .ok_or_else(|| StoreError::Integrity(format!("unknown l1_events.kind {kind_raw:?} at tx_id={tx_id}")))?;
        let op_type = OpType::from_sql(&op_raw).ok_or_else(|| {
            StoreError::Integrity(format!("unknown l1_events.op_type {op_raw:?} at tx_id={tx_id}"))
        })?;
        out.push(L1Event { tx_id, kind, t_ms, node_id, op_type, chars_ins, chars_del, inserted });
    }
    Ok(out)
}

fn burst_exists(tx: &Transaction<'_>, doc_id: &str, tx_first: i64) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM l2_bursts WHERE doc_id = ?1 AND tx_first = ?2)",
        params![doc_id, tx_first],
        |r| r.get(0),
    )?)
}

/// Persist closed bursts for `doc_id` using `config` for `config_json`.
///
/// Idempotent on `(doc_id, tx_first)`: an already-persisted row is skipped untouched (never mutated), and
/// plain `INSERT INTO l2_bursts` (never `OR IGNORE`) guarantees every SQLite `CHECK` and FK constraint bites.
pub fn write_bursts(
    tx: &Transaction<'_>,
    doc_id: &str,
    bursts: &[Burst],
    config: &BurstConfig,
) -> Result<usize> {
    let config_json = config.to_config_json();
    let mut inserted = 0usize;
    for b in bursts {
        if burst_exists(tx, doc_id, b.tx_first)? {
            continue;
        }
        let row_cfg = if b.config_json.is_empty() { &config_json } else { &b.config_json };
        insert_raw_burst(
            tx,
            doc_id,
            &b.node_id,
            b.tx_first,
            b.tx_last,
            b.t_start_ms,
            b.t_end_ms,
            b.close_reason.as_str(),
            b.chars_ins,
            b.chars_del,
            b.del_ins_ratio,
            b.rewrite_count,
            b.stall_ms,
            if b.high_friction { 1 } else { 0 },
            row_cfg,
        )?;
        inserted += 1;
    }
    Ok(inserted)
}

/// Low-level single-row insert (plain `INSERT`, no `OR IGNORE`) used by `write_bursts` and constraint tests.
#[allow(clippy::too_many_arguments)]
pub fn insert_raw_burst(
    tx: &Transaction<'_>,
    doc_id: &str,
    node_id: &str,
    tx_first: i64,
    tx_last: i64,
    t_start_ms: i64,
    t_end_ms: i64,
    close_reason: &str,
    chars_ins: i64,
    chars_del: i64,
    del_ins_ratio: Option<f64>,
    rewrite_count: i64,
    stall_ms: i64,
    high_friction: i64,
    config_json: &str,
) -> Result<i64> {
    tx.execute(
        "INSERT INTO l2_bursts (
            doc_id, node_id, tx_first, tx_last, t_start_ms, t_end_ms,
            close_reason, chars_ins, chars_del, del_ins_ratio,
            rewrite_count, stall_ms, high_friction, config_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            doc_id,
            node_id,
            tx_first,
            tx_last,
            t_start_ms,
            t_end_ms,
            close_reason,
            chars_ins,
            chars_del,
            del_ins_ratio,
            rewrite_count,
            stall_ms,
            high_friction,
            config_json,
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

/// Query persisted bursts for `doc_id`, optionally filtered to bursts overlapping `[from_tx, to_tx]`.
pub fn query_bursts(
    conn: &Connection,
    doc_id: &str,
    from_tx: Option<i64>,
    to_tx: Option<i64>,
) -> Result<Vec<StoredBurst>> {
    let mut stmt = conn.prepare(
        "SELECT burst_id, doc_id, node_id, tx_first, tx_last, t_start_ms, t_end_ms,
                close_reason, chars_ins, chars_del, del_ins_ratio, rewrite_count,
                stall_ms, high_friction, config_json
         FROM l2_bursts
         WHERE doc_id = ?1
           AND (?2 IS NULL OR tx_last >= ?2)
           AND (?3 IS NULL OR tx_first <= ?3)
         ORDER BY tx_first ASC",
    )?;
    let rows = stmt.query_map(params![doc_id, from_tx, to_tx], |r| {
        let hf: i64 = r.get(13)?;
        Ok(StoredBurst {
            burst_id: r.get(0)?,
            doc_id: r.get(1)?,
            node_id: r.get(2)?,
            tx_first: r.get(3)?,
            tx_last: r.get(4)?,
            t_start_ms: r.get(5)?,
            t_end_ms: r.get(6)?,
            close_reason: r.get(7)?,
            chars_ins: r.get(8)?,
            chars_del: r.get(9)?,
            del_ins_ratio: r.get(10)?,
            rewrite_count: r.get(11)?,
            stall_ms: r.get(12)?,
            high_friction: hf != 0,
            config_json: r.get(14)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}
