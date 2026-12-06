//! One change's worth of derived Layer 1 state, written in one transaction: its event rows, the nodes it created and
//! the nodes it ended. (`events.rs` has the single-row primitives; this is the batch the `append_events` command runs.)

use rusqlite::{params, OptionalExtension, Transaction};

use super::changes;
use super::events::{append, insert_node, NewEvent, NewNode};
use super::wire::ValidBatch;
use super::{Result, StoreError};

/// Like `events::append`, but a row that is already there (same `change_hash` and `ord`) is returned, not inserted
/// again. The deriver is deterministic, so a re-sent batch carries the same rows: re-delivery is a no-op, as it is
/// for changes.
pub fn append_if_new(tx: &Transaction<'_>, e: &NewEvent<'_>) -> Result<i64> {
    if let Some(h) = e.change_hash {
        let found: Option<i64> = tx
            .query_row("SELECT tx_id FROM l1_events WHERE change_hash = ?1 AND ord = ?2", params![h, e.ord], |r| r.get(0))
            .optional()?;
        if let Some(id) = found {
            return Ok(id);
        }
    }
    append(tx, e)
}

/// `nodes.born_tx` is an `l1_events.tx_id` and `l1_events.node_id` is an FK to `nodes` (the S4 hazard): each side needs
/// the other first. `defer_foreign_keys` moves the FK check to COMMIT, so the rows go in first, their tx_ids are read
/// back, and the nodes are stamped with them. A node whose change had no text edit (`born_row` null) is stamped with
/// the latest tx_id: "it appeared at this point of the log".
pub fn append_batch(tx: &Transaction<'_>, b: &ValidBatch) -> Result<()> {
    tx.execute_batch("PRAGMA defer_foreign_keys = ON")?;
    changes::ensure_doc(tx, &b.doc_id, b.rows.first().map_or(0, |r| r.t_ms))?;

    let mut tx_ids = Vec::with_capacity(b.rows.len());
    for r in &b.rows {
        tx_ids.push(append_if_new(
            tx,
            &NewEvent {
                doc_id: &b.doc_id,
                kind: "change",
                change_hash: Some(&r.change_hash),
                ord: r.ord,
                t_ms: r.t_ms,
                actor_pubkey: r.actor_pubkey,
                node_id: &r.node_id,
                op_type: &r.op_type,
                chars_ins: r.chars_ins,
                chars_del: r.chars_del,
                inserted: &r.inserted,
                deleted: &r.deleted,
            },
        )?);
    }
    let latest = || -> Result<i64> { Ok(tx.query_row("SELECT COALESCE(MAX(tx_id), 0) FROM l1_events", [], |r| r.get(0))?) };
    let node_exists = |id: &str| -> Result<bool> {
        Ok(tx.query_row("SELECT EXISTS(SELECT 1 FROM nodes WHERE node_id = ?1)", [id], |r| r.get(0))?)
    };

    for n in &b.births {
        // An explicit check, not INSERT OR IGNORE: OR IGNORE would also swallow a CHECK violation on a malformed id.
        if node_exists(&n.node_id)? {
            continue; // re-delivery
        }
        let born_tx = match n.born_row {
            Some(i) => tx_ids[i],
            None => latest()?,
        };
        insert_node(
            tx,
            &NewNode { node_id: &n.node_id, doc_id: &b.doc_id, born_kind: &n.born_kind, born_tx, parent_id: n.parent_id.as_deref() },
        )?;
    }
    for e in &b.ends {
        let end_tx = match e.end_row {
            Some(i) => tx_ids[i],
            None => latest()?,
        };
        let changed = tx.execute(
            "UPDATE nodes SET end_kind = ?2, end_tx = ?3, merged_into = ?4 WHERE node_id = ?1 AND end_kind IS NULL",
            params![e.node_id, e.end_kind, end_tx, e.merged_into],
        )?;
        if changed == 0 && !node_exists(&e.node_id)? {
            // Already ended is fine (re-delivery). Never born is not: lineage would silently lose an ending.
            return Err(StoreError::Integrity(format!("node {} ended but was never born", e.node_id)));
        }
    }
    Ok(())
}
