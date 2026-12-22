//! Read queries shared by public reads and the write transaction's own authorization checks.

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension};

use super::error::StoreError;
use super::model::{
    Actor, ActorKind, BurstRow, CloseReason, EdgeStatus, EdgeVoteTally, EdgeWalkTally, NodeKind,
    Post, PostChange, PostEdge, PostNode, PostRole, PostSnapshot, PulseBatchRow, Visibility,
};

type ActorRaw = (Vec<u8>, String, String, Option<Vec<u8>>, i64);
type PostRaw = (
    String,
    Option<String>,
    Vec<u8>,
    String,
    String,
    i64,
    i64,
    String,
    Option<String>,
    String,
    Option<String>,
    String,
);
type EdgeRaw = (
    String,
    String,
    String,
    String,
    Vec<u8>,
    String,
    String,
    i64,
    Option<String>,
    String,
);

fn array32(blob: Vec<u8>, what: &str) -> Result<[u8; 32], StoreError> {
    let len = blob.len();
    blob.try_into()
        .map_err(|_| StoreError::InvalidStoredValue(format!("{what} must be 32 bytes, got {len}")))
}

/// Build a [`Post`] from the `posts` column order every query below selects.
fn post_from_raw(raw: PostRaw) -> Result<Post, StoreError> {
    let (
        post_id,
        parent,
        author,
        board,
        visibility,
        vault_only,
        created_at,
        role,
        canonical_key,
        data_json,
        source_ref,
        source_meta_json,
    ) = raw;
    Ok(Post {
        post_id,
        parent_post_id: parent,
        author_pubkey: array32(author, "posts.author_pubkey")?,
        board,
        visibility: Visibility::parse(&visibility)?,
        vault_only: vault_only != 0,
        created_at,
        role: PostRole::parse(&role)?,
        canonical_key,
        data_json,
        source_ref,
        source_meta_json,
    })
}

/// Build a [`PostEdge`] from the `post_edges` column order every query below selects.
fn edge_from_raw(raw: EdgeRaw) -> Result<PostEdge, StoreError> {
    let (
        edge_id,
        source,
        target,
        edge_type,
        author,
        rationale,
        status,
        created_at,
        anchor_node_id,
        data_json,
    ) = raw;
    Ok(PostEdge {
        edge_id,
        source_post_id: source,
        target_post_id: target,
        edge_type,
        author_pubkey: array32(author, "post_edges.author_pubkey")?,
        rationale,
        status: EdgeStatus::parse(&status)?,
        anchor_node_id,
        data_json,
        created_at,
    })
}

pub(crate) fn get_actor(conn: &Connection, pubkey: &[u8; 32]) -> Result<Option<Actor>, StoreError> {
    let raw: Option<ActorRaw> = conn
        .query_row(
            "SELECT pubkey, kind, label, parent_pubkey, created_at FROM actors WHERE pubkey = ?1",
            params![pubkey.as_slice()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    match raw {
        None => Ok(None),
        Some((pk, kind, label, parent, created_at)) => Ok(Some(Actor {
            pubkey: array32(pk, "actors.pubkey")?,
            kind: ActorKind::parse(&kind)?,
            label,
            parent_pubkey: match parent {
                None => None,
                Some(blob) => Some(array32(blob, "actors.parent_pubkey")?),
            },
            created_at,
        })),
    }
}

pub(crate) fn actor_kind(
    conn: &Connection,
    pubkey: &[u8; 32],
) -> Result<Option<ActorKind>, StoreError> {
    let kind: Option<String> = conn
        .query_row(
            "SELECT kind FROM actors WHERE pubkey = ?1",
            params![pubkey.as_slice()],
            |row| row.get(0),
        )
        .optional()?;
    kind.map(|value| ActorKind::parse(&value)).transpose()
}

pub(crate) fn list_actors(conn: &Connection) -> Result<Vec<Actor>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT pubkey, kind, label, parent_pubkey, created_at FROM actors ORDER BY created_at, pubkey",
    )?;
    let raws = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<Vec<u8>>>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    raws.into_iter()
        .map(|(pk, kind, label, parent, created_at)| {
            Ok(Actor {
                pubkey: array32(pk, "actors.pubkey")?,
                kind: ActorKind::parse(&kind)?,
                label,
                parent_pubkey: match parent {
                    None => None,
                    Some(blob) => Some(array32(blob, "actors.parent_pubkey")?),
                },
                created_at,
            })
        })
        .collect()
}

pub(crate) fn get_post(conn: &Connection, post_id: &str) -> Result<Option<Post>, StoreError> {
    let raw: Option<PostRaw> = conn
        .query_row(
            "SELECT post_id, parent_post_id, author_pubkey, board, visibility, vault_only, created_at, \
                    role, canonical_key, data_json, source_ref, source_meta_json \
             FROM posts WHERE post_id = ?1",
            params![post_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get(10)?,
                    row.get(11)?,
                ))
            },
        )
        .optional()?;
    raw.map(post_from_raw).transpose()
}

pub(crate) fn list_posts(conn: &Connection) -> Result<Vec<Post>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT post_id, parent_post_id, author_pubkey, board, visibility, vault_only, created_at, \
                role, canonical_key, data_json, source_ref, source_meta_json \
         FROM posts ORDER BY created_at, post_id",
    )?;
    let raws = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, String>(11)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    raws.into_iter().map(post_from_raw).collect()
}

pub(crate) fn post_exists(conn: &Connection, post_id: &str) -> Result<bool, StoreError> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM posts WHERE post_id = ?1",
            params![post_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Look up the post carrying an external origin (`posts.source_ref`, unique when set).
pub(crate) fn get_post_by_source_ref(
    conn: &Connection,
    source_ref: &str,
) -> Result<Option<Post>, StoreError> {
    let raw: Option<PostRaw> = conn
        .query_row(
            "SELECT post_id, parent_post_id, author_pubkey, board, visibility, vault_only, created_at, \
                    role, canonical_key, data_json, source_ref, source_meta_json \
             FROM posts WHERE source_ref = ?1",
            params![source_ref],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get(10)?,
                    row.get(11)?,
                ))
            },
        )
        .optional()?;
    raw.map(post_from_raw).transpose()
}

pub(crate) fn get_edge(conn: &Connection, edge_id: &str) -> Result<Option<PostEdge>, StoreError> {
    let raw: Option<EdgeRaw> = conn
        .query_row(
            "SELECT edge_id, source_post_id, target_post_id, edge_type, author_pubkey, rationale, status, \
                    created_at, anchor_node_id, data_json \
             FROM post_edges WHERE edge_id = ?1",
            params![edge_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                ))
            },
        )
        .optional()?;
    raw.map(edge_from_raw).transpose()
}

pub(crate) fn list_edges(conn: &Connection) -> Result<Vec<PostEdge>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT edge_id, source_post_id, target_post_id, edge_type, author_pubkey, rationale, status, \
                created_at, anchor_node_id, data_json \
         FROM post_edges ORDER BY created_at, edge_id",
    )?;
    let raws = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Vec<u8>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, String>(9)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    raws.into_iter().map(edge_from_raw).collect()
}

/// The posts an export or agent surface may see, in creation order.
///
/// `private_post` is the recursive `vault_only` closure walked downwards (every private root and
/// every descendant); a post is exportable when it is neither in that set nor pruned. This is the
/// list form of `get_post_for_export` and the gate the agent-facing `agentState` RPC uses.
pub(crate) fn list_posts_for_export(conn: &Connection) -> Result<Vec<Post>, StoreError> {
    let mut stmt = conn.prepare(&format!(
        "{PRIVATE_POST_CTE} \
         SELECT post_id, parent_post_id, author_pubkey, board, visibility, vault_only, created_at, \
                role, canonical_key, data_json, source_ref, source_meta_json \
         FROM posts p \
         WHERE p.visibility <> 'pruned' \
           AND NOT EXISTS (SELECT 1 FROM private_post private WHERE private.post_id = p.post_id) \
         ORDER BY p.created_at, p.post_id"
    ))?;
    let raws = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, String>(11)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    raws.into_iter().map(post_from_raw).collect()
}

/// The Arrows an export or agent surface may see, in creation order.
///
/// Both endpoints must be exportable posts ([`list_posts_for_export`]); an Arrow touching a
/// private or pruned post is dropped entirely so its id, rationale, and anchor cannot be used to
/// reach hidden content. The Arrow's own `status` is kept as stored.
pub(crate) fn list_edges_for_export(conn: &Connection) -> Result<Vec<PostEdge>, StoreError> {
    let mut stmt = conn.prepare(&format!(
        "{PRIVATE_POST_CTE}{EXPORTABLE_CTE} \
         SELECT e.edge_id, e.source_post_id, e.target_post_id, e.edge_type, e.author_pubkey, \
                e.rationale, e.status, e.created_at, e.anchor_node_id, e.data_json \
         FROM post_edges e \
         WHERE EXISTS (SELECT 1 FROM exportable x WHERE x.post_id = e.source_post_id) \
           AND EXISTS (SELECT 1 FROM exportable x WHERE x.post_id = e.target_post_id) \
         ORDER BY e.created_at, e.edge_id"
    ))?;
    let raws = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Vec<u8>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, String>(9)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    raws.into_iter().map(edge_from_raw).collect()
}

/// `WITH RECURSIVE private_post(...)`: every post that is `vault_only` or descends from one.
pub(super) const PRIVATE_POST_CTE: &str = "WITH RECURSIVE private_post(post_id) AS ( \
     SELECT post_id FROM posts WHERE vault_only = 1 \
     UNION \
     SELECT p.post_id FROM posts p JOIN private_post private ON p.parent_post_id = private.post_id \
   )";

/// `exportable(post_id)`: the posts an export or agent surface may see — not pruned and outside
/// the recursive `vault_only` closure. Meant to follow [`PRIVATE_POST_CTE`] in the same statement.
pub(super) const EXPORTABLE_CTE: &str = ", exportable(post_id) AS ( \
     SELECT p.post_id FROM posts p \
     WHERE p.visibility <> 'pruned' \
       AND NOT EXISTS (SELECT 1 FROM private_post private WHERE private.post_id = p.post_id) \
   )";

/// SQLite's default host-parameter limit is 32766; keep `IN (...)` lists well below it.
const QUERY_PARAM_CHUNK: usize = 500;

/// The exportable subset of `post_ids`, in the caller's order, without duplicates.
pub(super) fn filter_exportable(
    conn: &Connection,
    post_ids: &[String],
) -> Result<Vec<String>, StoreError> {
    let mut seen = std::collections::HashSet::new();
    let unique: Vec<&String> = post_ids.iter().filter(|id| seen.insert(*id)).collect();
    let mut exportable = std::collections::HashSet::new();
    for chunk in unique.chunks(QUERY_PARAM_CHUNK) {
        let placeholders = (1..=chunk.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut stmt = conn.prepare(&format!(
            "{PRIVATE_POST_CTE} \
             SELECT p.post_id FROM posts p \
             WHERE p.post_id IN ({placeholders}) \
               AND p.visibility <> 'pruned' \
               AND NOT EXISTS (SELECT 1 FROM private_post private WHERE private.post_id = p.post_id)"
        ))?;
        let found = stmt
            .query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                row.get::<_, String>(0)
            })?
            .collect::<Result<std::collections::HashSet<String>, _>>()?;
        exportable.extend(found);
    }
    Ok(unique
        .iter()
        .filter(|id| exportable.contains(**id))
        .map(|id| (**id).clone())
        .collect())
}

/// The stored rows of `post_ids` (existing or not), keyed by id.
pub(super) fn get_posts_by_ids(
    conn: &Connection,
    post_ids: &[String],
) -> Result<HashMap<String, Post>, StoreError> {
    let mut posts = HashMap::new();
    for chunk in post_ids.chunks(QUERY_PARAM_CHUNK) {
        let placeholders = (1..=chunk.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut stmt = conn.prepare(&format!(
            "SELECT post_id, parent_post_id, author_pubkey, board, visibility, vault_only, created_at, \
                    role, canonical_key, data_json, source_ref, source_meta_json \
             FROM posts WHERE post_id IN ({placeholders})"
        ))?;
        let raws = stmt
            .query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, Option<String>>(10)?,
                    row.get::<_, String>(11)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for raw in raws {
            let post = post_from_raw(raw)?;
            posts.insert(post.post_id.clone(), post);
        }
    }
    Ok(posts)
}

/// For each of `post_ids`, the `(node_id, text)` of its lowest-ordinal node, if it has one.
pub(super) fn first_node_texts(
    conn: &Connection,
    post_ids: &[String],
) -> Result<HashMap<String, (String, String)>, StoreError> {
    let mut first: HashMap<String, (i64, String, String)> = HashMap::new();
    for chunk in post_ids.chunks(QUERY_PARAM_CHUNK) {
        let placeholders = (1..=chunk.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut stmt = conn.prepare(&format!(
            "SELECT post_id, node_id, ordinal, text FROM post_nodes WHERE post_id IN ({placeholders})"
        ))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (post_id, node_id, ordinal, text) in rows {
            match first.get_mut(&post_id) {
                None => {
                    first.insert(post_id, (ordinal, node_id, text));
                }
                Some(entry) => {
                    if (ordinal, &node_id) < (entry.0, &entry.1) {
                        *entry = (ordinal, node_id, text);
                    }
                }
            }
        }
    }
    Ok(first
        .into_iter()
        .map(|(post_id, (_, node_id, text))| (post_id, (node_id, text)))
        .collect())
}

/// Aggregated human signals on one Arrow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EdgeStats {
    /// `up - down` over `edge_votes`.
    pub vote_score: i64,
    /// Every recorded clickthrough in `edge_walks`.
    pub walks: i64,
}

/// Vote and walk tallies for `edge_ids` (edges without any row are absent from the map).
pub(super) fn edge_stats(
    conn: &Connection,
    edge_ids: &[String],
) -> Result<HashMap<String, EdgeStats>, StoreError> {
    let mut stats: HashMap<String, EdgeStats> = HashMap::new();
    for chunk in edge_ids.chunks(QUERY_PARAM_CHUNK) {
        let placeholders = (1..=chunk.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut stmt = conn.prepare(&format!(
            "SELECT edge_id, COALESCE(SUM(value), 0) FROM edge_votes WHERE edge_id IN ({placeholders}) \
             GROUP BY edge_id"
        ))?;
        let votes = stmt
            .query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (edge_id, score) in votes {
            stats.entry(edge_id).or_default().vote_score = score;
        }
        let mut stmt = conn.prepare(&format!(
            "SELECT edge_id, COUNT(*) FROM edge_walks WHERE edge_id IN ({placeholders}) GROUP BY edge_id"
        ))?;
        let walks = stmt
            .query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (edge_id, total) in walks {
            stats.entry(edge_id).or_default().walks = total;
        }
    }
    Ok(stats)
}

pub(crate) fn edge_vote_tally(
    conn: &Connection,
    edge_id: &str,
    viewer: &[u8; 32],
) -> Result<EdgeVoteTally, StoreError> {
    let (up, down, mine): (i64, i64, i64) = conn.query_row(
        "SELECT \
           COALESCE(SUM(CASE WHEN value = 1 THEN 1 ELSE 0 END), 0), \
           COALESCE(SUM(CASE WHEN value = -1 THEN 1 ELSE 0 END), 0), \
           COALESCE(SUM(CASE WHEN actor_pubkey = ?2 THEN value ELSE 0 END), 0) \
         FROM edge_votes WHERE edge_id = ?1",
        params![edge_id, viewer.as_slice()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    Ok(EdgeVoteTally {
        up,
        down,
        score: up - down,
        mine,
    })
}

pub(crate) fn edge_walk_tally(
    conn: &Connection,
    edge_id: &str,
) -> Result<EdgeWalkTally, StoreError> {
    let (outbound, inbound, total): (i64, i64, i64) = conn.query_row(
        "SELECT \
           COALESCE(SUM(CASE WHEN direction = 'out' THEN 1 ELSE 0 END), 0), \
           COALESCE(SUM(CASE WHEN direction = 'in' THEN 1 ELSE 0 END), 0), \
           COUNT(*) \
         FROM edge_walks WHERE edge_id = ?1",
        params![edge_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    Ok(EdgeWalkTally {
        outbound,
        inbound,
        total,
    })
}

pub(crate) fn list_changes(
    conn: &Connection,
    post_id: &str,
    after_tx_id: Option<i64>,
) -> Result<Vec<PostChange>, StoreError> {
    let after = after_tx_id.unwrap_or(i64::MIN);
    let mut stmt = conn.prepare(
        "SELECT tx_id, post_id, author_pubkey, change_hash, heads_json, change_bytes, created_at \
         FROM post_changes WHERE post_id = ?1 AND tx_id > ?2 ORDER BY tx_id",
    )?;
    let raws = stmt
        .query_map(params![post_id, after], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, Vec<u8>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Vec<u8>>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    raws.into_iter()
        .map(
            |(tx_id, post_id, author, change_hash, heads_json, change_bytes, created_at)| {
                Ok(PostChange {
                    tx_id,
                    post_id,
                    author_pubkey: array32(author, "post_changes.author_pubkey")?,
                    change_hash: array32(change_hash, "post_changes.change_hash")?,
                    heads_json,
                    change_bytes,
                    created_at,
                })
            },
        )
        .collect()
}

pub(crate) fn max_tx_id(conn: &Connection, post_id: &str) -> Result<Option<i64>, StoreError> {
    let value: Option<i64> = conn.query_row(
        "SELECT MAX(tx_id) FROM post_changes WHERE post_id = ?1",
        params![post_id],
        |row| row.get(0),
    )?;
    Ok(value)
}

/// The post's first change (`MIN(tx_id)`), the one an import or a host `createPost` wrote.
pub(crate) fn first_tx_id(conn: &Connection, post_id: &str) -> Result<Option<i64>, StoreError> {
    let value: Option<i64> = conn.query_row(
        "SELECT MIN(tx_id) FROM post_changes WHERE post_id = ?1",
        params![post_id],
        |row| row.get(0),
    )?;
    Ok(value)
}

pub(crate) fn change_post_id(conn: &Connection, tx_id: i64) -> Result<Option<String>, StoreError> {
    let post_id: Option<String> = conn
        .query_row(
            "SELECT post_id FROM post_changes WHERE tx_id = ?1",
            params![tx_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(post_id)
}

pub(crate) fn list_nodes(conn: &Connection, post_id: &str) -> Result<Vec<PostNode>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT post_id, node_id, ordinal, kind, text, attribution_json, tx_id \
         FROM post_nodes WHERE post_id = ?1 ORDER BY ordinal, node_id",
    )?;
    let raws = stmt
        .query_map(params![post_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    raws.into_iter()
        .map(
            |(post_id, node_id, ordinal, kind, text, attribution_json, tx_id)| {
                Ok(PostNode {
                    post_id,
                    node_id,
                    ordinal,
                    kind: NodeKind::parse(&kind)?,
                    text,
                    attribution_json,
                    tx_id,
                })
            },
        )
        .collect()
}

pub(crate) fn get_snapshot(
    conn: &Connection,
    post_id: &str,
) -> Result<Option<PostSnapshot>, StoreError> {
    let raw: Option<(String, i64, Vec<u8>, i64)> = conn
        .query_row(
            "SELECT post_id, tx_id, bytes, created_at FROM post_snapshots WHERE post_id = ?1",
            params![post_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    Ok(raw.map(|(post_id, tx_id, bytes, created_at)| PostSnapshot {
        post_id,
        tx_id,
        bytes,
        created_at,
    }))
}

pub(crate) fn list_pulse_batches(
    conn: &Connection,
    post_id: &str,
) -> Result<Vec<PulseBatchRow>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT batch_id, post_id, session_id, batch_seq, schema, payload, received_at \
         FROM pulse_batches WHERE post_id = ?1 ORDER BY batch_id",
    )?;
    let rows = stmt
        .query_map(params![post_id], |row| {
            Ok(PulseBatchRow {
                batch_id: row.get(0)?,
                post_id: row.get(1)?,
                session_id: row.get(2)?,
                batch_seq: row.get(3)?,
                schema: row.get(4)?,
                payload: row.get(5)?,
                received_at: row.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub(crate) fn list_bursts(conn: &Connection, post_id: &str) -> Result<Vec<BurstRow>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT burst_id, post_id, node_id, tx_first, tx_last, t_start_hw_us, t_end_hw_us, \
                close_reason, high_friction, snapshot_json, created_at \
         FROM bursts WHERE post_id = ?1 ORDER BY burst_id",
    )?;
    let raws = stmt
        .query_map(params![post_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, i64>(10)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    raws.into_iter()
        .map(
            |(
                burst_id,
                post_id,
                node_id,
                tx_first,
                tx_last,
                t_start_hw_us,
                t_end_hw_us,
                close_reason,
                high_friction,
                snapshot_json,
                created_at,
            )| {
                Ok(BurstRow {
                    burst_id,
                    post_id,
                    node_id,
                    tx_first,
                    tx_last,
                    t_start_hw_us,
                    t_end_hw_us,
                    close_reason: CloseReason::parse(&close_reason)?,
                    high_friction: high_friction != 0,
                    snapshot_json,
                    created_at,
                })
            },
        )
        .collect()
}
