//! Weighted Reciprocal Rank Fusion and its public types.

/// One of the three independent entry-recall routes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Route {
    /// Full-text BM25 over `nodes_fts`.
    Bm25,
    /// Cosine KNN over `nodes_vec`.
    Vector,
    /// Active meme-tag matches.
    Meme,
}

impl Route {
    /// Stable wire name used in host JSON and MCP output.
    pub const fn as_str(self) -> &'static str {
        match self {
            Route::Bm25 => "bm25",
            Route::Vector => "vector",
            Route::Meme => "meme",
        }
    }
}

/// One ranked hit supplied by a route.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteCandidate {
    /// The node id.
    pub id: String,
    /// Route-specific similarity, normalized to `[0, 1]`.
    pub similarity: f64,
}

/// A route's ordered candidate list. Lists are already ranked best-first; `fuse` enforces unique
/// ids by keeping the first occurrence.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteList {
    /// Which entry route produced this list.
    pub route: Route,
    /// Candidates, best first.
    pub candidates: Vec<RouteCandidate>,
}

/// The rank and similarity one candidate received from one route.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteRank {
    /// Route name.
    pub route: Route,
    /// One-based rank in that route's list.
    pub rank: usize,
    /// Similarity normalized to `[0, 1]`.
    pub similarity: f64,
}

/// One fused search result.
#[derive(Clone, Debug, PartialEq)]
pub struct FusedCandidate {
    /// The node id.
    pub id: String,
    /// Normalized weighted RRF score in `[0, 1]`.
    pub score: f64,
    /// The best per-route similarity in `[0, 1]`.
    pub confidence: f64,
    /// One entry for each route that returned this candidate.
    pub routes: Vec<RouteRank>,
}

/// Inputs to RRF fusion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FuseOptions {
    /// RRF rank constant.
    pub k: f64,
    /// Weight of the BM25 route.
    pub bm25_weight: f64,
    /// Weight of the vector route.
    pub vector_weight: f64,
    /// Weight of the meme route.
    pub meme_weight: f64,
    /// Minimum fused score, inclusive.
    pub min_score: f64,
    /// Maximum results.
    pub limit: usize,
}

impl Default for FuseOptions {
    fn default() -> Self {
        Self {
            k: 60.0,
            bm25_weight: 1.0,
            vector_weight: 1.0,
            meme_weight: 0.75,
            min_score: 0.20,
            limit: 10,
        }
    }
}

/// Result of an RRF pass.
#[derive(Clone, Debug, PartialEq)]
pub struct FuseResult {
    /// Candidates that cleared the floor, best first, capped at `limit`.
    pub items: Vec<FusedCandidate>,
    /// True when no candidate cleared the floor.
    pub abstained: bool,
    /// Candidates considered across all lists before the floor/limit.
    pub candidate_count: usize,
}

impl FuseOptions {
    fn weight(&self, route: Route) -> f64 {
        match route {
            Route::Bm25 => self.bm25_weight,
            Route::Vector => self.vector_weight,
            Route::Meme => self.meme_weight,
        }
    }
}

fn finite_unit(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Fuse independent ranked lists with weighted Reciprocal Rank Fusion.
///
/// The fused ranking score is
/// `sum(weight_r * similarity_r / (k + rank_r)) / sum(weight_r / (k + 1))`,
/// where the denominator includes the routes that returned at least one candidate. Thus a
/// candidate that is first with similarity 1 on a single available route scores 1; agreement across
/// routes and similarity both raise the ranking score.
///
/// To prevent multi-route denominator inflation from dropping high-confidence single-route hits
/// (e.g. a rank-#1 pure semantic paraphrase with cosine `0.50` when BM25 and meme routes return
/// disjoint candidates), the `min_score` abstention gate evaluates
/// `max(score, best_single_route_score)`, where each route's normalized contribution is
/// `(weight_r / max_active_weight) * similarity_r * (k + 1) / (k + rank_r)`. When only one route
/// is active this equals `score` identically; genuinely weak candidates across all routes still
/// abstain cleanly.
pub fn fuse(routes: &[RouteList], options: &FuseOptions) -> FuseResult {
    // A route list contributes to the normalization denominator only if it actually returned
    // something. If no route returned anything, there is nothing to normalize and we abstain.
    let active_routes: Vec<Route> = routes
        .iter()
        .filter(|list| !list.candidates.is_empty())
        .map(|list| list.route)
        .collect();
    let denominator: f64 = active_routes
        .iter()
        .map(|route| options.weight(*route) / (options.k + 1.0))
        .filter(|value| value.is_finite() && *value > 0.0)
        .sum();
    let max_active_weight: f64 = active_routes
        .iter()
        .map(|route| options.weight(*route))
        .filter(|value| value.is_finite() && *value > 0.0)
        .fold(0.0_f64, f64::max);

    if denominator <= 0.0 || !denominator.is_finite() || max_active_weight <= 0.0 {
        return FuseResult {
            items: Vec::new(),
            abstained: true,
            candidate_count: 0,
        };
    }

    // BTreeMap gives a deterministic candidate order independent of route insertion order.
    let mut by_id: std::collections::BTreeMap<String, (Option<f64>, Vec<RouteRank>)> =
        std::collections::BTreeMap::new();

    for list in routes {
        let weight = options.weight(list.route);
        if !(weight.is_finite() && weight > 0.0) {
            continue;
        }
        let mut seen = std::collections::BTreeSet::new();
        for (index, candidate) in list.candidates.iter().enumerate() {
            if !seen.insert(candidate.id.as_str()) {
                continue;
            }
            let rank = index + 1;
            let similarity = finite_unit(candidate.similarity);
            let term = weight * similarity / (options.k + rank as f64);
            let entry = by_id
                .entry(candidate.id.clone())
                .or_insert_with(|| (None, Vec::new()));
            entry.0 = Some(entry.0.unwrap_or(0.0) + term);
            entry.1.push(RouteRank {
                route: list.route,
                rank,
                similarity,
            });
        }
    }

    let candidate_count = by_id.len();
    let mut items: Vec<FusedCandidate> = by_id
        .into_iter()
        .filter_map(|(id, (numerator, mut routes))| {
            let score = numerator? / denominator;
            routes.sort_by(|a, b| a.route.cmp(&b.route));
            let confidence = routes
                .iter()
                .map(|route| route.similarity)
                .fold(0.0_f64, f64::max);
            let best_single_route_score = routes
                .iter()
                .map(|route| {
                    let rel_weight =
                        (options.weight(route.route) / max_active_weight).clamp(0.0, 1.0);
                    rel_weight * route.similarity * (options.k + 1.0)
                        / (options.k + route.rank as f64)
                })
                .fold(0.0_f64, f64::max);
            let gate_score = score.max(best_single_route_score);
            if !score.is_finite()
                || !best_single_route_score.is_finite()
                || !options.min_score.is_finite()
                || gate_score < options.min_score
            {
                return None;
            }
            Some(FusedCandidate {
                id,
                score,
                confidence,
                routes,
            })
        })
        .collect();

    items.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    if options.limit < items.len() {
        items.truncate(options.limit);
    }

    FuseResult {
        abstained: items.is_empty(),
        items,
        candidate_count,
    }
}
