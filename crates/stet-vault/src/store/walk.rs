//! Bounded, deterministic graph walk over active, exportable Arrows (the `walk` read).
//!
//! The walk is pure navigation: no ranking, no scoring. From the seeds it follows Arrows of the
//! requested types breadth-first, in the requested direction, up to `max_depth` hops, taking at
//! most `max_degree` Arrows per node (a hub cap) and returning at most `max_nodes` posts including
//! the seeds. A visited set terminates cycles; every reached post carries the path that first
//! reached it, so a caller can show *why* it was reached.
//!
//! **What is traversed.** Only active Arrows (`status <> 'pruned'`; only `canon` when
//! `include_proposed` is false) whose **both endpoints are exportable** — not pruned, not inside
//! the recursive `vault_only` closure — following [`super::queries::list_edges_for_export`]. A seed
//! that exists but is not exportable is dropped from the walk (counted), never returned; a seed
//! that does not exist is [`StoreError::PostNotFound`].
//!
//! **Determinism.** Everything is ordered: seeds in the given order, a node's Arrows by
//! (`canon` before `proposed`, `created_at`, `edge_id`), breadth-first by depth. The same vault
//! and parameters always produce the same nodes, edges, and paths.
//!
//! **Default vocabulary.** [`DEFAULT_WALK_EDGE_TYPES`] is the semantic Arrow set of the design
//! (filing, alias, answer, thread order, stance family). Margin/discourse verbs (`follows_up`,
//! `asks_about`, `suggests_edit`, `objects_to`) and anything else are followed only when named in
//! `edge_types`; `"all"` lifts the type filter.

use std::collections::{HashMap, VecDeque};

use rusqlite::Connection;

use super::error::StoreError;
use super::model::{EdgeStatus, Post, PostEdge};
use super::queries::{self, EXPORTABLE_CTE, PRIVATE_POST_CTE};

/// Arrows followed when `edge_types` is not given.
pub const DEFAULT_WALK_EDGE_TYPES: &[&str] = &[
    "subtag_of",
    "alias_of",
    "answers",
    "next",
    "supports",
    "contradicts",
    "depends_on",
    "synthesizes",
    "echoes",
];

/// The `edge_types` entry that lifts the type filter.
pub const ALL_EDGE_TYPES: &str = "all";

/// Most seeds one walk accepts.
pub const MAX_WALK_SEEDS: usize = 16;
/// Default / largest `max_depth`.
pub const DEFAULT_WALK_DEPTH: usize = 2;
pub const MAX_WALK_DEPTH: usize = 5;
/// Default / largest / smallest `max_nodes` (seeds included).
pub const DEFAULT_WALK_NODES: usize = 30;
pub const MAX_WALK_NODES: usize = 100;
/// Default / largest `max_degree` (Arrows considered per node, both directions together).
pub const DEFAULT_WALK_DEGREE: usize = 12;
pub const MAX_WALK_DEGREE: usize = 64;
/// Longest node title (characters).
pub const TITLE_CHARS: usize = 160;

/// Which end of an Arrow the walk follows from the current post.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalkDirection {
    /// Follow source → target.
    Out,
    /// Follow target → source.
    In,
    /// Follow both.
    Both,
}

impl WalkDirection {
    /// The locked TEXT value.
    pub const fn as_str(self) -> &'static str {
        match self {
            WalkDirection::Out => "out",
            WalkDirection::In => "in",
            WalkDirection::Both => "both",
        }
    }

    /// Parse `out` / `in` / `both`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "out" => Some(WalkDirection::Out),
            "in" => Some(WalkDirection::In),
            "both" => Some(WalkDirection::Both),
            _ => None,
        }
    }
}

/// One walk request.
#[derive(Clone, Debug, PartialEq)]
pub struct WalkParams {
    /// Non-empty list of post ids to start from (at most [`MAX_WALK_SEEDS`]).
    pub seed_ids: Vec<String>,
    /// Arrow types to follow. `None` uses [`DEFAULT_WALK_EDGE_TYPES`]; an entry equal to
    /// [`ALL_EDGE_TYPES`] follows every type.
    pub edge_types: Option<Vec<String>>,
    /// Direction of travel.
    pub direction: WalkDirection,
    /// Hops from a seed, `1..=MAX_WALK_DEPTH`.
    pub max_depth: usize,
    /// Posts returned including the seeds, `1..=MAX_WALK_NODES`.
    pub max_nodes: usize,
    /// Follow `proposed` Arrows too (default true). Pruned Arrows are never followed.
    pub include_proposed: bool,
    /// Arrows considered per node, `1..=MAX_WALK_DEGREE`.
    pub max_degree: usize,
}

impl WalkParams {
    /// Default parameters for `seed_ids`.
    pub fn new(seed_ids: Vec<String>) -> Self {
        WalkParams {
            seed_ids,
            edge_types: None,
            direction: WalkDirection::Both,
            max_depth: DEFAULT_WALK_DEPTH,
            max_nodes: DEFAULT_WALK_NODES,
            include_proposed: true,
            max_degree: DEFAULT_WALK_DEGREE,
        }
    }

    /// Whether `edge_types` contains [`ALL_EDGE_TYPES`].
    pub fn wants_all_edge_types(&self) -> bool {
        self.edge_types
            .as_ref()
            .is_some_and(|types| types.iter().any(|kind| kind == ALL_EDGE_TYPES))
    }

    /// Caller-input validation that needs no database.
    pub fn validate(&self) -> Result<(), StoreError> {
        if self.seed_ids.is_empty() {
            return Err(StoreError::InvalidInput(
                "walk needs at least one seed post id".into(),
            ));
        }
        if self.seed_ids.len() > MAX_WALK_SEEDS {
            return Err(StoreError::InvalidInput(format!(
                "walk accepts at most {MAX_WALK_SEEDS} seed post ids"
            )));
        }
        if self.seed_ids.iter().any(|seed| seed.trim().is_empty()) {
            return Err(StoreError::InvalidInput(
                "seed post ids must be non-blank strings".into(),
            ));
        }
        if !(1..=MAX_WALK_DEPTH).contains(&self.max_depth) {
            return Err(StoreError::InvalidInput(format!(
                "max_depth must be between 1 and {MAX_WALK_DEPTH}"
            )));
        }
        if !(1..=MAX_WALK_NODES).contains(&self.max_nodes) {
            return Err(StoreError::InvalidInput(format!(
                "max_nodes must be between 1 and {MAX_WALK_NODES}"
            )));
        }
        if !(1..=MAX_WALK_DEGREE).contains(&self.max_degree) {
            return Err(StoreError::InvalidInput(format!(
                "max_degree must be between 1 and {MAX_WALK_DEGREE}"
            )));
        }
        if let Some(types) = &self.edge_types {
            if types
                .iter()
                .any(|kind| kind.trim().is_empty() || kind.chars().count() > 64)
            {
                return Err(StoreError::InvalidInput(
                    "each edge_types entry must be 1 to 64 characters".into(),
                ));
            }
        }
        Ok(())
    }
}

/// One Arrow step of a path, always written in the direction of travel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalkHop {
    /// The post the step starts at.
    pub from: String,
    /// The post the step arrives at.
    pub to: String,
    /// The Arrow followed.
    pub edge_id: String,
    /// Its type.
    pub edge_type: String,
    /// Its standing (`proposed` is followed but labelled, never promoted to canon).
    pub status: EdgeStatus,
}

/// Why a reached post is in the result: the first path that reached it from a seed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalkPath {
    /// The reached post (a seed has `hops == []`).
    pub post_id: String,
    /// Number of Arrows from the seed.
    pub depth: usize,
    /// The Arrows, in travel order.
    pub hops: Vec<WalkHop>,
}

/// A reached post.
#[derive(Clone, Debug, PartialEq)]
pub struct WalkNode {
    /// The stored post row.
    pub post: Post,
    /// Hops from the nearest seed.
    pub depth: usize,
    /// Plain-text excerpt of the post's first node (empty when the post has no nodes).
    pub title: String,
    /// The Arrow that reached this post, `None` for seeds.
    pub via_edge_id: Option<String>,
}

/// Counters describing what the walk did and where it stopped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WalkStats {
    /// Exportable seeds the walk started from.
    pub seeds: usize,
    /// Seeds that exist but are pruned or inside a `vault_only` closure (dropped, not returned).
    pub dropped_seeds: usize,
    /// Posts returned, seeds included.
    pub nodes: usize,
    /// Arrows followed (the `edges` list).
    pub edges: usize,
    /// Active, exportable Arrows of the requested types the walk could choose from.
    pub candidates: usize,
    /// Largest `depth` among the returned posts.
    pub max_depth_reached: usize,
    /// True when the walk stopped because `max_nodes` was reached.
    pub truncated_by_nodes: bool,
    /// Arrows not considered because their node's `max_degree` was exhausted.
    pub skipped_by_degree: usize,
}

/// The walk result.
#[derive(Clone, Debug, PartialEq)]
pub struct WalkResult {
    /// Reached posts in discovery order (seeds first, breadth-first), at most `max_nodes`.
    pub nodes: Vec<WalkNode>,
    /// The Arrows followed, in discovery order.
    pub edges: Vec<PostEdge>,
    /// One path per returned post, same order as `nodes`.
    pub paths: Vec<WalkPath>,
    /// Counters.
    pub stats: WalkStats,
}

/// Active Arrows of the requested types and standing whose both endpoints are exportable, in
/// creation order.
pub(crate) fn load_active_edges(
    conn: &Connection,
    params: &WalkParams,
) -> Result<Vec<PostEdge>, StoreError> {
    let mut sql = format!(
        "{PRIVATE_POST_CTE}{EXPORTABLE_CTE} \
         SELECT e.edge_id, e.source_post_id, e.target_post_id, e.edge_type, e.author_pubkey, \
                e.rationale, e.status, e.created_at, e.anchor_node_id, e.data_json \
         FROM post_edges e \
         WHERE e.status <> 'pruned'"
    );
    let mut bindings: Vec<rusqlite::types::Value> = Vec::new();
    if !params.include_proposed {
        sql.push_str(" AND e.status = 'canon'");
    }
    if !params.wants_all_edge_types() {
        let types: Vec<&str> = params
            .edge_types
            .as_ref()
            .map(|types| types.iter().map(String::as_str).collect())
            .unwrap_or_else(|| DEFAULT_WALK_EDGE_TYPES.to_vec());
        let placeholders = (1..=types.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        sql.push_str(&format!(" AND e.edge_type IN ({placeholders})"));
        bindings.extend(
            types
                .into_iter()
                .map(|kind| rusqlite::types::Value::from(kind.to_string())),
        );
    }
    sql.push_str(
        " AND EXISTS (SELECT 1 FROM exportable x WHERE x.post_id = e.source_post_id) \
           AND EXISTS (SELECT 1 FROM exportable x WHERE x.post_id = e.target_post_id) \
         ORDER BY e.created_at, e.edge_id",
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bindings.iter()), |row| {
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
    drop(stmt);
    rows.into_iter()
        .map(|row| {
            let status = EdgeStatus::parse(&row.6)?;
            Ok(PostEdge {
                edge_id: row.0,
                source_post_id: row.1,
                target_post_id: row.2,
                edge_type: row.3,
                author_pubkey: row.4.try_into().map_err(|_| {
                    StoreError::InvalidStoredValue("post_edges.author_pubkey".into())
                })?,
                rationale: row.5,
                status,
                created_at: row.7,
                anchor_node_id: row.8,
                data_json: row.9,
            })
        })
        .collect()
}

/// The pure breadth-first traversal over an ordered edge list. `edges` must already be filtered
/// (type, standing, exportable endpoints); this only applies the bounds and the direction.
pub(crate) struct Traversal {
    /// Reached posts in discovery order.
    pub order: Vec<String>,
    /// First path per reached post.
    pub paths: HashMap<String, WalkPath>,
    /// Indices into `edges` of the Arrows followed, in discovery order.
    pub traversed: Vec<usize>,
    /// Counters (every field but `seeds` / `dropped_seeds` / `candidates`).
    pub stats: WalkStats,
}

pub(crate) fn traverse(
    edges: &[PostEdge],
    seeds: &[String],
    direction: WalkDirection,
    max_depth: usize,
    max_nodes: usize,
    max_degree: usize,
) -> Traversal {
    // Canon before proposed, then creation order: the stable order both the hub cap and the
    // breadth-first queue are built from.
    let mut sorted: Vec<usize> = (0..edges.len()).collect();
    sorted.sort_by(|left, right| {
        let (left, right) = (&edges[*left], &edges[*right]);
        (left.status != EdgeStatus::Canon)
            .cmp(&(right.status != EdgeStatus::Canon))
            .then_with(|| left.created_at.cmp(&right.created_at))
            .then_with(|| left.edge_id.cmp(&right.edge_id))
    });
    // post -> [(edge index, other post)] following only the requested direction.
    let mut adjacency: HashMap<&str, Vec<(usize, &str)>> = HashMap::new();
    for index in sorted {
        let edge = &edges[index];
        if direction != WalkDirection::In {
            adjacency
                .entry(edge.source_post_id.as_str())
                .or_default()
                .push((index, edge.target_post_id.as_str()));
        }
        if direction != WalkDirection::Out {
            adjacency
                .entry(edge.target_post_id.as_str())
                .or_default()
                .push((index, edge.source_post_id.as_str()));
        }
    }

    let mut order = Vec::new();
    let mut paths: HashMap<String, WalkPath> = HashMap::new();
    let mut traversed = Vec::new();
    let mut stats = WalkStats {
        seeds: seeds.len(),
        candidates: edges.len(),
        ..WalkStats::default()
    };
    let mut queue: VecDeque<String> = VecDeque::new();
    for seed in seeds {
        if paths.contains_key(seed) {
            continue;
        }
        paths.insert(
            seed.clone(),
            WalkPath {
                post_id: seed.clone(),
                depth: 0,
                hops: Vec::new(),
            },
        );
        order.push(seed.clone());
        queue.push_back(seed.clone());
    }
    stats.nodes = order.len();

    'outer: while let Some(current) = queue.pop_front() {
        let depth = paths[&current].depth;
        if depth >= max_depth {
            continue;
        }
        let Some(neighbours) = adjacency.get(current.as_str()) else {
            continue;
        };
        let mut considered = 0;
        for (index, other) in neighbours {
            if considered >= max_degree {
                stats.skipped_by_degree += 1;
                continue;
            }
            considered += 1;
            if paths.contains_key(*other) {
                continue;
            }
            if stats.nodes >= max_nodes {
                stats.truncated_by_nodes = true;
                break 'outer;
            }
            let edge = &edges[*index];
            let hops = paths[&current]
                .hops
                .iter()
                .cloned()
                .chain([WalkHop {
                    from: current.clone(),
                    to: (*other).to_string(),
                    edge_id: edge.edge_id.clone(),
                    edge_type: edge.edge_type.clone(),
                    status: edge.status,
                }])
                .collect();
            paths.insert(
                (*other).to_string(),
                WalkPath {
                    post_id: (*other).to_string(),
                    depth: depth + 1,
                    hops,
                },
            );
            order.push((*other).to_string());
            traversed.push(*index);
            stats.nodes += 1;
            stats.max_depth_reached = stats.max_depth_reached.max(depth + 1);
            queue.push_back((*other).to_string());
        }
    }
    stats.edges = traversed.len();
    Traversal {
        order,
        paths,
        traversed,
        stats,
    }
}

/// Run the walk inside the caller's read.
pub(crate) fn walk_in_conn(
    conn: &Connection,
    params: &WalkParams,
) -> Result<WalkResult, StoreError> {
    params.validate()?;
    let mut unique: Vec<String> = Vec::new();
    for seed in &params.seed_ids {
        if !queries::post_exists(conn, seed)? {
            return Err(StoreError::PostNotFound(seed.clone()));
        }
        if !unique.contains(seed) {
            unique.push(seed.clone());
        }
    }
    let seeds = queries::filter_exportable(conn, &unique)?;
    let edges = load_active_edges(conn, params)?;
    let traversal = traverse(
        &edges,
        &seeds,
        params.direction,
        params.max_depth,
        params.max_nodes,
        params.max_degree,
    );
    let posts = queries::get_posts_by_ids(conn, &traversal.order)?;
    let titles = queries::first_node_texts(conn, &traversal.order)?;
    let mut nodes = Vec::with_capacity(traversal.order.len());
    let mut paths = Vec::with_capacity(traversal.order.len());
    for post_id in &traversal.order {
        let post = posts.get(post_id).cloned().ok_or_else(|| {
            StoreError::Internal(format!("walked into post {post_id} which no longer exists"))
        })?;
        let path = traversal
            .paths
            .get(post_id)
            .ok_or_else(|| StoreError::Internal(format!("walked post {post_id} has no path")))?;
        let title = titles
            .get(post_id)
            .map(|(_, text)| super::search::excerpt(text, &[], TITLE_CHARS))
            .unwrap_or_default();
        nodes.push(WalkNode {
            post,
            depth: path.depth,
            title,
            via_edge_id: path.hops.last().map(|hop| hop.edge_id.clone()),
        });
        paths.push(path.clone());
    }
    let mut stats = traversal.stats;
    stats.dropped_seeds = unique.len() - seeds.len();
    Ok(WalkResult {
        nodes,
        edges: traversal
            .traversed
            .iter()
            .map(|index| edges[*index].clone())
            .collect(),
        paths,
        stats,
    })
}
