//! Deterministic Personalized PageRank over a positive, weighted, undirected graph.
//!
//! The caller has already applied the bi-temporal/pruned/visibility filters and supplied only
//! positive edges. This module is pure: it does not know SQLite, clock or network.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Epistemic stance polarity of an edge (`source -> target`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeStance {
    /// Cooperative / reinforcing / structural / neutral continuation (`supports`, `prefers`, `tagged_with`, etc.).
    #[default]
    Endorsing,
    /// Oppositional / refuting (`contradicts`, `rejects`). Flips endorsed <-> contested polarity.
    Contested,
    /// Directional revision (`source` supersedes `target`: `source -> target` marks `target` superseded;
    /// `target -> source` flows toward the newer endorsed node).
    Supersedes,
}

/// Resolved epistemic stance bucket for a walked node relative to the query seeds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStance {
    /// Active belief, supporting evidence, or current commitment.
    #[default]
    Endorsed,
    /// Counterargument, refuted claim, or explicit tension (`contradicts` / `rejects`).
    Contested,
    /// Older draft or retired framing superseded by a newer node (`supersedes`).
    Superseded,
}

impl NodeStance {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Endorsed => "endorsed",
            Self::Contested => "contested",
            Self::Superseded => "superseded",
        }
    }
}

/// Signed edge input for stance-aware Personalized PageRank ([`ppr_with_stance`]).
#[derive(Clone, Debug, PartialEq)]
pub struct SignedPprEdge {
    pub source: String,
    pub target: String,
    pub weight: f64,
    pub stance: EdgeStance,
}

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

/// One node returned by a stance-aware PPR walk ([`ppr_with_stance`]).
#[derive(Clone, Debug, PartialEq)]
pub struct StancePprEntry {
    /// Node or arrow id.
    pub id: String,
    /// Total Personalized PageRank activation mass (identical to [`ppr`]).
    pub score: f64,
    /// Net signed polarity in `[-1.0, 1.0]` (`+1` pure endorsement, `-1` pure contradiction/rejection).
    pub polarity: f64,
    /// Classified stance bucket (`Endorsed`, `Contested`, or `Superseded`).
    pub stance: NodeStance,
}

/// Result of [`ppr_with_stance`].
#[derive(Clone, Debug, PartialEq)]
pub struct StancePprResult {
    pub items: Vec<StancePprEntry>,
    pub abstained: bool,
    pub iterations: usize,
    pub delta: f64,
    pub total_mass: f64,
}

/// Run deterministic stance-aware Personalized PageRank.
///
/// Total activation mass (`score`) is conserved identically to [`ppr`] so counterarguments and
/// superseded predecessors remain retrievable, while each node's activation is partitioned across
/// `(endorsed_mass, contested_mass, superseded_mass)` to classify its epistemic stance relative to
/// the seeds.
pub fn ppr_with_stance(
    seeds: &[String],
    edges: &[SignedPprEdge],
    options: &PprOptions,
) -> Result<StancePprResult, PprError> {
    let plain_edges: Vec<PprEdge> = edges
        .iter()
        .map(|e| PprEdge {
            source: e.source.clone(),
            target: e.target.clone(),
            weight: e.weight,
        })
        .collect();
    let base = ppr(seeds, &plain_edges, options)?;
    if base.abstained || base.items.is_empty() {
        return Ok(StancePprResult {
            items: Vec::new(),
            abstained: base.abstained,
            iterations: base.iterations,
            delta: base.delta,
            total_mass: base.total_mass,
        });
    }

    #[derive(Clone, Copy, Default)]
    struct DirectedTransition {
        endorsing_w: f64,
        contested_w: f64,
        to_superseded_w: f64,
        from_superseded_w: f64,
    }

    let mut nodes: BTreeSet<String> = BTreeSet::new();
    let mut adj: BTreeMap<String, BTreeMap<String, DirectedTransition>> = BTreeMap::new();
    for edge in edges {
        nodes.insert(edge.source.clone());
        nodes.insert(edge.target.clone());
        if edge.source == edge.target {
            adj.entry(edge.source.clone()).or_default();
            continue;
        }
        {
            let fwd = adj
                .entry(edge.source.clone())
                .or_default()
                .entry(edge.target.clone())
                .or_default();
            match edge.stance {
                EdgeStance::Endorsing => fwd.endorsing_w += edge.weight,
                EdgeStance::Contested => fwd.contested_w += edge.weight,
                EdgeStance::Supersedes => fwd.to_superseded_w += edge.weight,
            }
        }
        {
            let rev = adj
                .entry(edge.target.clone())
                .or_default()
                .entry(edge.source.clone())
                .or_default();
            match edge.stance {
                EdgeStance::Endorsing => rev.endorsing_w += edge.weight,
                EdgeStance::Contested => rev.contested_w += edge.weight,
                EdgeStance::Supersedes => rev.from_superseded_w += edge.weight,
            }
        }
    }

    let mut unique_seeds: Vec<String> = seeds.iter().filter(|s| !s.is_empty()).cloned().collect();
    unique_seeds.sort();
    unique_seeds.dedup();
    for seed in &unique_seeds {
        nodes.insert(seed.clone());
        adj.entry(seed.clone()).or_default();
    }
    let teleport_val = 1.0 / unique_seeds.len() as f64;
    let seed_set: BTreeSet<String> = unique_seeds.into_iter().collect();

    // Triple `(endorsed, contested, superseded)` summing to `probability[node]`.
    let mut buckets: BTreeMap<String, [f64; 3]> = nodes
        .iter()
        .map(|id| {
            if seed_set.contains(id) {
                (id.clone(), [teleport_val, 0.0, 0.0])
            } else {
                (id.clone(), [0.0, 0.0, 0.0])
            }
        })
        .collect();

    for _ in 1..=base.iterations.max(1) {
        let mut next: BTreeMap<String, [f64; 3]> = nodes
            .iter()
            .map(|id| (id.clone(), [0.0, 0.0, 0.0]))
            .collect();
        let mut dangling_mass = 0.0_f64;

        for (node, &[e_mass, c_mass, s_mass]) in &buckets {
            let tot = e_mass + c_mass + s_mass;
            if tot <= 0.0 {
                continue;
            }
            let neighbours = adj.get(node);
            let degree: f64 = neighbours
                .map(|m| {
                    m.values()
                        .map(|t| {
                            t.endorsing_w + t.contested_w + t.to_superseded_w + t.from_superseded_w
                        })
                        .sum()
                })
                .unwrap_or(0.0);
            if degree > 0.0 && degree.is_finite() {
                if let Some(m) = neighbours {
                    for (target, tr) in m {
                        let dst = next.entry(target.clone()).or_insert([0.0, 0.0, 0.0]);
                        if tr.endorsing_w > 0.0 {
                            let f = options.alpha * (tr.endorsing_w / degree);
                            dst[0] += f * e_mass;
                            dst[1] += f * c_mass;
                            dst[2] += f * s_mass;
                        }
                        if tr.contested_w > 0.0 {
                            let f = options.alpha * (tr.contested_w / degree);
                            // Oppositional edge flips endorsed <-> contested; superseded tension becomes contested.
                            dst[1] += f * (e_mass + s_mass);
                            dst[0] += f * c_mass;
                        }
                        if tr.to_superseded_w > 0.0 {
                            let f = options.alpha * (tr.to_superseded_w / degree);
                            dst[2] += f * tot;
                        }
                        if tr.from_superseded_w > 0.0 {
                            let f = options.alpha * (tr.from_superseded_w / degree);
                            dst[0] += f * (e_mass + s_mass);
                            dst[1] += f * c_mass;
                        }
                    }
                }
            } else {
                dangling_mass += tot;
            }
        }

        let reset = 1.0 - options.alpha;
        for seed in &seed_set {
            let dst = next.entry(seed.clone()).or_insert([0.0, 0.0, 0.0]);
            dst[0] += (reset + options.alpha * dangling_mass) * teleport_val;
        }
        buckets = next;
    }

    // Nodes that are direct targets of an active `Supersedes` edge (from any non-seed or seed) are superseded
    // unless they are themselves one of the explicit query seeds.
    let direct_superseded: BTreeSet<String> = edges
        .iter()
        .filter(|e| e.stance == EdgeStance::Supersedes && e.weight > 0.0)
        .map(|e| e.target.clone())
        .collect();

    let items = base
        .items
        .into_iter()
        .map(|entry| {
            let [e_m, c_m, s_m] =
                buckets
                    .get(&entry.id)
                    .copied()
                    .unwrap_or([entry.score, 0.0, 0.0]);
            let denom = (e_m + c_m + s_m).max(1e-15);
            let raw_polarity = ((e_m - c_m) / denom).clamp(-1.0, 1.0);
            let polarity = (raw_polarity * 10_000.0).round() / 10_000.0;
            let s_share = s_m / denom;
            let stance = if !seed_set.contains(&entry.id)
                && (s_share >= 0.35 || direct_superseded.contains(&entry.id))
            {
                NodeStance::Superseded
            } else if c_m > e_m || polarity < -0.05 {
                NodeStance::Contested
            } else {
                NodeStance::Endorsed
            };
            StancePprEntry {
                id: entry.id,
                score: entry.score,
                polarity,
                stance,
            }
        })
        .collect();

    Ok(StancePprResult {
        abstained: false,
        items,
        iterations: base.iterations,
        delta: base.delta,
        total_mass: base.total_mass,
    })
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
