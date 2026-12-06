//! Layer 1 event index and paragraph nodes. The deriver (S5) runs in JS; Rust only persists its rows.

use rusqlite::{params, Transaction};

use super::Result;

pub struct NewNode<'a> {
    pub node_id: &'a str,
    pub doc_id: &'a str,
    pub born_kind: &'a str,
    pub born_tx: i64,
    pub parent_id: Option<&'a str>,
}

/// `nodes` is not in the PROPOSAL §1 file list, so it lives here until S4/S5 splits it out.
pub fn insert_node(tx: &Transaction<'_>, n: &NewNode<'_>) -> Result<()> {
    tx.execute(
        "INSERT INTO nodes (node_id, doc_id, born_kind, born_tx, parent_id) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![n.node_id, n.doc_id, n.born_kind, n.born_tx, n.parent_id],
    )?;
    Ok(())
}

pub struct NewEvent<'a> {
    pub doc_id: &'a str,
    pub kind: &'a str,
    pub change_hash: Option<&'a [u8]>,
    pub ord: i64,
    pub t_ms: i64,
    pub actor_pubkey: [u8; 32],
    pub node_id: &'a str,
    pub op_type: &'a str,
    pub chars_ins: i64,
    pub chars_del: i64,
    pub inserted: &'a str,
    pub deleted: &'a str,
}

/// Append one L1 row; returns its `tx_id`. There is no update or delete API, and the triggers
/// would reject one anyway.
pub fn append(tx: &Transaction<'_>, e: &NewEvent<'_>) -> Result<i64> {
    tx.execute(
        "INSERT INTO l1_events (doc_id, kind, change_hash, ord, t_ms, actor_pubkey, node_id, op_type,
                                chars_ins, chars_del, inserted, deleted)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            e.doc_id,
            e.kind,
            e.change_hash,
            e.ord,
            e.t_ms,
            &e.actor_pubkey[..],
            e.node_id,
            e.op_type,
            e.chars_ins,
            e.chars_del,
            e.inserted,
            e.deleted
        ],
    )?;
    Ok(tx.last_insert_rowid())
}
