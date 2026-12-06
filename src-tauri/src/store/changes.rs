//! Automerge change store: opaque bytes plus the metadata JS supplies. Rust never parses the CRDT.

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::Result;

pub struct NewChange {
    pub doc_id: String,
    pub hash: [u8; 32],
    pub actor: Vec<u8>,
    pub seq: i64,
    /// x-only pubkey from the Automerge 3.5 `author` field; `None` until S2 supplies identity.
    pub author: Option<[u8; 32]>,
    pub am_time_s: i64,
    pub deps: Vec<[u8; 32]>,
    pub bytes: Vec<u8>,
    pub ingested_ms: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct StoredChange {
    pub hash: Vec<u8>,
    pub ingest_ord: i64,
    pub bytes: Vec<u8>,
}

pub fn ensure_doc(tx: &Transaction<'_>, doc_id: &str, now_ms: i64) -> Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO docs (doc_id, created_ms) VALUES (?1, ?2)",
        params![doc_id, now_ms],
    )?;
    Ok(())
}

/// Append one change. Idempotent on `hash`: re-delivery returns the original `ingest_ord`.
pub fn append(tx: &Transaction<'_>, c: &NewChange) -> Result<i64> {
    let existing: Option<i64> = tx
        .query_row("SELECT ingest_ord FROM am_changes WHERE hash = ?1", [&c.hash[..]], |r| r.get(0))
        .optional()?;
    if let Some(ord) = existing {
        return Ok(ord);
    }
    let ord: i64 = tx.query_row(
        "SELECT COALESCE(MAX(ingest_ord), 0) + 1 FROM am_changes WHERE doc_id = ?1",
        [&c.doc_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO am_changes (hash, doc_id, actor, seq, author, am_time_s, bytes, ingest_ord, ingested_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            &c.hash[..],
            c.doc_id,
            c.actor,
            c.seq,
            c.author.as_ref().map(|a| &a[..]),
            c.am_time_s,
            c.bytes,
            ord,
            c.ingested_ms
        ],
    )?;
    for dep in &c.deps {
        tx.execute(
            "INSERT OR IGNORE INTO am_change_deps (hash, dep_hash) VALUES (?1, ?2)",
            params![&c.hash[..], &dep[..]],
        )?;
    }
    Ok(ord)
}

/// Changes of `doc_id` with `ingest_ord > after_ord`, in ingest order.
pub fn load_since(conn: &Connection, doc_id: &str, after_ord: i64) -> Result<Vec<StoredChange>> {
    let mut stmt = conn.prepare(
        "SELECT hash, ingest_ord, bytes FROM am_changes WHERE doc_id = ?1 AND ingest_ord > ?2 ORDER BY ingest_ord",
    )?;
    let rows = stmt.query_map(params![doc_id, after_ord], |r| {
        Ok(StoredChange { hash: r.get(0)?, ingest_ord: r.get(1)?, bytes: r.get(2)? })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}
