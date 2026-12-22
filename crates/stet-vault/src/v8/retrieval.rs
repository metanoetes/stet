//! Field retrieval over the v8 graph: three-way RRF entry, bi-temporal PPR, and local subgraphs.
//!
//! All queries run on the vault's single writer-owned connection. Candidate scoring itself lives
//! in the pure `crate::field` module. Every read applies the effective visibility gate, the prune
//! admission rule, `as_of` validity and the explicit abstention floor.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::field::ppr::{ppr, PprEdge, PprOptions};
use crate::field::rrf::{fuse, FuseOptions, Route, RouteCandidate, RouteList, RouteRank};
use crate::store::{DurableAck, StoreError};

use super::embedding::{
    cosine_similarity, hash_embedding_384, is_zero_vector, vector_blob, vector_from_blob,
    EMBEDDING_DIM,
};
use super::model::{Arrow, ArrowRole, ArrowStatus, ArrowType, ArrowWitness, Node, NodeKind};
use super::{row_to_node, Vault};

/// Cosine floor a `nodes_vec` candidate must clear to enter the vector route, inclusive.
///
/// sqlite-vec ranks by L2 distance, which only orders candidates; it says nothing about whether a
/// candidate is *about* the query (an orthogonal vector sits at distance `sqrt(2)`, which a
/// `1/(1+d)` mapping would still report as ~0.41 similarity). So the route recomputes the true
/// cosine and drops anything below this floor before fusion. `0.25` admits a single shared
/// token in a document of up to ~13 tokens under the hash embedder and the usual range of a
/// small semantic model's related-text similarities, while unrelated text (cosine ≈ 0) never
/// reaches RRF.
pub const VECTOR_MIN_SIMILARITY: f64 = 0.25;

const READABLE_JOIN: &str = "JOIN node_effective_visibility ev ON ev.node_id = n.id";
const READABLE_PREDICATE: &str = "\
     ev.effective_visibility <> 'vault_only' \
     AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
     AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
     AND NOT EXISTS ( \
       SELECT 1 FROM arrows prune_a \
       WHERE prune_a.source_id = n.id AND prune_a.role = 'causal' \
         AND prune_a.type = 'replies_to' AND prune_a.status = 'pruned' \
     )";

const NODE_READ_COLUMNS: &str = "\
     n.id, n.kind, n.author_pubkey, n.author_role, n.parent_id, n.span_start, n.span_end, \
     n.content, n.visibility, n.publish_after, n.meta_json, n.created_at, n.author_sig, \
     n.local_meta_json";

/// Input to `search_field`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchFieldRequest {
    /// Full-text query; non-blank, at most 4096 characters.
    pub query: String,
    /// Optional kind filter.
    #[serde(default)]
    pub kinds: Option<Vec<NodeKind>>,
    /// Point-in-time bound. Nodes created after this are excluded.
    #[serde(default)]
    pub as_of: Option<i64>,
    /// Minimum normalized fused score, inclusive. Default 0.20.
    #[serde(default)]
    pub min_score: Option<f64>,
    /// Maximum returned hits, 1..=100. Default 10.
    #[serde(default)]
    pub limit: Option<usize>,
    /// A precomputed query vector. MCP does not accept this field; hosts may supply a local model
    /// embedding. When absent the deterministic local hash embedding is used.
    #[serde(default, skip_serializing)]
    pub query_embedding: Option<Vec<f32>>,
}

/// One route's rank/similarity for a returned candidate.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchRouteRank {
    /// `bm25`, `vector`, or `meme`.
    pub route: String,
    /// One-based rank in that route.
    pub rank: usize,
    /// Normalized route similarity in [0,1].
    pub similarity: f64,
}

/// One search result.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchHit {
    /// The immutable node payload.
    pub node: Node,
    /// Normalized weighted RRF score.
    pub score: f64,
    /// Best per-route similarity.
    pub confidence: f64,
    /// Per-route evidence.
    pub routes: Vec<SearchRouteRank>,
}

/// Result of `search_field`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchFieldResult {
    /// Fused hits, best first.
    pub items: Vec<SearchHit>,
    /// True when no hit cleared the floor (or no route had a usable candidate).
    pub abstained: bool,
    /// Applied point-in-time bound.
    pub as_of: i64,
    /// Applied score floor.
    pub min_score: f64,
    /// Applied result cap.
    pub limit: usize,
    /// Candidates considered across all three routes before the floor/limit.
    pub candidate_count: usize,
    /// Number of full-text terms after query tokenization.
    pub terms: usize,
}

/// Input to `walk_arrows`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WalkArrowsRequest {
    /// Content-node seeds. One to sixteen; duplicates are ignored.
    pub seed_ids: Vec<String>,
    /// Optional role filter.
    #[serde(default)]
    pub roles: Option<Vec<ArrowRole>>,
    /// Optional type filter.
    #[serde(default)]
    pub types: Option<Vec<ArrowType>>,
    /// Point-in-time bound.
    #[serde(default)]
    pub as_of: Option<i64>,
    /// Absolute PPR-mass floor, inclusive. Default 0.01.
    #[serde(default)]
    pub min_score: Option<f64>,
    /// Maximum returned content nodes, 1..=100. Default 30.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// A shortest seed-to-result path over active arrows.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WalkPath {
    /// Node ids in order from seed to result.
    pub node_ids: Vec<String>,
    /// Arrow ids used between consecutive node ids.
    pub arrow_ids: Vec<String>,
}

/// One PPR result node.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WalkNode {
    /// Immutable node payload.
    pub node: Node,
    /// Personalized PageRank mass.
    pub score: f64,
    /// Deterministic shortest path from a seed (a seeded node has empty paths).
    pub path: WalkPath,
}

/// Result of `walk_arrows`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WalkArrowsResult {
    /// PPR nodes that cleared the floor, best first.
    pub nodes: Vec<WalkNode>,
    /// The active arrows used by those shortest paths.
    pub arrows: Vec<Arrow>,
    /// Witness rows for those arrows.
    pub witnesses: Vec<ArrowWitness>,
    /// True when no node cleared the floor or no seed survived.
    pub abstained: bool,
    /// Applied point-in-time bound.
    pub as_of: i64,
    /// Applied PPR mass floor.
    pub min_score: f64,
    /// Number of requested seeds that were missing, hidden or pruned.
    pub dropped_seeds: usize,
    /// PPR iterations executed.
    pub iterations: usize,
    /// Final L1 iteration delta.
    pub delta: f64,
}

/// One arrow in a node's local graph.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubgraphArrow {
    /// The Arrow row.
    pub arrow: Arrow,
    /// `out`, `in`, or `witness` when this node asserts the relation but is not an endpoint.
    pub direction: String,
    /// Witness rows for this arrow.
    pub witnesses: Vec<ArrowWitness>,
}

/// Local directional meme-graph for one node.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeSubgraph {
    /// The content node.
    pub node: Node,
    /// Arrows incident to or witnessed by the node (only visible endpoints retained).
    pub arrows: Vec<SubgraphArrow>,
    /// Distinct UTC session days present in the returned witnesses.
    pub session_days: Vec<String>,
}

fn is_hex64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn query_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    for ch in query.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() || ch == '_' {
            current.push(ch);
        } else if !current.is_empty() {
            let term = std::mem::take(&mut current);
            if !terms.contains(&term) {
                terms.push(term);
            }
            if terms.len() == 32 {
                break;
            }
        }
    }
    if terms.len() < 32 && !current.is_empty() && !terms.contains(&current) {
        terms.push(current);
    }
    terms
}

fn fts_expression(terms: &[String]) -> Option<String> {
    if terms.is_empty() {
        return None;
    }
    Some(
        terms
            .iter()
            .map(|term| {
                let safe: String = term
                    .chars()
                    .filter(|ch| ch.is_alphanumeric() || *ch == '_')
                    .collect();
                format!("\"{safe}\"")
            })
            .collect::<Vec<_>>()
            .join(" OR "),
    )
}

fn bm25_similarity(bm25: f64) -> f64 {
    if !bm25.is_finite() {
        return 0.0;
    }
    // FTS5 bm25() is more negative for better matches.
    let x = (-bm25).max(0.0);
    (x / (1.0 + x)).clamp(0.0, 1.0)
}

fn readable_nodes(conn: &Connection, as_of: i64) -> Result<BTreeMap<String, Node>, StoreError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {NODE_READ_COLUMNS} FROM nodes n {READABLE_JOIN} \
         WHERE {READABLE_PREDICATE} AND n.created_at <= ?1 \
         ORDER BY n.created_at, n.id"
    ))?;
    let rows = stmt.query_map(params![as_of], row_to_node)?;
    let mut map = BTreeMap::new();
    for row in rows {
        let node = row?;
        map.insert(node.id.clone(), node);
    }
    Ok(map)
}

fn kinds_filter(kinds: &Option<Vec<NodeKind>>) -> Option<BTreeSet<String>> {
    kinds
        .as_ref()
        .map(|values| values.iter().map(|kind| kind.as_str().to_owned()).collect())
}

fn allows_kind(filter: &Option<BTreeSet<String>>, kind: NodeKind) -> bool {
    filter
        .as_ref()
        .map(|set| set.contains(kind.as_str()))
        .unwrap_or(true)
}

fn active_arrows(conn: &Connection, as_of: i64) -> Result<Vec<Arrow>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, source_id, target_id, role, type, votes, weight, canon_hits, ghost_hits, \
                author_pubkey, status, valid_from, valid_until, meta_json, created_at, author_sig \
         FROM arrows \
         WHERE valid_from <= ?1 AND (valid_until IS NULL OR valid_until > ?1) \
           AND status <> 'pruned' AND weight > 0 \
         ORDER BY id",
    )?;
    let rows = stmt.query_map(params![as_of], super::row_to_arrow)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Raw KNN neighbours from `nodes_vec` as `(node_id, stored vector)`, nearest first.
fn knn_rows(
    conn: &Connection,
    query_vector: &[f32],
    pool: usize,
) -> Result<Vec<(String, [f32; EMBEDDING_DIM])>, StoreError> {
    if is_zero_vector(query_vector) {
        return Ok(Vec::new());
    }
    let blob = vector_blob(query_vector).map_err(StoreError::InvalidInput)?;
    let mut stmt = conn
        .prepare("SELECT node_id, embedding FROM nodes_vec WHERE embedding MATCH ?1 AND k = ?2")?;
    let rows = stmt.query_map(params![blob, pool as i64], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, stored) = row?;
        match vector_from_blob(&stored) {
            Some(vector) => out.push((id, vector)),
            None => {
                return Err(StoreError::Internal(format!(
                    "nodes_vec row {id} is not a {EMBEDDING_DIM}-f32 blob"
                )))
            }
        }
    }
    Ok(out)
}

/// Vector-route candidates: the KNN neighbours whose true cosine with the query clears
/// [`VECTOR_MIN_SIMILARITY`], as `(node_id, cosine)`.
fn vector_candidates(
    conn: &Connection,
    query_vector: &[f32],
    pool: usize,
) -> Result<Vec<(String, f64)>, StoreError> {
    Ok(knn_rows(conn, query_vector, pool)?
        .into_iter()
        .filter_map(|(id, stored)| {
            let cosine = cosine_similarity(query_vector, &stored);
            (cosine >= VECTOR_MIN_SIMILARITY).then_some((id, cosine.max(0.0)))
        })
        .collect())
}

/// `(id, content)` of every node that has no `nodes_vec` row, in id order. `nodes_vec` is a vec0
/// virtual table, so the set difference is done in Rust rather than as a join the planner cannot
/// push down; content is fetched only for the (normally zero) missing ids.
pub(crate) fn nodes_missing_vectors(
    conn: &Connection,
) -> Result<Vec<(String, String)>, StoreError> {
    let indexed: BTreeSet<String> = {
        let mut stmt = conn.prepare("SELECT node_id FROM nodes_vec")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
    };
    let mut missing = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT id FROM nodes ORDER BY id")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for id in rows {
            let id = id?;
            if !indexed.contains(&id) {
                missing.push(id);
            }
        }
    }
    let mut out = Vec::with_capacity(missing.len());
    let mut stmt = conn.prepare("SELECT content FROM nodes WHERE id = ?1")?;
    for id in missing {
        let content = stmt.query_row(params![id], |row| row.get::<_, String>(0))?;
        out.push((id, content));
    }
    Ok(out)
}

/// Write the deterministic local embedding of one node's content into `nodes_vec` (replacing any
/// previous row). Wordless content has no direction and is left unindexed: the vector route is
/// simply unavailable for that node. Returns whether a row was written.
///
/// Pure index maintenance for the writer: call it inside the node's own transaction so a fresh
/// node is reachable through the vector route without a manual `upsert_embedding`. A host
/// embedder still overrides the result through [`Vault::upsert_embedding`].
pub(crate) fn index_node_vector(
    conn: &Connection,
    node_id: &str,
    content: &str,
) -> Result<bool, StoreError> {
    let vector = hash_embedding_384(content);
    if is_zero_vector(&vector) {
        return Ok(false);
    }
    let blob = vector_blob(&vector).map_err(StoreError::Internal)?;
    conn.execute("DELETE FROM nodes_vec WHERE node_id = ?1", params![node_id])?;
    conn.execute(
        "INSERT INTO nodes_vec(node_id, embedding) VALUES (?1, ?2)",
        params![node_id, blob],
    )?;
    Ok(true)
}

/// Auto-populate `nodes_vec` for every node that has no vector yet, in one transaction on the
/// writer-owned connection. Nodes inserted or migrated before a vector existed become reachable
/// through the vector route at the next search; an explicit `upsert_embedding` row is never
/// touched. Returns the number of vectors written.
fn backfill_vectors(conn: &Connection) -> Result<usize, StoreError> {
    let missing = nodes_missing_vectors(conn)?;
    if missing.is_empty() {
        return Ok(0);
    }
    // `read` jobs own the connection exclusively on the writer thread; `unchecked_transaction`
    // is the way to group the derived-index writes from a `&Connection` into one commit.
    let tx = conn.unchecked_transaction()?;
    let mut written = 0usize;
    for (id, content) in &missing {
        if index_node_vector(&tx, id, content)? {
            written += 1;
        }
    }
    tx.commit()?;
    Ok(written)
}

fn meme_candidates(
    conn: &Connection,
    terms: &[String],
    visible: &BTreeMap<String, Node>,
    kinds: &Option<BTreeSet<String>>,
    as_of: i64,
) -> Result<Vec<(String, f64)>, StoreError> {
    let Some(expr) = fts_expression(terms) else {
        return Ok(Vec::new());
    };
    // Find meme nodes by full text, then content nodes tagged with one of them.
    let mut stmt = conn.prepare(
        "SELECT id, bm25(nodes_fts) FROM nodes_fts \
         WHERE nodes_fts MATCH ?1 ORDER BY bm25(nodes_fts) LIMIT 32",
    )?;
    let rows = stmt.query_map(params![expr], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
    })?;
    let mut memes: BTreeMap<String, f64> = BTreeMap::new();
    for row in rows {
        let (id, bm) = row?;
        if let Some(node) = visible.get(&id) {
            if node.kind == NodeKind::Meme {
                memes.insert(id, bm25_similarity(bm));
            }
        }
    }
    if memes.is_empty() {
        return Ok(Vec::new());
    }

    let arrows = active_arrows(conn, as_of)?;
    let mut candidates: BTreeMap<String, f64> = BTreeMap::new();
    for (meme_id, similarity) in &memes {
        if allows_kind(kinds, NodeKind::Meme) {
            let entry = candidates.entry(meme_id.clone()).or_insert(0.0);
            *entry = entry.max(*similarity);
        }
    }
    for arrow in arrows {
        if arrow.arrow_type != ArrowType::TaggedWith
            || arrow.role != ArrowRole::Associative
            || arrow.status == ArrowStatus::Pruned
        {
            continue;
        }
        let Some(similarity) = memes.get(&arrow.target_id) else {
            continue;
        };
        let Some(source) = visible.get(&arrow.source_id) else {
            continue;
        };
        if !allows_kind(kinds, source.kind) {
            continue;
        }
        let entry = candidates.entry(source.id.clone()).or_insert(0.0);
        *entry = entry.max(0.8 * *similarity);
    }
    Ok(candidates.into_iter().collect())
}

fn sorted_candidates(mut values: Vec<(String, f64)>) -> Vec<RouteCandidate> {
    values.retain(|(_, similarity)| similarity.is_finite() && *similarity > 0.0);
    values.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    values
        .into_iter()
        .map(|(id, similarity)| RouteCandidate { id, similarity })
        .collect()
}

impl Vault {
    /// Store (or replace) one node's 384-d vector. This is a derived index write, separate from
    /// the node transaction and safe to call from a background embed worker. It is the override
    /// path: nodes are indexed automatically with the local hash embedding (on migration and at
    /// the next search), and a host embedder replaces that row here.
    pub fn upsert_embedding(
        &self,
        node_id: &str,
        vector: &[f32],
    ) -> Result<DurableAck, StoreError> {
        if vector.len() != EMBEDDING_DIM {
            return Err(StoreError::InvalidInput(format!(
                "embedding must contain {EMBEDDING_DIM} dimensions"
            )));
        }
        let blob = vector_blob(vector).map_err(StoreError::InvalidInput)?;
        let node_id = node_id.to_owned();
        self.writer.write(move |tx| {
            let exists: Option<String> = tx
                .query_row(
                    "SELECT id FROM nodes WHERE id = ?1",
                    params![node_id],
                    |row| row.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Err(StoreError::PostNotFound(node_id.clone()));
            }
            tx.execute("DELETE FROM nodes_vec WHERE node_id = ?1", params![node_id])?;
            tx.execute(
                "INSERT INTO nodes_vec(node_id, embedding) VALUES (?1, ?2)",
                params![node_id, blob],
            )?;
            Ok(())
        })
    }

    /// Three-way entry recall (BM25 + sqlite-vec KNN + active meme tags), RRF and abstention.
    pub fn search_field(
        &self,
        request: SearchFieldRequest,
    ) -> Result<SearchFieldResult, StoreError> {
        if request.query.trim().is_empty() {
            return Err(StoreError::InvalidInput("query must not be blank".into()));
        }
        if request.query.chars().count() > 4096 {
            return Err(StoreError::InvalidInput(
                "query must be at most 4096 characters".into(),
            ));
        }
        let limit = request.limit.unwrap_or(10);
        if !(1..=100).contains(&limit) {
            return Err(StoreError::InvalidInput("limit must be in 1..=100".into()));
        }
        let min_score = request.min_score.unwrap_or(0.20);
        if !(min_score.is_finite() && (0.0..=1.0).contains(&min_score)) {
            return Err(StoreError::InvalidInput(
                "min_score must be in [0,1]".into(),
            ));
        }
        let as_of = request.as_of.unwrap_or_else(super::now_ms);
        let terms = query_terms(&request.query);
        let query_vector = request
            .query_embedding
            .clone()
            .unwrap_or_else(|| hash_embedding_384(&request.query).to_vec());
        if query_vector.len() != EMBEDDING_DIM {
            return Err(StoreError::InvalidInput(format!(
                "query_embedding must contain {EMBEDDING_DIM} dimensions"
            )));
        }
        let kind_filter = kinds_filter(&request.kinds);
        let limit_for_query = limit.max(1);

        self.writer.read(move |conn| {
            backfill_vectors(conn)?;
            let visible = readable_nodes(conn, as_of)?;
            let pool = (limit_for_query * 8).max(64);

            let mut bm25_list = Vec::new();
            if let Some(expr) = fts_expression(&terms) {
                let mut stmt = conn.prepare(
                    "SELECT id, bm25(nodes_fts) FROM nodes_fts \
                     WHERE nodes_fts MATCH ?1 ORDER BY bm25(nodes_fts) LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![expr, pool as i64], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
                })?;
                for row in rows {
                    let (id, bm) = row?;
                    if let Some(node) = visible.get(&id) {
                        if allows_kind(&kind_filter, node.kind) {
                            bm25_list.push((id, bm25_similarity(bm)));
                        }
                    }
                }
            }

            let vector = vector_candidates(conn, &query_vector, (limit_for_query * 8).max(128))?
                .into_iter()
                .filter(|(id, _)| {
                    visible
                        .get(id)
                        .is_some_and(|n| allows_kind(&kind_filter, n.kind))
                })
                .collect();
            let meme = meme_candidates(conn, &terms, &visible, &kind_filter, as_of)?;
            let routes = vec![
                RouteList {
                    route: Route::Bm25,
                    candidates: sorted_candidates(bm25_list),
                },
                RouteList {
                    route: Route::Vector,
                    candidates: sorted_candidates(vector),
                },
                RouteList {
                    route: Route::Meme,
                    candidates: sorted_candidates(meme),
                },
            ];
            let options = FuseOptions {
                k: 60.0,
                bm25_weight: 1.0,
                vector_weight: 1.0,
                meme_weight: 0.75,
                min_score,
                limit,
            };
            let fused = fuse(&routes, &options);
            let items = fused
                .items
                .into_iter()
                .filter_map(|item| {
                    let node = visible.get(&item.id)?.clone();
                    if !allows_kind(&kind_filter, node.kind) {
                        return None;
                    }
                    Some(SearchHit {
                        node,
                        score: item.score,
                        confidence: item.confidence,
                        routes: item
                            .routes
                            .into_iter()
                            .map(
                                |RouteRank {
                                     route,
                                     rank,
                                     similarity,
                                 }| SearchRouteRank {
                                    route: route.as_str().to_owned(),
                                    rank,
                                    similarity,
                                },
                            )
                            .collect(),
                    })
                })
                .collect::<Vec<_>>();
            Ok(SearchFieldResult {
                abstained: items.is_empty(),
                items,
                as_of,
                min_score,
                limit,
                candidate_count: fused.candidate_count,
                terms: terms.len(),
            })
        })
    }

    /// Bi-temporal personalized PageRank traversal over active arrows.
    pub fn walk_arrows(&self, request: WalkArrowsRequest) -> Result<WalkArrowsResult, StoreError> {
        if request.seed_ids.is_empty() || request.seed_ids.len() > 16 {
            return Err(StoreError::InvalidInput(
                "seed_ids must contain between 1 and 16 ids".into(),
            ));
        }
        let limit = request.limit.unwrap_or(30);
        if !(1..=100).contains(&limit) {
            return Err(StoreError::InvalidInput("limit must be 1..=100".into()));
        }
        let min_score = request.min_score.unwrap_or(0.01);
        if !(min_score.is_finite() && (0.0..=1.0).contains(&min_score)) {
            return Err(StoreError::InvalidInput(
                "min_score must be in [0,1]".into(),
            ));
        }
        let as_of = request.as_of.unwrap_or_else(super::now_ms);
        let role_filter: Option<BTreeSet<String>> = request
            .roles
            .as_ref()
            .map(|roles| roles.iter().map(|role| role.as_str().to_owned()).collect());
        let type_filter: Option<BTreeSet<String>> = request
            .types
            .as_ref()
            .map(|types| types.iter().map(|kind| kind.as_str().to_owned()).collect());
        let seed_ids = request.seed_ids.clone();

        self.writer.read(move |conn| {
            let visible = readable_nodes(conn, as_of)?;
            let mut seen = BTreeSet::new();
            let mut seeds = Vec::new();
            let mut dropped_seeds = 0usize;
            for seed in &seed_ids {
                if !seen.insert(seed.clone()) {
                    continue;
                }
                if visible.contains_key(seed) {
                    seeds.push(seed.clone());
                } else {
                    dropped_seeds += 1;
                }
            }
            if seeds.is_empty() {
                return Ok(empty_walk(as_of, min_score, dropped_seeds));
            }

            let all_arrows = active_arrows(conn, as_of)?;
            let endpoints: Vec<(String, String, String)> = all_arrows
                .iter()
                .map(|arrow| {
                    (
                        arrow.id.clone(),
                        arrow.source_id.clone(),
                        arrow.target_id.clone(),
                    )
                })
                .collect();
            let visible_arrow_ids = visible_arrow_ids(&endpoints, &visible);
            let filtered_arrows: Vec<Arrow> = all_arrows
                .into_iter()
                .filter(|arrow| {
                    visible_arrow_ids.contains(&arrow.id)
                        && role_filter
                            .as_ref()
                            .map(|set| set.contains(arrow.role.as_str()))
                            .unwrap_or(true)
                        && type_filter
                            .as_ref()
                            .map(|set| set.contains(arrow.arrow_type.as_str()))
                            .unwrap_or(true)
                })
                .collect();

            let edges: Vec<PprEdge> = filtered_arrows
                .iter()
                .map(|arrow| PprEdge {
                    source: arrow.source_id.clone(),
                    target: arrow.target_id.clone(),
                    weight: arrow.weight,
                })
                .collect();
            let result = ppr(
                &seeds,
                &edges,
                &PprOptions {
                    alpha: 0.85,
                    tolerance: 1e-10,
                    max_iterations: 100,
                    min_mass: min_score,
                    limit,
                },
            )
            .map_err(|error| StoreError::Internal(error.to_string()))?;

            let adjacency = adjacency_from_arrows(&filtered_arrows);
            let paths = shortest_paths(&seeds, &adjacency);
            let mut node_items = Vec::new();
            let mut used_arrow_ids = BTreeSet::new();
            for entry in &result.items {
                let Some(node) = visible.get(&entry.id) else {
                    continue;
                };
                let path = paths
                    .get(&entry.id)
                    .map(|(nodes, arrows)| WalkPath {
                        node_ids: nodes.clone(),
                        arrow_ids: arrows.clone(),
                    })
                    .unwrap_or_else(|| WalkPath {
                        node_ids: vec![entry.id.clone()],
                        arrow_ids: Vec::new(),
                    });
                used_arrow_ids.extend(path.arrow_ids.iter().cloned());
                node_items.push(WalkNode {
                    node: node.clone(),
                    score: entry.score,
                    path,
                });
            }
            let arrows: Vec<Arrow> = filtered_arrows
                .into_iter()
                .filter(|arrow| used_arrow_ids.contains(&arrow.id))
                .collect();
            let arrow_id_set: BTreeSet<String> = arrows.iter().map(|a| a.id.clone()).collect();
            let witnesses = load_witnesses(conn, &arrow_id_set)?;
            Ok(WalkArrowsResult {
                abstained: node_items.is_empty(),
                as_of,
                min_score,
                dropped_seeds,
                nodes: node_items,
                arrows,
                witnesses,
                iterations: result.iterations,
                delta: result.delta,
            })
        })
    }

    /// Reconstruct one visible node's local directional graph from witnesses and incident arrows.
    pub fn get_node_subgraph(&self, node_id: &str) -> Result<Option<NodeSubgraph>, StoreError> {
        let node_id = node_id.to_owned();
        self.writer.read(move |conn| {
            let visible = readable_nodes(conn, super::now_ms())?;
            let Some(node) = visible.get(&node_id).cloned() else {
                return Ok(None);
            };
            let witness_rows = {
                let mut stmt = conn.prepare(
                    "SELECT content_node_id, arrow_id, survived, session_day, created_at \
                     FROM arrow_witnesses WHERE content_node_id = ?1 ORDER BY arrow_id",
                )?;
                let rows = stmt.query_map(params![node_id], |row| {
                    Ok(ArrowWitness {
                        content_node_id: row.get(0)?,
                        arrow_id: row.get(1)?,
                        survived: row.get::<_, i64>(2)? != 0,
                        session_day: row.get(3)?,
                        created_at: row.get(4)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut arrows = BTreeMap::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT id, source_id, target_id, role, type, votes, weight, canon_hits, \
                            ghost_hits, author_pubkey, status, valid_from, valid_until, \
                            meta_json, created_at, author_sig \
                     FROM arrows WHERE source_id = ?1 OR target_id = ?1 \
                     ORDER BY created_at, id",
                )?;
                let rows = stmt.query_map(params![node_id], super::row_to_arrow)?;
                for row in rows {
                    let arrow = row?;
                    arrows.insert(arrow.id.clone(), arrow);
                }
            }
            for witness in &witness_rows {
                if arrows.contains_key(&witness.arrow_id) {
                    continue;
                }
                if let Some(arrow) = super::arrow_in_tx(conn, &witness.arrow_id)? {
                    arrows.insert(arrow.id.clone(), arrow);
                }
            }

            let all_node_ids: BTreeSet<String> = {
                let mut stmt = conn.prepare("SELECT id FROM nodes")?;
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
            };
            let endpoints: Vec<(String, String, String)> = {
                let mut stmt = conn.prepare("SELECT id, source_id, target_id FROM arrows")?;
                let rows = stmt.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let visible_arrow_ids = visible_arrow_ids(&endpoints, &visible);
            // Remove arrows whose direct other node endpoint is hidden.
            let retained: Vec<Arrow> = arrows
                .into_values()
                .filter(|arrow| {
                    [&arrow.source_id, &arrow.target_id]
                        .into_iter()
                        .filter(|endpoint| *endpoint != &node.id)
                        .all(|endpoint| match all_node_ids.contains(endpoint) {
                            true => visible.contains_key(endpoint),
                            false => visible_arrow_ids.contains(endpoint),
                        })
                })
                .collect();

            let retained_ids: BTreeSet<String> =
                retained.iter().map(|arrow| arrow.id.clone()).collect();
            let all_witnesses = load_witnesses(conn, &retained_ids)?;
            let mut witness_by_arrow: BTreeMap<String, Vec<ArrowWitness>> = BTreeMap::new();
            for witness in all_witnesses {
                witness_by_arrow
                    .entry(witness.arrow_id.clone())
                    .or_default()
                    .push(witness);
            }
            let mut session_days: BTreeSet<String> = BTreeSet::new();
            let mut out = Vec::new();
            for arrow in retained {
                let direction = if arrow.source_id == node.id {
                    "out"
                } else if arrow.target_id == node.id {
                    "in"
                } else {
                    "witness"
                };
                let witnesses = witness_by_arrow.remove(&arrow.id).unwrap_or_default();
                session_days.extend(witnesses.iter().map(|w| w.session_day.clone()));
                out.push(SubgraphArrow {
                    arrow,
                    direction: direction.to_owned(),
                    witnesses,
                });
            }
            Ok(Some(NodeSubgraph {
                node,
                arrows: out,
                session_days: session_days.into_iter().collect(),
            }))
        })
    }
}

/// The visible Arrow closure. Starting from every candidate Arrow, repeatedly drop an Arrow
/// whose direct endpoint is neither a visible node nor another still-visible Arrow. This is the
/// greatest fixed point, so Arrow→Arrow rings attached to visible nodes survive while any chain
/// that reaches a hidden node (e.g. a vault_only node) is removed in full.
fn visible_arrow_ids(
    arrows: &[(String, String, String)],
    visible: &BTreeMap<String, Node>,
) -> BTreeSet<String> {
    let mut candidates: BTreeMap<String, (String, String)> = arrows
        .iter()
        .map(|(id, source, target)| (id.clone(), (source.clone(), target.clone())))
        .collect();
    loop {
        let ids: BTreeSet<String> = candidates.keys().cloned().collect();
        let before = candidates.len();
        candidates.retain(|id, (source, target)| {
            id != source
                && id != target
                && (visible.contains_key(source) || ids.contains(source))
                && (visible.contains_key(target) || ids.contains(target))
        });
        if candidates.len() == before {
            break;
        }
    }
    candidates.into_keys().collect()
}

fn empty_walk(as_of: i64, min_score: f64, dropped_seeds: usize) -> WalkArrowsResult {
    WalkArrowsResult {
        nodes: Vec::new(),
        arrows: Vec::new(),
        witnesses: Vec::new(),
        abstained: true,
        as_of,
        min_score,
        dropped_seeds,
        iterations: 0,
        delta: 0.0,
    }
}

fn adjacency_from_arrows(arrows: &[Arrow]) -> BTreeMap<String, Vec<(String, String)>> {
    let mut adjacency: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for arrow in arrows {
        adjacency
            .entry(arrow.source_id.clone())
            .or_default()
            .push((arrow.target_id.clone(), arrow.id.clone()));
        adjacency
            .entry(arrow.target_id.clone())
            .or_default()
            .push((arrow.source_id.clone(), arrow.id.clone()));
    }
    for neighbours in adjacency.values_mut() {
        neighbours.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        neighbours.dedup();
    }
    adjacency
}

type PathEntry = (Vec<String>, Vec<String>);

fn shortest_paths(
    seeds: &[String],
    adjacency: &BTreeMap<String, Vec<(String, String)>>,
) -> BTreeMap<String, PathEntry> {
    let mut queue = VecDeque::new();
    let mut paths: BTreeMap<String, PathEntry> = BTreeMap::new();
    for seed in seeds {
        paths
            .entry(seed.clone())
            .or_insert_with(|| (vec![seed.clone()], Vec::new()));
        queue.push_back(seed.clone());
    }
    while let Some(node) = queue.pop_front() {
        let current = paths.get(&node).cloned().unwrap_or_default();
        if let Some(neighbours) = adjacency.get(&node) {
            for (next, arrow_id) in neighbours {
                if paths.contains_key(next) {
                    continue;
                }
                let mut node_ids = current.0.clone();
                node_ids.push(next.clone());
                let mut arrow_ids = current.1.clone();
                arrow_ids.push(arrow_id.clone());
                paths.insert(next.clone(), (node_ids, arrow_ids));
                queue.push_back(next.clone());
            }
        }
    }
    paths
}

fn load_witnesses(
    conn: &Connection,
    arrow_ids: &BTreeSet<String>,
) -> Result<Vec<ArrowWitness>, StoreError> {
    if arrow_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT w.content_node_id, w.arrow_id, w.survived, w.session_day, w.created_at \
         FROM arrow_witnesses w \
         JOIN nodes n ON n.id = w.content_node_id \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE ev.effective_visibility <> 'vault_only' \
           AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
           AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
         ORDER BY w.arrow_id, w.content_node_id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(ArrowWitness {
            content_node_id: row.get(0)?,
            arrow_id: row.get(1)?,
            survived: row.get::<_, i64>(2)? != 0,
            session_day: row.get(3)?,
            created_at: row.get(4)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        let witness = row?;
        if arrow_ids.contains(&witness.arrow_id) {
            out.push(witness);
        }
    }
    Ok(out)
}

#[allow(dead_code)]
fn _same_hex(text: &str) -> bool {
    is_hex64(text)
}
