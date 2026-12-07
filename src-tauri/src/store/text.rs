//! The paragraph text projection (D1; `docs/HERMES_BRIDGE.md` §6): what the MCP tools read, and what makes `before_text`
//! checkable instead of trusted.
//!
//! **Written by the webview, inside the change's own transaction** (`append_change`). Nothing here invents text: every
//! row is the byte-for-byte paragraph the author's own change produced, written at the heads the webview reported.
//!
//! **Read side, and the one thing that can go wrong.** The document can move without touching text (an anchor-only
//! change, a settings write). The per-node rows then remain correct, but `node_text_state.heads_json` is behind the
//! document's real frontier — and a reader that did not notice would serve text from before the author's last edit.
//! [`frontier`] recomputes that frontier from `am_changes`/`am_change_deps` (no CRDT needed: a head is a change no other
//! stored change depends on), and [`is_current`] compares the two. A caller that must be sure calls it and refuses; a
//! caller that only wants text calls [`text_of`] and gets the last projection.
//!
//! **Nothing updates or deletes.** An upsert per touched paragraph, and one row per document for the frontier.

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::changes::ensure_doc;
use super::Result;
use crate::core::proposals::ProposalError;

/// The bounds the wire enforces too: a paragraph is prose, not a file.
pub const MAX_PARAGRAPH_CHARS: usize = 100_000;
/// The projection rides the `x-stet-meta` JSON header of `append_change`, not a body, so its total is bounded by what a
/// header can honestly carry. A change that touches more prose than this is not an edit — it is a paste of a book, and it
/// would need a projection channel of its own rather than a bigger header.
pub const MAX_PROJECTED_CHARS: usize = 200_000;

/// Who typed which characters of a paragraph, counted from the document's marks (`0009`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct Attribution {
    pub human_chars: i64,
    pub ai_chars: i64,
    pub modified_chars: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextRow {
    pub node_id: String,
    pub doc_id: String,
    pub text: String,
    pub heads_json: String,
    pub updated_ms: i64,
    /// `None` for a row projected before `0009`, or one the webview sent without counts. The tool reports that honestly
    /// rather than claiming every character was human.
    pub attribution: Option<Attribution>,
}

/// One paragraph on its way in: the text and, when the webview counted them, the mark totals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Projection {
    pub node_id: String,
    pub text: String,
    pub attribution: Option<Attribution>,
}

/// Project `texts` at `heads`, in the caller's transaction. `heads` is the frontier the webview saw *after* the change.
///
/// Refuses a paragraph that is not a row of this document: the projection is a view of `nodes`, and a text for a node the
/// store has never seen would be a claim with nothing behind it.
pub fn upsert_projection(tx: &Transaction<'_>, doc_id: &str, heads: &[String], texts: &[Projection], now_ms: i64) -> Result<()> {
    ensure_doc(tx, doc_id, now_ms)?;
    let heads_json = serde_json::to_string(heads).expect("heads serialise");
    for p in texts {
        let node_doc: Option<String> =
            tx.query_row("SELECT doc_id FROM nodes WHERE node_id = ?1", [&p.node_id], |r| r.get(0)).optional()?;
        if node_doc.as_deref() != Some(doc_id) {
            return Err(ProposalError::Invalid("a projected paragraph is not a node of this document").into());
        }
        let attribution_json = match &p.attribution {
            Some(a) => serde_json::to_string(a).expect("attribution serialises"),
            None => "{}".to_owned(),
        };
        tx.execute(
            "INSERT INTO node_text (node_id, doc_id, text, heads_json, updated_ms, attribution_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(node_id) DO UPDATE SET text = excluded.text, heads_json = excluded.heads_json,
                                                updated_ms = excluded.updated_ms, doc_id = excluded.doc_id,
                                                attribution_json = excluded.attribution_json",
            params![p.node_id, doc_id, p.text, heads_json, now_ms, attribution_json],
        )?;
    }
    tx.execute(
        "INSERT INTO node_text_state (doc_id, heads_json, updated_ms) VALUES (?1, ?2, ?3)
         ON CONFLICT(doc_id) DO UPDATE SET heads_json = excluded.heads_json, updated_ms = excluded.updated_ms",
        params![doc_id, heads_json, now_ms],
    )?;
    Ok(())
}

/// One paragraph's projected text, as of the last projection. `None` = never projected (a document written by a build
/// without this table, or a paragraph no change has touched yet).
pub fn text_of(conn: &Connection, doc_id: &str, node_id: &str) -> Result<Option<TextRow>> {
    Ok(conn
        .query_row(
            "SELECT node_id, doc_id, text, heads_json, updated_ms, attribution_json FROM node_text
              WHERE doc_id = ?1 AND node_id = ?2",
            params![doc_id, node_id],
            row_to_text,
        )
        .optional()?)
}

/// `{}` (an old row, or one sent without counts) parses as "not counted" rather than as zeroes.
fn row_to_text(r: &rusqlite::Row<'_>) -> rusqlite::Result<TextRow> {
    let raw: String = r.get(5)?;
    let attribution = serde_json::from_str::<Attribution>(&raw).ok().filter(|a| *a != Attribution::default());
    Ok(TextRow {
        node_id: r.get(0)?,
        doc_id: r.get(1)?,
        text: r.get(2)?,
        heads_json: r.get(3)?,
        updated_ms: r.get(4)?,
        attribution,
    })
}

/// Every projected paragraph of `doc_id`, in `nodes.born_tx` order (document order, as the store knows it).
pub fn texts_of(conn: &Connection, doc_id: &str) -> Result<Vec<TextRow>> {
    let mut stmt = conn.prepare(
        "SELECT t.node_id, t.doc_id, t.text, t.heads_json, t.updated_ms, t.attribution_json
           FROM node_text t JOIN nodes n ON n.node_id = t.node_id
          WHERE t.doc_id = ?1 ORDER BY n.born_tx ASC, t.node_id ASC",
    )?;
    let rows = stmt.query_map([doc_id], row_to_text)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The document's real frontier, from the rows alone: every stored change that no other stored change depends on.
pub fn frontier(conn: &Connection, doc_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT hash FROM am_changes WHERE doc_id = ?1
         EXCEPT
         SELECT d.dep_hash FROM am_change_deps d JOIN am_changes c ON c.hash = d.hash WHERE c.doc_id = ?1",
    )?;
    let hashes = stmt
        .query_map([doc_id], |r| {
            let h: Vec<u8> = r.get(0)?;
            Ok(super::wire::hex_encode(&h))
        })?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(hashes)
}

/// Is the projection as current as the document? `false` when the frontier moved since the last projection, or when
/// nothing has ever been projected. A caller that would act on the text (a card, a staleness check) refuses when this is
/// false; a caller that only renders may still read [`text_of`].
pub fn is_current(conn: &Connection, doc_id: &str) -> Result<bool> {
    let projected: Option<String> = conn
        .query_row("SELECT heads_json FROM node_text_state WHERE doc_id = ?1", [doc_id], |r| r.get(0))
        .optional()?;
    let Some(projected) = projected else { return Ok(false) };
    let projected: Vec<String> = serde_json::from_str(&projected).unwrap_or_default();
    let mut a = projected;
    let mut b = frontier(conn, doc_id)?;
    a.sort();
    b.sort();
    Ok(a == b)
}

#[cfg(test)]
include!("text_tests.rs");
