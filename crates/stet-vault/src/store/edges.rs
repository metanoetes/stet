//! Store-enforced Arrow invariants over the **active** edges (`proposed` + `canon`).
//!
//! Every check runs inside the single writer transaction that inserts or re-stands the Arrow, so
//! there is no window between "checked" and "written". A pruned row is never active: pruning is
//! always allowed, and un-pruning (or canonizing) re-runs the same checks as a fresh insert with
//! the row's own current status excluded.
//!
//! - `tag` is rejected for every new row and for every activation ([`RETIRED_EDGE_TYPE`]).
//! - One active Arrow per `(source, target, edge_type, anchor)` slot. The partial unique index
//!   `post_edges_active_dedupe` is the schema-level backstop; this check turns the collision into
//!   [`StoreError::EdgeConflict`] with the occupying Arrow named.
//! - Functional types (`alias_of`, `next`, `starts`, `answers`) keep at most one active Arrow per
//!   source. Incoming degree is never capped. `post_edges_alias_of_unique` is the backstop for
//!   `alias_of`.
//! - Acyclic types (`subtag_of`, `alias_of`, `next`, `answers`) refuse an Arrow whose target
//!   already reaches its source over active edges. `subtag_of` allows several parents; it and
//!   `alias_of` share one walk so a filing/alias loop is refused in either step order.
//!
//! Unlisted edge types (`supports`, `echoes`, ...) keep the historical contract: cycles and
//! repeats are legal, only the slot dedupe applies.

use std::collections::{HashMap, HashSet, VecDeque};

use rusqlite::{params, OptionalExtension, Transaction};

use super::error::StoreError;

/// The Arrow type dissolved in v6. Rows carrying it were migrated to `subtag_of`; no new row or
/// activation may use it.
pub(crate) const RETIRED_EDGE_TYPE: &str = "tag";

/// At most one active Arrow of this type per source post.
const FUNCTIONAL_TYPES: &[&str] = &["alias_of", "next", "starts", "answers"];

/// The new Arrow must not close a cycle over active edges of the same type.
const ACYCLIC_TYPES: &[&str] = &["subtag_of", "alias_of", "next", "answers"];

/// Filing and aliasing are checked together: an alias resolves to its target, so a `subtag_of`
/// step followed by an `alias_of` step back is a loop too.
const FILING_TYPES: &[&str] = &["subtag_of", "alias_of"];

/// Refuse `edge_type` if it is no longer part of the vocabulary.
pub(crate) fn reject_retired_type(edge_type: &str) -> Result<(), StoreError> {
    if edge_type == RETIRED_EDGE_TYPE {
        return Err(StoreError::EdgeTypeRejected(edge_type.to_string()));
    }
    Ok(())
}

/// Every invariant an active Arrow must satisfy, checked against the rows active in `tx`.
///
/// `exclude_edge_id` leaves one row out of the active set: `set_edge_status` passes the edge it is
/// re-standing so the row is tested as if it already carried the new status instead of its old
/// one. A fresh insert passes `None`. Pruned rows never take part, so callers skip this for a
/// `pruned` target status (pruning is always allowed).
pub(crate) fn check_active_arrow(
    tx: &Transaction<'_>,
    source_post_id: &str,
    target_post_id: &str,
    edge_type: &str,
    anchor_node_id: Option<&str>,
    exclude_edge_id: Option<&str>,
) -> Result<(), StoreError> {
    reject_retired_type(edge_type)?;

    // 1. The (source, target, edge_type, anchor) slot holds one active Arrow.
    let occupant: Option<String> = tx
        .query_row(
            "SELECT edge_id FROM post_edges \
             WHERE source_post_id = ?1 AND target_post_id = ?2 AND edge_type = ?3 \
               AND COALESCE(anchor_node_id, '') = COALESCE(?4, '') \
               AND status <> 'pruned' AND edge_id <> COALESCE(?5, '') \
             LIMIT 1",
            params![
                source_post_id,
                target_post_id,
                edge_type,
                anchor_node_id,
                exclude_edge_id
            ],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(occupant) = occupant {
        return Err(StoreError::EdgeConflict(format!(
            "arrow {occupant} already occupies the ({source_post_id} -> {target_post_id} \
             {edge_type}, anchor {}) slot; prune it first",
            anchor_node_id.unwrap_or("-")
        )));
    }

    // 2. Functional types: one active Arrow per source. Incoming degree is deliberately uncapped.
    if FUNCTIONAL_TYPES.contains(&edge_type) {
        let existing: Option<String> = tx
            .query_row(
                "SELECT edge_id FROM post_edges \
                 WHERE source_post_id = ?1 AND edge_type = ?2 \
                   AND status <> 'pruned' AND edge_id <> COALESCE(?3, '') \
                 ORDER BY created_at, edge_id LIMIT 1",
                params![source_post_id, edge_type, exclude_edge_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(existing) = existing {
            return Err(StoreError::EdgeConflict(format!(
                "source {source_post_id} already has an active {edge_type} arrow ({existing}); \
                 prune it first"
            )));
        }
    }

    // 3. Acyclic types: the target must not already reach the source over active edges. Filing
    //    and aliasing share one walk so a loop may use both steps in either order.
    if ACYCLIC_TYPES.contains(&edge_type) {
        let walk_types: &[&str] = if FILING_TYPES.contains(&edge_type) {
            FILING_TYPES
        } else {
            std::slice::from_ref(&edge_type)
        };
        let active = load_active_arrows(tx, walk_types, exclude_edge_id)?;
        if reaches(&active, target_post_id, source_post_id) {
            return Err(StoreError::EdgeConflict(format!(
                "this {edge_type} arrow would close a cycle: {target_post_id} already reaches \
                 {source_post_id}"
            )));
        }
    }

    Ok(())
}

/// Active `(edge_id, source, target)` rows of the given types in stable creation order.
fn load_active_arrows(
    tx: &Transaction<'_>,
    edge_types: &[&str],
    exclude_edge_id: Option<&str>,
) -> Result<Vec<(String, String, String)>, StoreError> {
    // `?1` is the excluded edge id; the types follow as `?2 ..`, numbered explicitly so the
    // placeholder order cannot drift from the binding order.
    let placeholders = (2..=edge_types.len() + 1)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT edge_id, source_post_id, target_post_id FROM post_edges \
         WHERE edge_id <> COALESCE(?1, '') \
           AND edge_type IN ({placeholders}) AND status <> 'pruned' \
         ORDER BY created_at, edge_id"
    );
    let mut bindings: Vec<rusqlite::types::Value> = vec![exclude_edge_id
        .map_or(rusqlite::types::Value::Null, |edge_id| {
            rusqlite::types::Value::from(edge_id.to_string())
        })];
    bindings.extend(
        edge_types
            .iter()
            .map(|edge_type| rusqlite::types::Value::from((*edge_type).to_string())),
    );
    let mut stmt = tx.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bindings.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Breadth-first walk over active Arrows: does `from` reach `to` following source -> target?
fn reaches(active: &[(String, String, String)], from: &str, to: &str) -> bool {
    let mut outgoing: HashMap<&str, Vec<&str>> = HashMap::new();
    for (_, source, target) in active {
        outgoing
            .entry(source.as_str())
            .or_default()
            .push(target.as_str());
    }
    let mut visited: HashSet<&str> = HashSet::from([from]);
    let mut queue: VecDeque<&str> = VecDeque::from([from]);
    while let Some(current) = queue.pop_front() {
        if current == to {
            return true;
        }
        if let Some(targets) = outgoing.get(current) {
            for target in targets {
                if visited.insert(target) {
                    queue.push_back(target);
                }
            }
        }
    }
    false
}
