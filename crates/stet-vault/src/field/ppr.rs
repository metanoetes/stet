//! Deterministic Personalized PageRank over a positive, weighted, undirected graph.
//!
//! The caller has already applied the bi-temporal/pruned/visibility filters and supplied only
//! positive edges. This module is pure: it does not know SQLite, clock or network.

use std::collections::{BTreeMap, BTreeSet};

/// One weighted edge in the traversal graph. Direction is ignored for this walk; canonical
/// direction is retained by the caller for display/provenance.
#[derive(Clone, Debug, PartialEq)]
pub struct PprEdge {
    /// One endpoint.
    pub source: String,
    /// The other endpoint.
    pub target: String,
    /// Positive conductance.
    pub weight: f64,
}

/// PPR tuning.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PprOptions {
    /// Damping/teleport probability. Must be in `(0, 1)`.
    pub alpha: f64,
    /// Stop when the L1 difference between iterations is below this.
    pub tolerance: f64,
    /// Hard iteration cap.
    pub max_iterations: usize,
    /// Minimum absolute PPR mass for a result. Inclusive.
    pub min_mass: f64,
    /// Maximum returned nodes.
    pub limit: usize,
}

impl Default for PprOptions {
    fn default() -> Self {
        Self {
            alpha: 0.85,
            tolerance: 1e-10,
            max_iterations: 100,
            min_mass: 0.01,
            limit: 30,
        }
    }
}

/// Invalid PPR inputs.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum PprError {
    /// alpha must be in (0,1).
    #[error("PPR alpha must be in (0, 1)")]
    Alpha,
    /// tolerance must be finite and positive.
    #[error("PPR tolerance must be finite and positive")]
    Tolerance,
    /// max_iterations must be positive.
    #[error("PPR max_iterations must be positive")]
    Iterations,
    /// limit must be positive.
    #[error("PPR limit must be positive")]
    Limit,
    /// min_mass must be finite and in [0,1].
    #[error("PPR min_mass must be in [0, 1]")]
    MinMass,
    /// An edge endpoint was empty.
    #[error("PPR edge endpoint must be non-empty")]
    Endpoint,
    /// An edge weight must be finite and positive.
    #[error("PPR edge weight must be finite and positive")]
    Weight,
}

/// One node returned by a PPR walk.
#[derive(Clone, Debug, PartialEq)]
pub struct PprEntry {
    /// Node or arrow id.
    pub id: String,
    /// Personalized PageRank mass. Scores across one return sum to at most 1.
    pub score: f64,
}

/// A PPR pass result.
#[derive(Clone, Debug, PartialEq)]
pub struct PprResult {
    /// Nodes that cleared `min_mass`, sorted by descending mass then lexical id.
    pub items: Vec<PprEntry>,
    /// True when no node cleared the floor.
    pub abstained: bool,
    /// Iterations actually executed.
    pub iterations: usize,
    /// Final L1 delta.
    pub delta: f64,
    /// Total mass before filtering (always ~1 for valid inputs).
    pub total_mass: f64,
}

/// Run deterministic weighted personalized PageRank.
///
/// The seed distribution is uniform over distinct seeds. Every edge is treated as symmetric;
/// transition mass from `u` is split by edge weight. A dangling node's mass is redistributed to
/// the seed distribution, so mass is conserved even with isolated seeds.
pub fn ppr(
    seeds: &[String],
    edges: &[PprEdge],
    options: &PprOptions,
) -> Result<PprResult, PprError> {
    if !(options.alpha.is_finite() && options.alpha > 0.0 && options.alpha < 1.0) {
        return Err(PprError::Alpha);
    }
    if !(options.tolerance.is_finite() && options.tolerance > 0.0) {
        return Err(PprError::Tolerance);
    }
    if options.max_iterations == 0 {
        return Err(PprError::Iterations);
    }
    if options.limit == 0 {
        return Err(PprError::Limit);
    }
    if !(options.min_mass.is_finite() && (0.0..=1.0).contains(&options.min_mass)) {
        return Err(PprError::MinMass);
    }

    let mut nodes: BTreeSet<String> = BTreeSet::new();
    let mut adjacency: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();

    for edge in edges {
        if edge.source.is_empty() || edge.target.is_empty() {
            return Err(PprError::Endpoint);
        }
        if !(edge.weight.is_finite() && edge.weight > 0.0) {
            return Err(PprError::Weight);
        }
        nodes.insert(edge.source.clone());
        nodes.insert(edge.target.clone());
        if edge.source == edge.target {
            // A self loop carries no movement. It does not get to change the seed result.
            adjacency.entry(edge.source.clone()).or_default();
            continue;
        }
        *adjacency
            .entry(edge.source.clone())
            .or_default()
            .entry(edge.target.clone())
            .or_insert(0.0) += edge.weight;
        *adjacency
            .entry(edge.target.clone())
            .or_default()
            .entry(edge.source.clone())
            .or_insert(0.0) += edge.weight;
    }

    let mut unique_seeds: Vec<String> = seeds
        .iter()
        .filter(|seed| !seed.is_empty())
        .cloned()
        .collect();
    unique_seeds.sort();
    unique_seeds.dedup();

    if unique_seeds.is_empty() {
        return Ok(PprResult {
            items: Vec::new(),
            abstained: true,
            iterations: 0,
            delta: 0.0,
            total_mass: 0.0,
        });
    }

    for seed in &unique_seeds {
        nodes.insert(seed.clone());
        adjacency.entry(seed.clone()).or_default();
    }

    let teleport_value = 1.0 / unique_seeds.len() as f64;
    let mut teleport: BTreeMap<String, f64> = BTreeMap::new();
    for node in &nodes {
        teleport.insert(node.clone(), 0.0);
    }
    for seed in &unique_seeds {
        teleport.insert(seed.clone(), teleport_value);
    }

    let mut probability: BTreeMap<String, f64> = teleport.clone();
    let mut iterations = 0usize;
    let mut delta = 0.0f64;

    for iteration in 1..=options.max_iterations {
        iterations = iteration;
        let mut next: BTreeMap<String, f64> = nodes.iter().map(|id| (id.clone(), 0.0)).collect();
        let mut dangling_mass = 0.0f64;

        for (node, mass) in &probability {
            if *mass == 0.0 {
                continue;
            }
            let neighbours = adjacency.get(node);
            let degree: f64 = neighbours
                .map(|map| map.values().copied().sum())
                .unwrap_or(0.0);
            if degree > 0.0 && degree.is_finite() {
                if let Some(map) = neighbours {
                    for (target, weight) in map {
                        if *weight > 0.0 {
                            *next.entry(target.clone()).or_insert(0.0) +=
                                options.alpha * mass * (*weight / degree);
                        }
                    }
                }
            } else {
                dangling_mass += *mass;
            }
        }

        let reset = 1.0 - options.alpha;
        for (node, teleport_mass) in &teleport {
            *next.entry(node.clone()).or_insert(0.0) +=
                (reset + options.alpha * dangling_mass) * *teleport_mass;
        }

        delta = nodes
            .iter()
            .map(|id| {
                (next.get(id).copied().unwrap_or(0.0) - probability.get(id).copied().unwrap_or(0.0))
                    .abs()
            })
            .sum();
        probability = next;
        if delta < options.tolerance {
            break;
        }
    }

    let total_mass = probability.values().copied().sum::<f64>();
    let mut items: Vec<PprEntry> = probability
        .into_iter()
        .filter(|(_, score)| *score >= options.min_mass)
        .map(|(id, score)| PprEntry { id, score })
        .collect();
    items.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    if items.len() > options.limit {
        items.truncate(options.limit);
    }

    Ok(PprResult {
        abstained: items.is_empty(),
        items,
        iterations,
        delta,
        total_mass,
    })
}
