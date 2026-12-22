//! Context packet assembly (the `buildContext` read), the retrieval call the future context
//! provider will use. Nothing here injects anything into a model; it returns a plain-text packet
//! plus a structured breakdown.
//!
//! Flow (design synthesis 2026-12-22 §5):
//!
//! 1. **Search.** `query` → [`super::search`] over the export-filtered FTS index, top
//!    `candidate_limit` nodes by bm25.
//! 2. **Seeds.** Explicit `seed_ids` first (exportable ones only), then posts from the search in
//!    hit order while `score >= top * SEED_RELATIVE_FLOOR`, until [`MAX_CONTEXT_SEEDS`] seeds. A
//!    query without a hit seeds nothing. There is no absolute bm25 floor on purpose: FTS5 clamps
//!    the idf of a term that appears in half or more of the nodes to ~0, so an absolute floor
//!    would abstain on exactly the term a small or single-topic vault is about.
//! 3. **Expansion.** [`super::walk`] from the seeds over the default semantic Arrow set, both
//!    directions, [`EXPANSION_DEPTH`] hops, at most [`EXPANSION_NODES`] posts and
//!    [`EXPANSION_DEGREE`] Arrows per node.
//! 4. **Rank.** `score = 1.0·text + 0.8·graph + 0.1·recency + bonus` where
//!    `graph = 0.6^hops · Π relation_weight · Π standing` (canon 1.0, proposed 0.65 — a proposed
//!    Arrow is followed and labelled, never treated as proven), `recency = 1 / (1 + age / 180 d)`
//!    and `bonus` (votes + walks on the Arrow that reached the post) is hard-capped at 0.1. A post
//!    reached only through a chain of **more than two** proposed Arrows in a row is dropped (no
//!    proposed → proposed chaining beyond two); with the default depth of two that rule is idle
//!    and every such path is simply weighted `0.65²` and labelled.
//! 5. **Select.** Highest-scoring excerpts first while they fit `token_budget`
//!    ([`search::estimate_tokens`], four characters per token); an item never exceeds the budget
//!    (its excerpt is shortened when it is the first one), later items that do not fit are
//!    skipped and counted.
//!
//! With neither a query nor seeds, or with no hit and no exportable seed, the result is an
//! **empty packet** (`""`, no items) rather than an error. `now_ms` is a parameter so tests are
//! deterministic; the host passes its clock.

use std::collections::HashMap;

use rusqlite::Connection;

use super::error::StoreError;
use super::model::{EdgeStatus, PostRole};
use super::queries;
use super::search::{self, estimate_tokens, excerpt, SearchHit, SearchResult};
use super::walk::{self, WalkDirection, WalkParams, WalkPath};

/// Default `token_budget`.
pub const DEFAULT_TOKEN_BUDGET: usize = 1200;
/// Smallest / largest accepted `token_budget`.
pub const MIN_TOKEN_BUDGET: usize = 200;
pub const MAX_TOKEN_BUDGET: usize = 4000;
/// Posts seeded from the search (explicit seeds do not count against this).
pub const MAX_CONTEXT_SEEDS: usize = 4;
/// Most explicit `seed_ids` honoured.
pub const MAX_EXPLICIT_SEEDS: usize = 8;
/// Default / largest search result considered.
pub const DEFAULT_CANDIDATES: usize = 24;
pub const MAX_CANDIDATES: usize = 100;
/// Expansion bounds (global node cap 40 per the design).
pub const EXPANSION_NODES: usize = 40;
/// Default expansion depth (hops from a seed) and its largest accepted value.
pub const EXPANSION_DEPTH: usize = 2;
pub const MAX_EXPANSION_DEPTH: usize = 3;
pub const EXPANSION_DEGREE: usize = 8;
/// A path made of more than this many proposed Arrows in a row is dropped.
pub const PROPOSED_CHAIN_LIMIT: usize = 2;
/// Longest excerpt inside a packet item, in characters.
pub const MAX_ITEM_CHARS: usize = 600;

/// Score decay per hop.
pub const HOP_DECAY: f64 = 0.6;
/// Standing multiplier: a human-canonised Arrow vs a bot proposal.
pub const STANDING_CANON: f64 = 1.0;
pub const STANDING_PROPOSED: f64 = 0.65;
/// Weights of the four score terms.
pub const WEIGHT_TEXT: f64 = 1.0;
pub const WEIGHT_GRAPH: f64 = 0.8;
pub const WEIGHT_RECENCY: f64 = 0.1;
/// Recency half-life, in milliseconds (180 days).
pub const RECENCY_HALF_LIFE_MS: f64 = 180.0 * 86_400_000.0;
/// Vote / walk bonus per unit and its hard cap.
pub const BONUS_PER_VOTE: f64 = 0.02;
pub const BONUS_PER_WALK: f64 = 0.01;
pub const BONUS_CAP: f64 = 0.1;
/// A search seed must score at least this fraction of the top hit.
pub const SEED_RELATIVE_FLOOR: f64 = 0.5;
/// Token estimate reserved for each item's header line on top of the block itself.
const ITEM_OVERHEAD_TOKENS: usize = 18;
/// Longest `query` echoed in the packet header, in characters.
const QUERY_ATTR_CHARS: usize = 200;

/// Relation weight of an Arrow type on a path (unlisted types are 0.5).
pub fn relation_weight(edge_type: &str) -> f64 {
    match edge_type {
        "answers" => 1.0,
        "subtag_of" | "alias_of" => 0.85,
        "synthesizes" => 0.8,
        "supports" | "contradicts" => 0.7,
        "depends_on" => 0.6,
        "next" => 0.5,
        "echoes" => 0.4,
        _ => 0.5,
    }
}

/// One context request.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextParams {
    /// Free text; tokenised like `search`. `None` or blank means "no query" (seeds only).
    pub query: Option<String>,
    /// Posts to seed the expansion from directly.
    pub seed_ids: Vec<String>,
    /// Packet budget, `MIN_TOKEN_BUDGET..=MAX_TOKEN_BUDGET`.
    pub token_budget: usize,
    /// Follow `proposed` Arrows during expansion (default true).
    pub include_proposed: bool,
    /// Clock for recency, epoch ms. A parameter so scoring is deterministic.
    pub now_ms: i64,
    /// Search hits considered, `1..=MAX_CANDIDATES`.
    pub candidate_limit: usize,
    /// Hops from a seed during expansion, `1..=MAX_EXPANSION_DEPTH` (default 2).
    pub expansion_depth: usize,
}

impl Default for ContextParams {
    fn default() -> Self {
        ContextParams {
            query: None,
            seed_ids: Vec::new(),
            token_budget: DEFAULT_TOKEN_BUDGET,
            include_proposed: true,
            now_ms: 0,
            candidate_limit: DEFAULT_CANDIDATES,
            expansion_depth: EXPANSION_DEPTH,
        }
    }
}

impl ContextParams {
    /// Caller-input validation that needs no database.
    pub fn validate(&self) -> Result<(), StoreError> {
        if let Some(query) = &self.query {
            if !query.trim().is_empty() {
                search::validate_query(query)?;
            }
        }
        if !(MIN_TOKEN_BUDGET..=MAX_TOKEN_BUDGET).contains(&self.token_budget) {
            return Err(StoreError::InvalidInput(format!(
                "token_budget must be between {MIN_TOKEN_BUDGET} and {MAX_TOKEN_BUDGET}"
            )));
        }
        if !(1..=MAX_CANDIDATES).contains(&self.candidate_limit) {
            return Err(StoreError::InvalidInput(format!(
                "candidate_limit must be between 1 and {MAX_CANDIDATES}"
            )));
        }
        if !(1..=MAX_EXPANSION_DEPTH).contains(&self.expansion_depth) {
            return Err(StoreError::InvalidInput(format!(
                "expansion_depth must be between 1 and {MAX_EXPANSION_DEPTH}"
            )));
        }
        Ok(())
    }
}

/// One selected excerpt.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextItem {
    /// Cited as `post_id#node_id`.
    pub post_id: String,
    /// The node the excerpt comes from.
    pub node_id: String,
    /// Post role facet.
    pub role: PostRole,
    /// Post board.
    pub board: String,
    /// The excerpt: plain text, one line, at most [`MAX_ITEM_CHARS`] characters.
    pub excerpt: String,
    /// Ranking score (see the module docs).
    pub score: f64,
    /// Arrows from the nearest seed.
    pub hop: usize,
    /// Compact why-shown trace.
    pub why: String,
    /// Standing of the Arrow that reached the post (`None` for seeds). `Proposed` is labelled, not
    /// promoted.
    pub standing: Option<EdgeStatus>,
    /// Estimated tokens of this item's block in the packet.
    pub tokens: usize,
}

/// Counters and drop counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContextStats {
    /// Estimated tokens of the whole packet (always `<= budget`).
    pub tokens: usize,
    /// The budget in force.
    pub budget: usize,
    /// Search hits considered.
    pub candidates: usize,
    /// Seeds the expansion started from.
    pub seeds: usize,
    /// Explicit seeds dropped because they are pruned or `vault_only`.
    pub dropped_seeds: usize,
    /// Posts reached by the expansion.
    pub nodes: usize,
    /// Largest hop among the selected items.
    pub max_hop: usize,
    /// Selected items.
    pub items: usize,
    /// Candidates that did not fit the budget.
    pub dropped_budget: usize,
    /// Posts reached only through two or more proposed Arrows in a row.
    pub dropped_proposed_chain: usize,
    /// Reached posts without any node text to quote.
    pub dropped_no_text: usize,
}

/// The assembled packet.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextPacket {
    /// Plain text (XML-like wrapper, escaped text). Empty when nothing qualified.
    pub packet: String,
    /// The selected excerpts, best first.
    pub items: Vec<ContextItem>,
    /// Counters.
    pub stats: ContextStats,
}

struct Candidate {
    post_id: String,
    node_id: String,
    excerpt: String,
    role: PostRole,
    board: String,
    score: f64,
    depth: usize,
    why: String,
    standing: Option<EdgeStatus>,
}

/// Assemble the packet inside the caller's read.
pub(crate) fn build_in_conn(
    conn: &Connection,
    params: &ContextParams,
) -> Result<ContextPacket, StoreError> {
    params.validate()?;
    let mut stats = ContextStats {
        budget: params.token_budget,
        ..ContextStats::default()
    };

    // 1. Search.
    let searched: SearchResult = match &params.query {
        Some(query) if !query.trim().is_empty() => {
            search::search_in_conn(conn, query, params.candidate_limit)?
        }
        _ => SearchResult {
            hits: Vec::new(),
            total: 0,
            terms: Vec::new(),
        },
    };
    stats.candidates = searched.hits.len();
    let mut best: HashMap<&str, &SearchHit> = HashMap::new();
    for hit in &searched.hits {
        best.entry(hit.post_id.as_str()).or_insert(hit);
    }

    // 2. Seeds: explicit first, then search hits close to the top. A query with no hit seeds
    //    nothing; there is deliberately no absolute bm25 floor (FTS5 clamps the idf of a term that
    //    appears in half or more of the nodes, so an absolute floor would abstain on exactly the
    //    term a small or single-topic vault is about).
    let mut explicit: Vec<String> = Vec::new();
    for seed in params.seed_ids.iter().take(MAX_EXPLICIT_SEEDS) {
        if !queries::post_exists(conn, seed)? {
            return Err(StoreError::PostNotFound(seed.clone()));
        }
        if !explicit.contains(seed) {
            explicit.push(seed.clone());
        }
    }
    let mut seeds = queries::filter_exportable(conn, &explicit)?;
    stats.dropped_seeds = explicit.len() - seeds.len();
    if let Some(top) = searched.hits.first() {
        for hit in &searched.hits {
            if seeds.len() >= MAX_CONTEXT_SEEDS {
                break;
            }
            if hit.score < top.score * SEED_RELATIVE_FLOOR {
                break;
            }
            if !seeds.iter().any(|seed| seed == &hit.post_id) {
                seeds.push(hit.post_id.clone());
            }
        }
    }
    stats.seeds = seeds.len();
    let mut packet = ContextPacket {
        packet: String::new(),
        items: Vec::new(),
        stats,
    };
    if seeds.is_empty() {
        return Ok(packet);
    }

    // 3. Expansion.
    let walk_params = WalkParams {
        seed_ids: seeds.clone(),
        edge_types: None,
        direction: WalkDirection::Both,
        max_depth: params.expansion_depth,
        max_nodes: EXPANSION_NODES,
        include_proposed: params.include_proposed,
        max_degree: EXPANSION_DEGREE,
    };
    let walked = walk::walk_in_conn(conn, &walk_params)?;
    packet.stats.nodes = walked.nodes.len();
    let edge_ids: Vec<String> = walked
        .edges
        .iter()
        .map(|edge| edge.edge_id.clone())
        .collect();
    let edge_stats = queries::edge_stats(conn, &edge_ids)?;
    let reached: Vec<String> = walked
        .paths
        .iter()
        .map(|path| path.post_id.clone())
        .collect();
    let first_nodes = queries::first_node_texts(conn, &reached)?;

    // 4. Rank every reached post.
    let mut candidates: Vec<Candidate> = Vec::new();
    for (node, path) in walked.nodes.iter().zip(&walked.paths) {
        // Proposed -> proposed chaining stops at two: a claim resting on three unreviewed
        // proposals in a row is not evidence. Shorter proposed chains are kept, labelled, and
        // weighted by the standing product below.
        if path.depth > PROPOSED_CHAIN_LIMIT
            && path
                .hops
                .iter()
                .all(|hop| hop.status == EdgeStatus::Proposed)
        {
            packet.stats.dropped_proposed_chain += 1;
            continue;
        }
        let hit = best.get(node.post.post_id.as_str()).copied();
        let text_score = hit.map_or(0.0, |hit| hit.score);
        let mut graph = HOP_DECAY.powf(path.depth as f64);
        for hop in &path.hops {
            graph *= relation_weight(&hop.edge_type)
                * if hop.status == EdgeStatus::Canon {
                    STANDING_CANON
                } else {
                    STANDING_PROPOSED
                };
        }
        let age_ms = (params.now_ms - node.post.created_at).max(0) as f64;
        let recency = 1.0 / (1.0 + age_ms / RECENCY_HALF_LIFE_MS);
        let bonus = path
            .hops
            .last()
            .and_then(|hop| edge_stats.get(&hop.edge_id))
            .map_or(0.0, |stats: &queries::EdgeStats| {
                (BONUS_PER_VOTE * stats.vote_score.max(0) as f64
                    + BONUS_PER_WALK * stats.walks as f64)
                    .min(BONUS_CAP)
            });
        let score =
            WEIGHT_TEXT * text_score + WEIGHT_GRAPH * graph + WEIGHT_RECENCY * recency + bonus;
        let (node_id, text) = match hit {
            Some(hit) => (hit.node_id.clone(), hit.text.clone()),
            None => first_nodes
                .get(&node.post.post_id)
                .map(|(node_id, text)| (node_id.clone(), text.clone()))
                .unwrap_or_default(),
        };
        if text.trim().is_empty() {
            packet.stats.dropped_no_text += 1;
            continue;
        }
        let explicit = explicit.contains(&node.post.post_id);
        candidates.push(Candidate {
            why: why_text(path, text_score, explicit),
            excerpt: excerpt(&text, &searched.terms, MAX_ITEM_CHARS),
            post_id: node.post.post_id.clone(),
            node_id,
            role: node.post.role,
            board: node.post.board.clone(),
            score,
            depth: path.depth,
            standing: path.hops.last().map(|hop| hop.status),
        });
    }
    candidates.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.depth.cmp(&right.depth))
            .then_with(|| left.post_id.cmp(&right.post_id))
    });

    // 5. Select within the budget.
    let header = |items: usize| {
        let query_attr = params
            .query
            .as_ref()
            .map(|query| {
                let trimmed = query.trim();
                let shown: String = trimmed.chars().take(QUERY_ATTR_CHARS).collect();
                let ellipsis = if trimmed.chars().count() > QUERY_ATTR_CHARS {
                    "…"
                } else {
                    ""
                };
                format!(" query={:?}", escape_attr(&format!("{shown}{ellipsis}")))
            })
            .unwrap_or_default();
        format!(
            "<stet-context items=\"{items}\" budget=\"{}\"{query_attr}>\n",
            params.token_budget
        )
    };
    let footer = "</stet-context>\n";
    let source_of = |post_id: &str| {
        walked
            .nodes
            .iter()
            .find(|node| node.post.post_id == post_id)
            .and_then(|node| node.post.source_ref.as_ref())
            .map(|source| format!(" source={:?}", escape_attr(source)))
            .unwrap_or_default()
    };
    let render = |candidate: &Candidate, excerpt_text: &str| {
        format!(
            "<item id={:?} role=\"{}\" board={:?} score=\"{:.2}\" hop=\"{}\" standing={:?} why={:?}{}/>\n{}\n",
            format!("{}#{}", candidate.post_id, candidate.node_id),
            candidate.role.as_str(),
            candidate.board,
            candidate.score,
            candidate.depth,
            candidate
                .standing
                .map_or("seed".to_string(), |status| status.as_str().to_string()),
            candidate.why,
            source_of(&candidate.post_id),
            escape_text(excerpt_text),
        )
    };
    let item_tokens = |block: &str| estimate_tokens(block) + ITEM_OVERHEAD_TOKENS;
    let push_item =
        |packet: &mut ContextPacket, candidate: &Candidate, excerpt_text: String, block: &str| {
            packet.items.push(ContextItem {
                tokens: estimate_tokens(block),
                post_id: candidate.post_id.clone(),
                node_id: candidate.node_id.clone(),
                role: candidate.role,
                board: candidate.board.clone(),
                score: candidate.score,
                hop: candidate.depth,
                why: candidate.why.clone(),
                standing: candidate.standing,
                excerpt: excerpt_text,
            });
        };

    let mut used = estimate_tokens(&header(99)) + estimate_tokens(footer);
    let mut blocks: Vec<String> = Vec::new();
    for candidate in &candidates {
        let block = render(candidate, &candidate.excerpt);
        let tokens = item_tokens(&block);
        if used + tokens > params.token_budget {
            // The first item is shortened until it fits (no item ever exceeds the budget): its
            // header line is measured first and the excerpt gets whatever room is left. Later
            // items that do not fit are skipped and counted.
            let fits = if blocks.is_empty() {
                let header_tokens = estimate_tokens(&render(candidate, ""));
                let room = params
                    .token_budget
                    .saturating_sub(used + ITEM_OVERHEAD_TOKENS + header_tokens);
                let shortened = excerpt(
                    &candidate.excerpt,
                    &searched.terms,
                    room.saturating_sub(1).saturating_mul(4),
                );
                let short_block = render(candidate, &shortened);
                let short_tokens = item_tokens(&short_block);
                if used + short_tokens <= params.token_budget {
                    used += short_tokens;
                    blocks.push(short_block.clone());
                    push_item(&mut packet, candidate, shortened, &short_block);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !fits {
                packet.stats.dropped_budget += 1;
            }
            continue;
        }
        used += tokens;
        blocks.push(block.clone());
        push_item(&mut packet, candidate, candidate.excerpt.clone(), &block);
    }

    let mut text = header(packet.items.len());
    for block in &blocks {
        text.push_str(block);
    }
    text.push_str(footer);
    packet.stats.items = packet.items.len();
    packet.stats.max_hop = packet.items.iter().map(|item| item.hop).max().unwrap_or(0);
    packet.stats.tokens = estimate_tokens(&text);
    packet.packet = text;
    Ok(packet)
}

/// The why-shown trace of one reached post.
fn why_text(path: &WalkPath, text_score: f64, explicit: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    if path.depth == 0 {
        parts.push(if explicit {
            "seed (requested)".to_string()
        } else {
            "seed (query match)".to_string()
        });
    } else {
        let via = path
            .hops
            .iter()
            .map(|hop| {
                format!(
                    "{} {} ({})",
                    hop.edge_id,
                    hop.edge_type,
                    hop.status.as_str()
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(format!(
            "hop {} via {} from {}",
            path.depth, via, path.hops[0].from
        ));
        if text_score > 0.0 {
            parts.push("query match".to_string());
        }
    }
    if path.depth == 0 && explicit && text_score > 0.0 {
        parts.push("query match".to_string());
    }
    parts.join("; ")
}

/// Escape a value for a double-quoted attribute.
fn escape_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Escape excerpt text for the XML-like wrapper.
fn escape_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
