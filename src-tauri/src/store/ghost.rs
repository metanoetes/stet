//! Ghost View's read side (Phase 3 slice C): three queries over `l3_lineage`, `nodes` and `l2_bursts`.
//!
//! **Reading only.** Every function takes a `&Connection` and runs `SELECT`s (a test runs them on a `query_only`
//! connection, which refuses a write); none can append, update or delete. No migration of its own: the three queries
//! run on the schema as `0004` left it. (Schema version is now 8 — `0005` slice B, `0006` the thread DAG, `0007`
//! `docs.vault_only`, `0008` the text projection, `0009` its attribution — and the pins are `latest_version() == 9` plus "version == number of
//! shipped `.sql` files".)
//!
//! * [`lineage_for_node`] — one paragraph's whole story: every `l3_lineage` row of every paragraph in its *walk*,
//!   plus those paragraphs' `nodes` facts (alive / merged-into / deleted, split-from), in one read snapshot.
//! * [`lineage_index`] — the timeline's milestones: one query, no `before_state` / `after_state` / `inferred_intent`.
//! * [`paragraph_map`] — what the gutter needs: per paragraph a count and the last classification. One query, no
//!   per-paragraph round trips and, again, none of the text columns.
//!
//! ## The walk (and how it differs from B1's `GHOST_VIEW_SQL`)
//!
//! From the paragraph `P`, the set of paragraphs whose history belongs to `P`'s story is closed under three edges:
//!
//! 1. **up `parent_id`**: a split child (or moved paragraph) inherits what it came from;
//! 2. **forward `merged_into`**: a paragraph that was merged away is followed to the survivor it became, so a
//!    deleted-by-merge paragraph opened from the timeline shows *what it became*;
//! 3. **back `merged_into`**: paragraphs merged into a member are members too (B1's edge).
//!
//! B1's [`super::lineage::GHOST_VIEW_SQL`] has edges 1 and 3 only; edge 2 is new here, because slice C's contract is
//! "a deleted-and-merged paragraph returns the survivor chain". B1's function and its tests are untouched; a test
//! here proves this walk is a superset of B1's for every paragraph. There is deliberately no edge *down* `parent_id`:
//! a paragraph's story does not include the stories of the paragraphs later split off it (B1 asserts the same).
//!
//! The set is a recursive CTE with `UNION` (not `UNION ALL`), so a cycle in bad data terminates.

use rusqlite::{params, Connection};
use serde::Serialize;

use super::Result;

/// The walk, scoped to one document (`?1`) and starting at one paragraph (`?2`).
const WALK_CTE: &str = "
WITH RECURSIVE walk(node_id) AS (
    SELECT ?2
  UNION
    SELECT n.parent_id FROM nodes n JOIN walk w ON n.node_id = w.node_id
      WHERE n.doc_id = ?1 AND n.parent_id IS NOT NULL
  UNION
    SELECT n.merged_into FROM nodes n JOIN walk w ON n.node_id = w.node_id
      WHERE n.doc_id = ?1 AND n.merged_into IS NOT NULL
  UNION
    SELECT n.node_id FROM nodes n JOIN walk w ON n.merged_into = w.node_id
      WHERE n.doc_id = ?1
)";

fn lineage_rows_sql() -> String {
    format!(
        "{WALK_CTE}
SELECT l.lineage_id, l.node_id, l.tx_first, l.tx_last, l.classification, l.before_state, l.after_state,
       l.inferred_intent, l.ai_involvement, l.model_id, l.created_ms
FROM l3_lineage l
WHERE l.doc_id = ?1 AND l.node_id IN (SELECT node_id FROM walk)
ORDER BY l.tx_last ASC, l.tx_first ASC, l.lineage_id ASC"
    )
}

fn walk_nodes_sql() -> String {
    format!(
        "{WALK_CTE}
SELECT n.node_id, n.born_kind, n.born_tx, n.parent_id, n.end_kind, n.end_tx, n.merged_into
FROM nodes n
WHERE n.doc_id = ?1 AND n.node_id IN (SELECT node_id FROM walk)
ORDER BY (n.node_id = ?2) DESC, n.born_tx ASC, n.node_id ASC"
    )
}

/// The milestones: `tx_first` order, ties by `tx_last` then id. Reads four narrow `l3_lineage` columns and, per row,
/// one probe of the burst that contains `tx_first` (bursts never overlap, so the greatest `tx_first <= x` is the only
/// candidate; it is found on `UNIQUE (doc_id, tx_first)`). No lineage text is selected.
const INDEX_SQL: &str = "
SELECT l.lineage_id, l.node_id, l.tx_first, l.classification,
       COALESCE((SELECT b.high_friction FROM l2_bursts b
                 WHERE b.doc_id = l.doc_id AND b.tx_first <= l.tx_first AND b.tx_last >= l.tx_first
                 ORDER BY b.tx_first DESC LIMIT 1), 0)
FROM l3_lineage l
WHERE l.doc_id = ?1
ORDER BY l.tx_first ASC, l.tx_last ASC, l.lineage_id ASC";

/// One row per paragraph that has lineage: how many rows it has and the classification of its latest one (latest =
/// greatest `tx_last`, then `tx_first`, then `lineage_id`, so a tie is not left to the engine). `before_state`,
/// `after_state` and `inferred_intent` are never named.
const PARAGRAPH_MAP_SQL: &str = "
SELECT node_id, cnt, classification FROM (
  SELECT node_id, classification,
         COUNT(*) OVER (PARTITION BY node_id) AS cnt,
         ROW_NUMBER() OVER (PARTITION BY node_id ORDER BY tx_last DESC, tx_first DESC, lineage_id DESC) AS rn
  FROM l3_lineage
  WHERE doc_id = ?1
) WHERE rn = 1
ORDER BY node_id ASC";

// ------------------------------------------------------------------------------------------------
// wire shapes (camelCase, like every other DTO; `deny_unknown_fields` is for inputs only)

/// One `l3_lineage` row as Ghost View shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LineageRowOut {
    pub lineage_id: String,
    pub node_id: String,
    /// `[tx_first, tx_last]`: the evidence pointer into `l1_events` / `l2_bursts`.
    pub tx_range: (i64, i64),
    pub classification: String,
    pub before_state: String,
    pub after_state: String,
    pub inferred_intent: String,
    pub ai_involvement: String,
    pub model_id: String,
    pub created_ms: i64,
}

/// What became of a paragraph. Never says anything about its text: a deleted or merged paragraph's text is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Witness {
    Alive,
    MergedInto,
    Deleted,
}

/// One paragraph in the walk: its birth and its end, as `nodes` records them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WalkNodeOut {
    pub node_id: String,
    pub witness: Witness,
    pub born_kind: String,
    pub born_tx: i64,
    /// Split-from / moved-from (`nodes.parent_id`).
    pub parent_id: Option<String>,
    /// `Some` exactly when `born_kind == "split"`: the paragraph it was split from.
    pub split_from: Option<String>,
    pub merged_into: Option<String>,
    pub end_tx: Option<i64>,
    /// How many of the returned `lineage` rows belong to this paragraph.
    pub lineage_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LineageForNodeOut {
    pub node_id: String,
    /// Oldest first (`tx_last`, `tx_first`, `lineage_id`): the paragraph's rows and every walked paragraph's.
    pub lineage: Vec<LineageRowOut>,
    /// The paragraph first, then the rest by birth. Empty when the document has no such paragraph.
    pub nodes: Vec<WalkNodeOut>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LineageMilestoneOut {
    pub lineage_id: String,
    pub node_id: String,
    pub tx_first: i64,
    pub classification: String,
    /// True when the burst containing `tx_first` was flagged high-friction.
    pub high_friction: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParagraphMarkOut {
    pub node_id: String,
    pub lineage_count: i64,
    pub last_classification: String,
}

// ------------------------------------------------------------------------------------------------
// reads

/// The paragraph's story, in one read snapshot (so the rows and the `nodes` facts agree even if the writer commits
/// between the two statements).
pub fn lineage_for_node(conn: &Connection, doc_id: &str, node_id: &str) -> Result<LineageForNodeOut> {
    let snapshot = conn.unchecked_transaction()?;
    let conn: &Connection = &snapshot;

    let mut stmt = conn.prepare(&lineage_rows_sql())?;
    let lineage = stmt
        .query_map(params![doc_id, node_id], |r| {
            Ok(LineageRowOut {
                lineage_id: r.get(0)?,
                node_id: r.get(1)?,
                tx_range: (r.get(2)?, r.get(3)?),
                classification: r.get(4)?,
                before_state: r.get(5)?,
                after_state: r.get(6)?,
                inferred_intent: r.get(7)?,
                ai_involvement: r.get(8)?,
                model_id: r.get(9)?,
                created_ms: r.get(10)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    let mut stmt = conn.prepare(&walk_nodes_sql())?;
    let nodes = stmt
        .query_map(params![doc_id, node_id], |r| {
            let node_id: String = r.get(0)?;
            let born_kind: String = r.get(1)?;
            let parent_id: Option<String> = r.get(3)?;
            let end_kind: Option<String> = r.get(4)?;
            let merged_into: Option<String> = r.get(6)?;
            let witness = match (end_kind.as_deref(), &merged_into) {
                (None, _) => Witness::Alive,
                (Some("merged"), Some(_)) => Witness::MergedInto,
                _ => Witness::Deleted,
            };
            let lineage_count = lineage.iter().filter(|l| l.node_id == node_id).count() as i64;
            Ok(WalkNodeOut {
                split_from: if born_kind == "split" { parent_id.clone() } else { None },
                node_id,
                witness,
                born_kind,
                born_tx: r.get(2)?,
                parent_id,
                merged_into,
                end_tx: r.get(5)?,
                lineage_count,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    Ok(LineageForNodeOut { node_id: node_id.to_owned(), lineage, nodes })
}

/// Every milestone of `doc_id`, `tx_first` order. One statement; selects no lineage text.
pub fn lineage_index(conn: &Connection, doc_id: &str) -> Result<Vec<LineageMilestoneOut>> {
    let mut stmt = conn.prepare(INDEX_SQL)?;
    let rows = stmt.query_map([doc_id], |r| {
        Ok(LineageMilestoneOut {
            lineage_id: r.get(0)?,
            node_id: r.get(1)?,
            tx_first: r.get(2)?,
            classification: r.get(3)?,
            high_friction: r.get::<_, i64>(4)? != 0,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Every paragraph of `doc_id` that has lineage, with its row count and latest classification. One statement.
pub fn paragraph_map(conn: &Connection, doc_id: &str) -> Result<Vec<ParagraphMarkOut>> {
    let mut stmt = conn.prepare(PARAGRAPH_MAP_SQL)?;
    let rows = stmt.query_map([doc_id], |r| {
        Ok(ParagraphMarkOut { node_id: r.get(0)?, lineage_count: r.get(1)?, last_classification: r.get(2)? })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

#[cfg(test)]
include!("ghost_tests.rs");
