//! FTS5 search over `post_nodes` (schema v7): index synchronisation, query normalisation, score
//! normalisation, excerpts, and the export-filtered `search` read.
//!
//! **Index shape.** `post_nodes_fts` is a regular FTS5 table (not external-content): it owns its
//! content, so it never depends on the implicit `rowid` of `post_nodes` (which a `VACUUM` may
//! renumber). One row per projected node with `post_id` / `node_id` / `kind` as `UNINDEXED`
//! locator columns and the node `text` as the only indexed column (headings included — a heading is
//! a node like any other; it gets a small ranking boost in [`normalize_score`] instead of a second
//! column). The `unicode61` tokenizer folds case and strips diacritics.
//!
//! **Synchronisation.** The only writer of `post_nodes` is
//! [`super::vault::insert_change_in_tx`]; it calls [`replace_post_in_tx`] right after replacing a
//! post's projection, inside the same transaction, so an edit deletes the post's old index rows
//! before inserting the new ones (no stale text, no duplicates). [`rebuild_in_tx`] rebuilds the
//! whole index from `post_nodes` (the v6 → v7 migration and the `rebuildSearchIndex` recovery RPC).
//!
//! **Privacy.** The index may hold text of pruned or `vault_only` posts (so un-pruning needs no
//! re-index); every query here joins `posts` and applies the same recursive `vault_only` closure
//! and `pruned` filter as [`super::queries::list_posts_for_export`], in the WHERE clause, never
//! only in ranking. A hit also requires a live `post_nodes` row, so a stale index row is inert.
//!
//! **Queries.** User text is tokenised on anything non-alphanumeric (so `-`, `"`, `*`, `(`, `NEAR`
//! and friends can never reach FTS5 syntax), lowercased, de-duplicated, and joined as quoted
//! single-token phrases with `OR`; bm25 ranks. A query without a single alphanumeric character
//! yields an empty result rather than an error.

use rusqlite::{params, Connection, Transaction};

use super::error::StoreError;
use super::model::{NodeInput, NodeKind, PostRole};
use super::queries::PRIVATE_POST_CTE;

/// The v7 index DDL, shared by the fresh and the migrated path.
pub(crate) const SEARCH_INDEX_DDL: &str = "CREATE VIRTUAL TABLE post_nodes_fts USING fts5( \
     post_id UNINDEXED, \
     node_id UNINDEXED, \
     kind UNINDEXED, \
     text, \
     tokenize = 'unicode61 remove_diacritics 2' \
   )";

/// Longest accepted `query` (in characters).
pub const MAX_QUERY_CHARS: usize = 4096;
/// Most distinct terms a query contributes to the MATCH expression; further terms are ignored.
pub const MAX_SEARCH_TERMS: usize = 32;
/// `limit` used when the caller sends none.
pub const DEFAULT_SEARCH_LIMIT: usize = 10;
/// Largest accepted `limit`.
pub const MAX_SEARCH_LIMIT: usize = 100;
/// Longest excerpt, in characters (before the leading/trailing ellipsis).
pub const EXCERPT_CHARS: usize = 160;
/// A heading node's relevance is multiplied by this before normalisation.
pub const HEADING_BOOST: f64 = 1.25;

/// Whether the linked SQLite reports `ENABLE_FTS5` in its compile options.
pub(crate) fn fts5_available(conn: &Connection) -> Result<bool, StoreError> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM pragma_compile_options WHERE compile_options LIKE 'ENABLE_FTS5%'",
        [],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// Replace every index row of `post_id` with `nodes`, inside the caller's transaction.
pub(crate) fn replace_post_in_tx(
    tx: &Transaction<'_>,
    post_id: &str,
    nodes: &[NodeInput],
) -> Result<(), StoreError> {
    tx.execute(
        "DELETE FROM post_nodes_fts WHERE post_id = ?1",
        params![post_id],
    )?;
    for node in nodes {
        tx.execute(
            "INSERT INTO post_nodes_fts (post_id, node_id, kind, text) VALUES (?1, ?2, ?3, ?4)",
            params![post_id, node.node_id, node.kind.as_str(), node.text],
        )?;
    }
    Ok(())
}

/// Drop the whole index and rebuild it from the current `post_nodes` projection. Returns the
/// number of indexed rows.
pub(crate) fn rebuild_in_tx(tx: &Transaction<'_>) -> Result<usize, StoreError> {
    tx.execute("DELETE FROM post_nodes_fts", [])?;
    let indexed = tx.execute(
        "INSERT INTO post_nodes_fts (post_id, node_id, kind, text) \
         SELECT post_id, node_id, kind, text FROM post_nodes ORDER BY post_id, ordinal, node_id",
        [],
    )?;
    Ok(indexed)
}

/// Caller-input validation that needs no database.
pub(crate) fn validate_query(query: &str) -> Result<String, StoreError> {
    if query.trim().is_empty() {
        return Err(StoreError::InvalidInput(
            "search query must be a non-blank string".into(),
        ));
    }
    if query.chars().count() > MAX_QUERY_CHARS {
        return Err(StoreError::InvalidInput(format!(
            "search query must be at most {MAX_QUERY_CHARS} characters"
        )));
    }
    Ok(query.to_string())
}

/// Split user text into lowercase search terms: runs of alphanumeric characters, de-duplicated in
/// order, at most [`MAX_SEARCH_TERMS`]. Everything else (punctuation, quotes, operators) is a
/// separator, so no FTS5 syntax can survive.
pub fn tokenize_query(query: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut current = String::new();
    for ch in query.chars() {
        if ch.is_alphanumeric() {
            current.extend(ch.to_lowercase());
        } else if !current.is_empty() {
            push_term(&mut terms, &current);
            current.clear();
        }
    }
    if !current.is_empty() {
        push_term(&mut terms, &current);
    }
    terms
}

fn push_term(terms: &mut Vec<String>, term: &str) {
    if terms.len() < MAX_SEARCH_TERMS && !terms.iter().any(|existing| existing == term) {
        terms.push(term.to_string());
    }
}

/// The FTS5 MATCH expression for `terms`: quoted single-token phrases joined with `OR`, or `None`
/// when there is no term.
pub fn fts_match_expression(terms: &[String]) -> Option<String> {
    if terms.is_empty() {
        return None;
    }
    Some(
        terms
            .iter()
            .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR "),
    )
}

/// Map an FTS5 `bm25()` value (negative, lower is better) to a monotonic score in `[0, 1)`:
/// `x / (1 + x)` with `x = -bm25 * heading_boost`, so a stronger match is always a higher score,
/// the order of hits is unchanged, and the value can never exceed 1.
pub fn normalize_score(bm25: f64, kind: NodeKind) -> f64 {
    let mut x = if bm25.is_finite() { -bm25 } else { 0.0 };
    if x < 0.0 {
        x = 0.0;
    }
    if kind == NodeKind::Heading {
        x *= HEADING_BOOST;
    }
    x / (1.0 + x)
}

/// Whitespace runs collapsed to single spaces, trimmed.
pub(crate) fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            in_space = true;
        } else {
            if in_space && !out.is_empty() {
                out.push(' ');
            }
            in_space = false;
            out.push(ch);
        }
    }
    out
}

/// A short plain-text excerpt of `text`: one line, at most `max_chars` characters, centred on the
/// first occurrence of any of `terms` (case-insensitive) with `…` marking a cut. Never HTML.
pub fn excerpt(text: &str, terms: &[String], max_chars: usize) -> String {
    let collapsed = collapse_whitespace(text);
    let chars: Vec<char> = collapsed.chars().collect();
    if chars.len() <= max_chars {
        return collapsed;
    }
    let lowered = collapsed.to_lowercase();
    let hit_char = if lowered.chars().count() == chars.len() {
        terms
            .iter()
            .filter_map(|term| lowered.find(&term.to_lowercase()))
            .map(|byte| lowered[..byte].chars().count())
            .min()
    } else {
        None
    };
    let mut start = hit_char.map_or(0, |hit| hit.saturating_sub(40));
    if start > 0 {
        while start < chars.len() && !chars[start - 1].is_whitespace() {
            start += 1;
        }
    }
    let mut end = (start + max_chars).min(chars.len());
    while end < chars.len() && end > start + max_chars / 2 && !chars[end - 1].is_whitespace() {
        end -= 1;
    }
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(chars[start..end].iter());
    if end < chars.len() {
        out.push('…');
    }
    out.trim().to_string()
}

/// Rough token estimate for a plain-text budget: one token per four characters, at least one.
/// Deliberately simple (no tokenizer dependency); it is the same estimate for every item so the
/// selection stays deterministic.
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4).max(1)
}

/// One matching node.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    /// The post the node belongs to.
    pub post_id: String,
    /// The matching node.
    pub node_id: String,
    /// `paragraph` or `heading`.
    pub kind: NodeKind,
    /// Node ordinal inside the post.
    pub ordinal: i64,
    /// The live node text (the excerpt is cut from it).
    pub text: String,
    /// Short plain-text excerpt around the first matched term.
    pub excerpt: String,
    /// Raw FTS5 `bm25()` (negative, lower is better), for diagnostics.
    pub bm25: f64,
    /// [`normalize_score`] of `bm25`: monotonic in relevance, in `[0, 1)`.
    pub score: f64,
    /// 1-based position in the hit list.
    pub rank: usize,
    /// Post role facet.
    pub role: PostRole,
    /// Post board.
    pub board: String,
}

/// The result of a search: the best `limit` hits, best first, and how many nodes matched in total.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchResult {
    /// Hits sorted by `score` descending, then `post_id`, `node_id`.
    pub hits: Vec<SearchHit>,
    /// Matching exportable nodes before the limit was applied.
    pub total: usize,
    /// The terms the query was reduced to.
    pub terms: Vec<String>,
}

const HIT_SELECT: &str = "SELECT post_nodes_fts.post_id, post_nodes_fts.node_id, post_nodes_fts.kind, \
        n.ordinal, n.text, bm25(post_nodes_fts), p.role, p.board \
     FROM post_nodes_fts \
     JOIN posts p ON p.post_id = post_nodes_fts.post_id \
     JOIN post_nodes n ON n.post_id = post_nodes_fts.post_id AND n.node_id = post_nodes_fts.node_id \
     WHERE post_nodes_fts MATCH ?1 \
       AND p.visibility <> 'pruned' \
       AND NOT EXISTS (SELECT 1 FROM private_post private WHERE private.post_id = post_nodes_fts.post_id)";

/// Search the index inside the caller's read. Every filter is in the WHERE clause; the ORDER BY
/// is only presentation.
pub(crate) fn search_in_conn(
    conn: &Connection,
    query: &str,
    limit: usize,
) -> Result<SearchResult, StoreError> {
    let terms = tokenize_query(query);
    let Some(expression) = fts_match_expression(&terms) else {
        return Ok(SearchResult {
            hits: Vec::new(),
            total: 0,
            terms,
        });
    };
    let sql = format!("{PRIVATE_POST_CTE} {HIT_SELECT}");
    let mut stmt = conn.prepare(&format!("SELECT count(*) FROM ({sql})"))?;
    let total: i64 = stmt.query_row(params![expression], |row| row.get(0))?;
    drop(stmt);

    let mut stmt = conn.prepare(&format!(
        "{sql} ORDER BY bm25(post_nodes_fts), post_nodes_fts.post_id, post_nodes_fts.node_id LIMIT ?2"
    ))?;
    let rows = stmt
        .query_map(params![expression, limit as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, f64>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let hits = rows
        .into_iter()
        .enumerate()
        .map(
            |(index, (post_id, node_id, kind, ordinal, text, bm25, role, board))| {
                let kind = NodeKind::parse(&kind)?;
                let role = PostRole::parse(&role)?;
                Ok(SearchHit {
                    excerpt: excerpt(&text, &terms, EXCERPT_CHARS),
                    score: normalize_score(bm25, kind),
                    rank: index + 1,
                    post_id,
                    node_id,
                    kind,
                    ordinal,
                    text,
                    bm25,
                    role,
                    board,
                })
            },
        )
        .collect::<Result<Vec<_>, StoreError>>()?;
    Ok(SearchResult {
        hits,
        total: total.max(0) as usize,
        terms,
    })
}
