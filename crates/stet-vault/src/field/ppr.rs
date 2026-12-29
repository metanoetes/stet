//! Deterministic Personalized PageRank over a positive, weighted, undirected graph.
//!
//! The caller has already applied the bi-temporal/pruned/visibility filters and supplied only
//! positive edges. This module is pure: it does not know SQLite, clock or network.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};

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

/// Zero-copy borrowed signed edge for high-throughput stance-aware Personalized PageRank
/// ([`ppr_with_stance_borrowed`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SignedPprEdgeRef<'a> {
    pub source: &'a str,
    pub target: &'a str,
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

fn validate_options(options: &PprOptions) -> Result<(), PprError> {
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
    Ok(())
}

/// Dense lexicographically-sorted reachable subgraph built once per PPR call (zero string
/// allocations inside the power-iteration loop).
struct DenseSubgraph<'a> {
    ids: Vec<&'a str>,
    raw_to_dense: Vec<usize>,
    seed_indices: Vec<usize>,
    is_seed: Vec<bool>,
}

type BuiltSubgraph<'a> = (DenseSubgraph<'a>, Vec<(usize, usize)>);

fn build_reachable_subgraph<'a, F>(
    seeds: &'a [String],
    edge_count: usize,
    mut for_each_edge: F,
) -> Result<Option<BuiltSubgraph<'a>>, PprError>
where
    F: FnMut(&mut dyn FnMut(&'a str, &'a str, f64) -> Result<(), PprError>) -> Result<(), PprError>,
{
    let mut id_to_raw: HashMap<&'a str, usize> = HashMap::with_capacity(edge_count.min(65_536));
    let mut raw_to_id: Vec<&'a str> = Vec::with_capacity(edge_count.min(65_536));
    let mut raw_edges: Vec<(usize, usize)> = Vec::with_capacity(edge_count);

    let intern = |s: &'a str,
                  id_to_raw: &mut HashMap<&'a str, usize>,
                  raw_to_id: &mut Vec<&'a str>|
     -> usize {
        if let Some(&idx) = id_to_raw.get(s) {
            idx
        } else {
            let idx = raw_to_id.len();
            raw_to_id.push(s);
            id_to_raw.insert(s, idx);
            idx
        }
    };

    for_each_edge(&mut |source, target, weight| {
        if source.is_empty() || target.is_empty() {
            return Err(PprError::Endpoint);
        }
        if !(weight.is_finite() && weight > 0.0) {
            return Err(PprError::Weight);
        }
        let u = intern(source, &mut id_to_raw, &mut raw_to_id);
        let v = intern(target, &mut id_to_raw, &mut raw_to_id);
        raw_edges.push((u, v));
        Ok(())
    })?;

    let mut unique_seeds: Vec<&'a str> = seeds
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    unique_seeds.sort_unstable();
    unique_seeds.dedup();
    if unique_seeds.is_empty() {
        return Ok(None);
    }

    let mut seed_raw_ids = Vec::with_capacity(unique_seeds.len());
    for &seed in &unique_seeds {
        seed_raw_ids.push(intern(seed, &mut id_to_raw, &mut raw_to_id));
    }

    let n_raw = raw_to_id.len();
    let mut deg = vec![0usize; n_raw];
    for &(u, v) in &raw_edges {
        if u != v {
            deg[u] += 1;
            deg[v] += 1;
        }
    }
    let mut offsets = vec![0usize; n_raw + 1];
    for i in 0..n_raw {
        offsets[i + 1] = offsets[i] + deg[i];
    }
    let mut csr = vec![0usize; offsets[n_raw]];
    let mut cursor = offsets[..n_raw].to_vec();
    for &(u, v) in &raw_edges {
        if u != v {
            csr[cursor[u]] = v;
            cursor[u] += 1;
            csr[cursor[v]] = u;
            cursor[v] += 1;
        }
    }

    // Only nodes in components containing at least one seed can ever receive positive PPR mass.
    let mut reachable = vec![false; n_raw];
    let mut queue = VecDeque::with_capacity(seed_raw_ids.len());
    for &s in &seed_raw_ids {
        if !reachable[s] {
            reachable[s] = true;
            queue.push_back(s);
        }
    }
    while let Some(u) = queue.pop_front() {
        for &v in &csr[offsets[u]..offsets[u + 1]] {
            if !reachable[v] {
                reachable[v] = true;
                queue.push_back(v);
            }
        }
    }

    // Sort reachable nodes lexicographically so dense index order matches canonical `BTreeSet`
    // iteration and tie-breaking order.
    let mut active: Vec<(&'a str, usize)> = Vec::new();
    for (raw_idx, &is_reach) in reachable.iter().enumerate() {
        if is_reach {
            active.push((raw_to_id[raw_idx], raw_idx));
        }
    }
    active.sort_unstable_by(|a, b| a.0.cmp(b.0));

    let m = active.len();
    let mut ids = Vec::with_capacity(m);
    let mut raw_to_dense = vec![usize::MAX; n_raw];
    for (dense_idx, (id, raw_idx)) in active.into_iter().enumerate() {
        ids.push(id);
        raw_to_dense[raw_idx] = dense_idx;
    }

    let mut is_seed = vec![false; m];
    let mut seed_indices = Vec::with_capacity(seed_raw_ids.len());
    for s_raw in seed_raw_ids {
        let s_dense = raw_to_dense[s_raw];
        if !is_seed[s_dense] {
            is_seed[s_dense] = true;
            seed_indices.push(s_dense);
        }
    }
    seed_indices.sort_unstable();

    Ok(Some((
        DenseSubgraph {
            ids,
            raw_to_dense,
            seed_indices,
            is_seed,
        },
        raw_edges,
    )))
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
    let borrowed: Vec<SignedPprEdgeRef<'_>> = edges
        .iter()
        .map(|e| SignedPprEdgeRef {
            source: e.source.as_str(),
            target: e.target.as_str(),
            weight: e.weight,
            stance: e.stance,
        })
        .collect();
    ppr_with_stance_borrowed(seeds, &borrowed, options)
}

/// Zero-copy borrowed variant of [`ppr_with_stance`] using a single fused dense power-iteration
/// pass over the seed-reachable subgraph.
pub fn ppr_with_stance_borrowed(
    seeds: &[String],
    edges: &[SignedPprEdgeRef<'_>],
    options: &PprOptions,
) -> Result<StancePprResult, PprError> {
    validate_options(options)?;

    let Some((sub, raw_edges)) = build_reachable_subgraph(seeds, edges.len(), |visit| {
        for edge in edges {
            visit(edge.source, edge.target, edge.weight)?;
        }
        Ok(())
    })?
    else {
        return Ok(StancePprResult {
            items: Vec::new(),
            abstained: true,
            iterations: 0,
            delta: 0.0,
            total_mass: 0.0,
        });
    };

    #[derive(Clone, Copy, Default)]
    struct DirectedTransition {
        endorsing_w: f64,
        contested_w: f64,
        to_superseded_w: f64,
        from_superseded_w: f64,
    }

    let m = sub.ids.len();
    let mut adj: Vec<Vec<(usize, DirectedTransition)>> = vec![Vec::new(); m];
    let mut direct_superseded = vec![false; m];

    for (edge, &(u_raw, v_raw)) in edges.iter().zip(raw_edges.iter()) {
        let u = sub.raw_to_dense[u_raw];
        let v = sub.raw_to_dense[v_raw];
        if u == usize::MAX || v == usize::MAX {
            continue;
        }
        if edge.stance == EdgeStance::Supersedes && edge.weight > 0.0 {
            direct_superseded[v] = true;
        }
        if u == v {
            continue;
        }
        let mut fwd = DirectedTransition::default();
        let mut rev = DirectedTransition::default();
        match edge.stance {
            EdgeStance::Endorsing => {
                fwd.endorsing_w = edge.weight;
                rev.endorsing_w = edge.weight;
            }
            EdgeStance::Contested => {
                fwd.contested_w = edge.weight;
                rev.contested_w = edge.weight;
            }
            EdgeStance::Supersedes => {
                fwd.to_superseded_w = edge.weight;
                rev.from_superseded_w = edge.weight;
            }
        }
        adj[u].push((v, fwd));
        adj[v].push((u, rev));
    }

    // Coalesce parallel edges in canonical lexical target order and precompute `alpha / degree`.
    let mut inv_degree = vec![0.0_f64; m];
    for u in 0..m {
        let list = &mut adj[u];
        if list.len() > 1 {
            list.sort_unstable_by_key(|&(v, _)| v);
            let mut write = 0usize;
            for read in 1..list.len() {
                if list[read].0 == list[write].0 {
                    list[write].1.endorsing_w += list[read].1.endorsing_w;
                    list[write].1.contested_w += list[read].1.contested_w;
                    list[write].1.to_superseded_w += list[read].1.to_superseded_w;
                    list[write].1.from_superseded_w += list[read].1.from_superseded_w;
                } else {
                    write += 1;
                    list[write] = list[read];
                }
            }
            list.truncate(write + 1);
        }
        let deg: f64 = list
            .iter()
            .map(|(_, t)| t.endorsing_w + t.contested_w + t.to_superseded_w + t.from_superseded_w)
            .sum();
        if deg > 0.0 && deg.is_finite() {
            inv_degree[u] = options.alpha / deg;
        }
    }

    let teleport_val = 1.0 / (sub.seed_indices.len() as f64);
    let mut cur = vec![[0.0_f64; 3]; m];
    for &s in &sub.seed_indices {
        cur[s] = [teleport_val, 0.0, 0.0];
    }
    let mut next = vec![[0.0_f64; 3]; m];
    let mut iterations = 0usize;
    let mut delta = 0.0_f64;
    let reset = 1.0 - options.alpha;

    for iteration in 1..=options.max_iterations {
        iterations = iteration;
        next.fill([0.0_f64; 3]);
        let mut dangling_mass = 0.0_f64;

        for u in 0..m {
            let [e_mass, c_mass, s_mass] = cur[u];
            let tot = e_mass + c_mass + s_mass;
            if tot <= 0.0 {
                continue;
            }
            let inv_d = inv_degree[u];
            if inv_d > 0.0 {
                for &(v, tr) in &adj[u] {
                    let dst = &mut next[v];
                    if tr.endorsing_w > 0.0 {
                        let f = inv_d * tr.endorsing_w;
                        dst[0] += f * e_mass;
                        dst[1] += f * c_mass;
                        dst[2] += f * s_mass;
                    }
                    if tr.contested_w > 0.0 {
                        let f = inv_d * tr.contested_w;
                        dst[1] += f * (e_mass + s_mass);
                        dst[0] += f * c_mass;
                    }
                    if tr.to_superseded_w > 0.0 {
                        let f = inv_d * tr.to_superseded_w;
                        dst[2] += f * tot;
                    }
                    if tr.from_superseded_w > 0.0 {
                        let f = inv_d * tr.from_superseded_w;
                        dst[0] += f * (e_mass + s_mass);
                        dst[1] += f * c_mass;
                    }
                }
            } else {
                dangling_mass += tot;
            }
        }

        let seed_add = (reset + options.alpha * dangling_mass) * teleport_val;
        for &s in &sub.seed_indices {
            next[s][0] += seed_add;
        }

        delta = 0.0;
        for u in 0..m {
            let prev_tot = cur[u][0] + cur[u][1] + cur[u][2];
            let next_tot = next[u][0] + next[u][1] + next[u][2];
            delta += (next_tot - prev_tot).abs();
        }
        std::mem::swap(&mut cur, &mut next);
        if delta < options.tolerance {
            break;
        }
    }

    let mut total_mass = 0.0_f64;
    let mut ranked: Vec<(usize, f64)> = Vec::new();
    for (u, &[e_m, c_m, s_m]) in cur.iter().enumerate() {
        let score = e_m + c_m + s_m;
        total_mass += score;
        if score >= options.min_mass {
            ranked.push((u, score));
        }
    }
    // `sub.ids` is lexicographically sorted, so `a.0.cmp(&b.0)` is exact lexical tie-break order.
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if ranked.len() > options.limit {
        ranked.truncate(options.limit);
    }

    let items: Vec<StancePprEntry> = ranked
        .into_iter()
        .map(|(u, score)| {
            let [e_m, c_m, s_m] = cur[u];
            let denom = score.max(1e-15);
            let raw_polarity = ((e_m - c_m) / denom).clamp(-1.0, 1.0);
            let polarity = (raw_polarity * 10_000.0).round() / 10_000.0;
            let s_share = s_m / denom;
            let stance = if !sub.is_seed[u] && (s_share >= 0.35 || direct_superseded[u]) {
                NodeStance::Superseded
            } else if c_m > e_m || polarity < -0.05 {
                NodeStance::Contested
            } else {
                NodeStance::Endorsed
            };
            StancePprEntry {
                id: sub.ids[u].to_owned(),
                score,
                polarity,
                stance,
            }
        })
        .collect();

    Ok(StancePprResult {
        abstained: items.is_empty(),
        items,
        iterations,
        delta,
        total_mass,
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
    validate_options(options)?;

    let Some((sub, raw_edges)) = build_reachable_subgraph(seeds, edges.len(), |visit| {
        for edge in edges {
            visit(edge.source.as_str(), edge.target.as_str(), edge.weight)?;
        }
        Ok(())
    })?
    else {
        return Ok(PprResult {
            items: Vec::new(),
            abstained: true,
            iterations: 0,
            delta: 0.0,
            total_mass: 0.0,
        });
    };

    let m = sub.ids.len();
    let mut adj: Vec<Vec<(usize, f64)>> = vec![Vec::new(); m];
    for (edge, &(u_raw, v_raw)) in edges.iter().zip(raw_edges.iter()) {
        let u = sub.raw_to_dense[u_raw];
        let v = sub.raw_to_dense[v_raw];
        if u == usize::MAX || v == usize::MAX || u == v {
            continue;
        }
        adj[u].push((v, edge.weight));
        adj[v].push((u, edge.weight));
    }

    let mut inv_degree = vec![0.0_f64; m];
    for u in 0..m {
        let list = &mut adj[u];
        if list.len() > 1 {
            list.sort_unstable_by_key(|&(v, _)| v);
            let mut write = 0usize;
            for read in 1..list.len() {
                if list[read].0 == list[write].0 {
                    list[write].1 += list[read].1;
                } else {
                    write += 1;
                    list[write] = list[read];
                }
            }
            list.truncate(write + 1);
        }
        let deg: f64 = list.iter().map(|&(_, w)| w).sum();
        if deg > 0.0 && deg.is_finite() {
            inv_degree[u] = options.alpha / deg;
        }
    }

    let teleport_val = 1.0 / (sub.seed_indices.len() as f64);
    let mut cur = vec![0.0_f64; m];
    for &s in &sub.seed_indices {
        cur[s] = teleport_val;
    }
    let mut next = vec![0.0_f64; m];
    let mut iterations = 0usize;
    let mut delta = 0.0_f64;
    let reset = 1.0 - options.alpha;

    for iteration in 1..=options.max_iterations {
        iterations = iteration;
        next.fill(0.0);
        let mut dangling_mass = 0.0_f64;

        for u in 0..m {
            let mass = cur[u];
            if mass == 0.0 {
                continue;
            }
            let inv_d = inv_degree[u];
            if inv_d > 0.0 {
                let scale = mass * inv_d;
                for &(v, w) in &adj[u] {
                    next[v] += scale * w;
                }
            } else {
                dangling_mass += mass;
            }
        }

        let seed_add = (reset + options.alpha * dangling_mass) * teleport_val;
        for &s in &sub.seed_indices {
            next[s] += seed_add;
        }

        delta = cur
            .iter()
            .zip(next.iter())
            .map(|(a, b)| (b - a).abs())
            .sum();
        std::mem::swap(&mut cur, &mut next);
        if delta < options.tolerance {
            break;
        }
    }

    let total_mass: f64 = cur.iter().copied().sum();
    let mut ranked: Vec<(usize, f64)> = cur
        .into_iter()
        .enumerate()
        .filter(|&(_, score)| score >= options.min_mass)
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if ranked.len() > options.limit {
        ranked.truncate(options.limit);
    }

    let items: Vec<PprEntry> = ranked
        .into_iter()
        .map(|(u, score)| PprEntry {
            id: sub.ids[u].to_owned(),
            score,
        })
        .collect();

    Ok(PprResult {
        abstained: items.is_empty(),
        items,
        iterations,
        delta,
        total_mass,
    })
}
