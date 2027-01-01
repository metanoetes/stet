//! Discrete Weiqi-Gauge Epistemic Kernel & Read-Only Topology Audit Engine (`v8::weiqi_gauge`).
//!
//! Strictly **read-only**: never runs DDL, never mutates nodes or arrows, and fails closed against
//! `vault_only`, `pruned`, `off_the_record`, and `shredded` records via [`READABLE_PREDICATE`].
//! Supports exact Plane 1 (`"solo"`) vs. Plane 2 (`"project:<slug>"`) isolation via [`SliceScope`].
//!
//! Mathematical operators (ported faithfully from the verified discrete Weiqi-Gauge specification):
//! 1. **Signed $\mathbb{Z}_2$ Harary Sheaf Laplacian** $L_\sigma = D - A_\sigma$: exact BFS
//!    2-coloring flatness short-circuit ($\lambda_0 = 0 \iff$ structurally balanced) plus pure-Rust
//!    symmetric Householder tridiagonalization + Sturm-sequence bisection (`|C| <= 256`) and
//!    reorthogonalized Lanczos + Sturm bisection (`|C| > 256`) for frustrated components.
//! 2. **Max-Provenance Spanning-Tree Gauge Fixing & Fundamental-Cycle Holonomy**: detects 3–5+
//!    hop multi-hop contradictions invisible to pairwise 1-hop checks.
//! 3. **Shortest Vertex-Simple Frustrated-Cycle Localization** (`2..=max_cycle_len`, default `6`).
//! 4. **Exact Menger Vertex-Disjoint Path Two-Eyed Provenance Test**: vertex-split Edmonds-Karp
//!    max-flow (`cap = 2`) proving $\ge 2$ vertex-disjoint anchored paths (Sybil-proof).
//! 5. **Protected-Vortex Scope-Split Detection**: frustrated cycles purely inside the Two-Eyed
//!    anchored core emit structured [`ScopeSplit`] diagnostics instead of excising human canon.
//! 6. **Core-Anchored Provenance-Weighted Gauge Excision**: locks the Two-Eyed core flat (`0%`
//!    harm) and relaxes non-core nodes via 1-flip + 2-flip local search with exact `ko_ties`.
//! 7. **Weiqi Zero-Liberty Zombie-Belief Capture-and-Clear (+ `aji` traces)**: captures live
//!    positive-connected components touching retired `supersedes` boundary walls with `0` surviving
//!    anchored eyes.
//! 8. **Ko-Threat Active Disambiguation Selector**: exact max-Shannon-entropy query selector over
//!    competing spin hypotheses.

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::store::{Key, StoreError};

use super::mcp_tools::McpToolError;
use super::model::{ArrowStatus, AuthorRole, Node, NodeKind};
use super::project::{project_tables_exist, SliceScope};
use super::protocol::extract_meme_synthesis;
use super::retrieval::{resolve_node_provenance_role, READABLE_PREDICATE};
use super::routing::{
    classify_meme_grounding, is_opaque_filename_meme, resolve_block_provenance_in_conn,
    resolve_essay_authored_at_in_conn,
};
use super::schema::{set_busy_timeout, unlock, SCHEMA_VERSION_V8};
use super::{now_ms, row_to_node, Vault, NODE_COLUMNS};

/// Default maximum cycle length for shortest frustrated-cycle localization.
pub const DEFAULT_MAX_CYCLE_LEN: usize = 6;
/// Default cap on items returned per detail list in [`EpistemicAuditReport`].
pub const DEFAULT_AUDIT_LIMIT: usize = 50;
/// Dense Householder tridiagonalization threshold; larger frustrated components use Lanczos.
const DENSE_EIG_MAX_N: usize = 256;
/// Maximum Krylov subspace dimension for large frustrated-component Lanczos.
const LANCZOS_MAX_STEPS: usize = 80;
/// Tolerance for numerical flatness / energy tie checks.
const FLAT_EPS: f64 = 1e-9;
const ENERGY_EPS: f64 = 1e-12;

// ---------------------------------------------------------------------------
// Exact `stet` Relation Polarity & Provenance Vocabulary
// ---------------------------------------------------------------------------

/// Signed positive epistemic relations in `stet` (`+1` gauge coupling).
pub const POSITIVE_RELATIONS: &[&str] = &[
    "stet:entails",
    "stet:premise_of",
    "stet:evidence_for",
    "stet:exemplifies",
    "supports",
    "stet:refines",
    "refines",
    "aliases",
    "synthesizes",
    "abstracts",
    "stet:concession_on",
    "stet:scopes",
];

/// Signed negative epistemic relations in `stet` (`-1` gauge coupling).
pub const NEGATIVE_RELATIONS: &[&str] = &[
    "contradicts",
    "stet:objection_to",
    "stet:rebuttal_to",
    "stet:refutes",
    "refutes",
    "stet:falsifier_of",
];

/// Rebuttal-specific negative relations that callers may optionally exclude via
/// `include_rebuttals: false`.
const REBUTTAL_RELATIONS: &[&str] = &["stet:rebuttal_to", "stet:refutes", "refutes"];

/// Bi-temporal retirement relations creating Weiqi boundary walls.
pub const RETIREMENT_RELATIONS: &[&str] = &["supersedes"];

/// Anchored human/canon provenance tiers eligible for Two-Eyed core protection and
/// authoritative `supersedes` retirement walls.
pub const ANCHORED_PROVENANCE: &[&str] = &[
    "human_traced",
    "human_voiced",
    "human",
    "verified_invariant",
    "canon",
];

/// Return `+1` for positive epistemic relations, `-1` for negative epistemic relations, or `None`
/// for retirement/structural/non-logical relations.
pub fn relation_polarity(relation: &str) -> Option<i8> {
    relation_polarity_with_rebuttals(relation, true)
}

/// Same as [`relation_polarity`], optionally excluding rebuttal relations (`stet:rebuttal_to`,
/// `stet:refutes`, `refutes`) when `include_rebuttals` is `false`.
pub fn relation_polarity_with_rebuttals(relation: &str, include_rebuttals: bool) -> Option<i8> {
    if POSITIVE_RELATIONS.contains(&relation) {
        return Some(1);
    }
    if NEGATIVE_RELATIONS.contains(&relation) {
        if !include_rebuttals && REBUTTAL_RELATIONS.contains(&relation) {
            return None;
        }
        return Some(-1);
    }
    None
}

/// Return `true` if `relation` is a bi-temporal retirement relation (`supersedes`).
pub fn is_retirement_relation(relation: &str) -> bool {
    RETIREMENT_RELATIONS.contains(&relation)
}

/// Return `true` if `provenance` is an anchored human/canon tier.
pub fn is_anchored_provenance(provenance: &str) -> bool {
    ANCHORED_PROVENANCE.contains(&provenance)
}

/// Provenance confidence weight used by max-provenance spanning trees and core-anchored gauge
/// relaxation.
pub fn provenance_weight(provenance: &str) -> f64 {
    match provenance {
        "human_traced" | "verified_invariant" | "canon" => 4.0,
        "human_voiced" | "human" => 3.0,
        "coauthored" | "human_accepted_ai" => 1.5,
        "unverified" => 0.8,
        "external_only" | "external" => 0.7,
        "model_only" | "proposed" | "bot" | "proxy_sim" => 0.5,
        _ => 0.8,
    }
}

fn default_live_canon_status() -> String {
    "live_canon".to_owned()
}

// ---------------------------------------------------------------------------
// Core Discrete Weiqi-Gauge Kernel Types
// ---------------------------------------------------------------------------

/// One epistemic proposition/belief node in the signed gauge graph.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpistemicNode {
    pub node_id: String,
    pub label: String,
    pub provenance: String,
    pub is_anchor_root: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pillar: String,
    #[serde(default = "default_live_canon_status")]
    pub status: String,
}

impl EpistemicNode {
    pub fn new(
        node_id: impl Into<String>,
        label: impl Into<String>,
        provenance: impl Into<String>,
        is_anchor_root: bool,
    ) -> Self {
        Self {
            node_id: node_id.into(),
            label: label.into(),
            provenance: provenance.into(),
            is_anchor_root,
            pillar: String::new(),
            status: default_live_canon_status(),
        }
    }
}

/// One epistemic relation edge between two proposition nodes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpistemicEdge {
    pub edge_id: String,
    pub u: String,
    pub v: String,
    pub relation: String,
    pub provenance: String,
}

impl EpistemicEdge {
    pub fn new(
        edge_id: impl Into<String>,
        u: impl Into<String>,
        v: impl Into<String>,
        relation: impl Into<String>,
        provenance: impl Into<String>,
    ) -> Self {
        Self {
            edge_id: edge_id.into(),
            u: u.into(),
            v: v.into(),
            relation: relation.into(),
            provenance: provenance.into(),
        }
    }

    pub fn polarity(&self) -> Option<i8> {
        relation_polarity(&self.relation)
    }

    pub fn is_retirement(&self) -> bool {
        is_retirement_relation(&self.relation)
    }

    pub fn weight(&self) -> f64 {
        provenance_weight(&self.provenance)
    }
}

/// Signed $\mathbb{Z}_2$ Harary Sheaf Laplacian spectral summary across connected components.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignedLaplacianSpectrum {
    pub max_lambda0: f64,
    pub is_flat: bool,
    pub frustrated_components: usize,
}

/// Protected-Vortex scope-split emitted when a frustrated cycle lies strictly inside the
/// Two-Eyed anchored core.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeSplit {
    pub cycle_edges: Vec<String>,
    pub cycle_nodes: Vec<String>,
    pub seam_edge: String,
    pub context_sheets: [u8; 2],
}

/// Weiqi `aji` trace for a captured zero-liberty zombie-belief cluster behind retired walls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AjiTrace {
    pub captured_nodes: Vec<String>,
    pub boundary_walls: Vec<String>,
    pub external_liberties: usize,
    pub surviving_eyes: usize,
}

/// Max-Shannon-entropy Ko-Threat active disambiguation query between two proposition nodes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KoThreatQuery {
    pub u: String,
    pub w: String,
    pub information_gain_bits: f64,
}

/// One frustrated fundamental chord `(chord_edge_id, fundamental_cycle_edge_ids)`.
pub type FrustratedChord = (String, Vec<String>);

/// Result of [`WeiqiGaugeKernel::spanning_tree_holonomy`]: `(gauge_spins, frustrated_chords)`.
pub type SpanningTreeHolonomy = (BTreeMap<String, i8>, Vec<FrustratedChord>);

/// Full structured output of [`WeiqiGaugeKernel::run`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeiqiGaugeOutcome {
    pub retired_walls: BTreeSet<String>,
    pub zombies_captured: BTreeSet<String>,
    pub aji_traces: Vec<AjiTrace>,
    pub live_canon: BTreeSet<String>,
    pub two_eyed_core: BTreeSet<String>,
    pub excised_eids: Vec<String>,
    pub scope_splits: Vec<ScopeSplit>,
    pub ko_ties: Vec<String>,
    pub spins: BTreeMap<String, i8>,
    pub spec_before: SignedLaplacianSpectrum,
    pub spec_after: SignedLaplacianSpectrum,
}

// ---------------------------------------------------------------------------
// Pure-Rust Symmetric Eigensolver for Smallest Eigenvalue lambda_0
// ---------------------------------------------------------------------------

/// Count eigenvalues strictly less than `mu` of a symmetric tridiagonal matrix with diagonal `d`
/// and squared off-diagonal `e_sq` (`e_sq[0]` unused, `e_sq[i] = e[i]^2` for `i >= 1`).
fn sturm_count_lt(d: &[f64], e_sq: &[f64], mu: f64) -> usize {
    let n = d.len();
    if n == 0 {
        return 0;
    }
    let mut count = 0usize;
    let mut q = d[0] - mu;
    if q < 0.0 {
        count += 1;
    }
    for i in 1..n {
        if e_sq[i] == 0.0 {
            q = d[i] - mu;
        } else {
            let denom = if q == 0.0 { 1e-300 } else { q };
            q = (d[i] - mu) - e_sq[i] / denom;
        }
        if q < 0.0 {
            count += 1;
        }
    }
    count
}

/// Compute the exact smallest eigenvalue of a real symmetric tridiagonal matrix `(d, e)` via
/// Sturm-sequence bisection (`e[0]` unused, `e[i]` is off-diagonal `(i-1, i)`).
fn tridiagonal_smallest_eigenvalue(d: &[f64], e: &[f64]) -> f64 {
    let n = d.len();
    if n == 0 {
        return 0.0;
    }
    if n == 1 {
        return d[0];
    }
    let mut e_sq = vec![0.0f64; n];
    let mut lo = f64::INFINITY;
    let mut hi = f64::INFINITY;
    for i in 0..n {
        let left = if i > 0 { e[i].abs() } else { 0.0 };
        let right = if i + 1 < n { e[i + 1].abs() } else { 0.0 };
        if i > 0 {
            e_sq[i] = e[i] * e[i];
        }
        lo = lo.min(d[i] - left - right);
        hi = hi.min(d[i]);
    }
    lo -= 1.0;
    hi += 1e-9;
    // Guarantee brackets hold even under extreme rounding.
    while sturm_count_lt(d, &e_sq, lo) > 0 {
        lo -= (hi - lo).abs().max(1.0);
    }
    while sturm_count_lt(d, &e_sq, hi) == 0 {
        hi += (hi - lo).abs().max(1.0);
    }
    for _ in 0..64 {
        let mid = 0.5 * (lo + hi);
        if mid == lo || mid == hi {
            break;
        }
        if sturm_count_lt(d, &e_sq, mid) >= 1 {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    0.5 * (lo + hi)
}

/// Reduce a dense symmetric `n x n` matrix `a` (row-major, overwritten in place) to symmetric
/// tridiagonal form `(d, e)` via Householder reflections and return its exact smallest eigenvalue.
fn dense_symmetric_smallest_eigenvalue(n: usize, a: &mut [f64]) -> f64 {
    if n == 0 {
        return 0.0;
    }
    if n == 1 {
        return a[0];
    }
    let mut d = vec![0.0f64; n];
    let mut e = vec![0.0f64; n];
    let mut v = vec![0.0f64; n];
    let mut p = vec![0.0f64; n];

    for k in 0..n.saturating_sub(2) {
        let m = n - k - 1;
        let mut sigma = 0.0f64;
        for i in (k + 1)..n {
            let val = a[i * n + k];
            sigma += val * val;
        }
        if sigma <= 1e-30 {
            e[k + 1] = 0.0;
            continue;
        }
        let x0 = a[(k + 1) * n + k];
        let norm_x = sigma.sqrt();
        let alpha = if x0 >= 0.0 { -norm_x } else { norm_x };
        e[k + 1] = alpha;

        v[0] = x0 - alpha;
        for j in 1..m {
            v[j] = a[(k + 1 + j) * n + k];
        }
        let mut v_norm_sq = 0.0f64;
        for &vj in &v[..m] {
            v_norm_sq += vj * vj;
        }
        if v_norm_sq <= 1e-30 {
            continue;
        }
        let beta = 2.0 / v_norm_sq;

        // p = beta * A_sub * v
        for (i, pi) in p.iter_mut().enumerate().take(m) {
            let row_off = (k + 1 + i) * n + (k + 1);
            let mut sum = 0.0f64;
            for (j, &vj) in v.iter().enumerate().take(m) {
                sum += a[row_off + j] * vj;
            }
            *pi = beta * sum;
        }

        // K = 0.5 * beta * (v^T p); w = p - K * v (stored back into p)
        let vt_p: f64 = v
            .iter()
            .take(m)
            .zip(p.iter().take(m))
            .map(|(x, y)| x * y)
            .sum();
        let factor = 0.5 * beta * vt_p;
        for (pi, &vi) in p.iter_mut().take(m).zip(v.iter().take(m)) {
            *pi -= factor * vi;
        }

        // A_sub -= v w^T + w v^T
        for i in 0..m {
            let row_off = (k + 1 + i) * n + (k + 1);
            let vi = v[i];
            let wi = p[i];
            for j in 0..m {
                a[row_off + j] -= vi * p[j] + wi * v[j];
            }
        }
    }

    for i in 0..n {
        d[i] = a[i * n + i];
    }
    if n >= 2 {
        e[n - 1] = a[(n - 2) * n + (n - 1)];
    }

    tridiagonal_smallest_eigenvalue(&d, &e).max(0.0)
}

/// Sparse Lanczos with double Modified Gram-Schmidt reorthogonalization for the smallest
/// eigenvalue of $L_\sigma$ on large frustrated components (`n > DENSE_EIG_MAX_N`).
fn sparse_laplacian_lanczos_smallest_eigenvalue(n: usize, adj: &[Vec<(usize, i8)>]) -> f64 {
    let steps = n.min(LANCZOS_MAX_STEPS);
    let mut deg = vec![0.0f64; n];
    for (u, nbrs) in adj.iter().enumerate() {
        deg[u] = nbrs.len() as f64;
    }

    // Deterministic non-constant unit starting vector.
    let mut q0 = vec![0.0f64; n];
    let mut nrm2 = 0.0f64;
    for (i, slot) in q0.iter_mut().enumerate() {
        let h = ((i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 53) as f64 / 2048.0;
        let val = 0.5 + h;
        *slot = val;
        nrm2 += val * val;
    }
    let inv = 1.0 / nrm2.sqrt().max(1e-30);
    for slot in &mut q0 {
        *slot *= inv;
    }

    let mut basis: Vec<Vec<f64>> = Vec::with_capacity(steps);
    basis.push(q0);
    let mut alpha = Vec::with_capacity(steps);
    let mut beta = vec![0.0f64];
    let mut w = vec![0.0f64; n];

    for j in 0..steps {
        let qj = &basis[j];
        // w = L_sigma * qj
        for u in 0..n {
            let mut acc = deg[u] * qj[u];
            for &(v, sgn) in &adj[u] {
                acc -= (sgn as f64) * qj[v];
            }
            w[u] = acc;
        }
        let a_j: f64 = w.iter().zip(qj.iter()).map(|(x, y)| x * y).sum();
        alpha.push(a_j);

        // Two-pass Modified Gram-Schmidt against all previous basis vectors.
        for _ in 0..2 {
            for prev in &basis {
                let proj: f64 = w.iter().zip(prev.iter()).map(|(x, y)| x * y).sum();
                for (wi, pi) in w.iter_mut().zip(prev.iter()) {
                    *wi -= proj * pi;
                }
            }
        }

        let b_next = w.iter().map(|x| x * x).sum::<f64>().sqrt();
        if b_next <= 1e-12 || j + 1 == steps {
            break;
        }
        beta.push(b_next);
        let next_q: Vec<f64> = w.iter().map(|x| x / b_next).collect();
        basis.push(next_q);
    }

    tridiagonal_smallest_eigenvalue(&alpha, &beta).max(0.0)
}

/// Exact BFS 2-coloring structural balance check on a connected signed component `0..n`.
fn component_is_balanced(n: usize, adj: &[Vec<(usize, i8)>]) -> bool {
    let mut color = vec![0i8; n];
    let mut q = VecDeque::new();
    color[0] = 1;
    q.push_back(0usize);
    while let Some(u) = q.pop_front() {
        let cu = color[u];
        for &(v, sgn) in &adj[u] {
            let expected = cu * sgn;
            if color[v] == 0 {
                color[v] = expected;
                q.push_back(v);
            } else if color[v] != expected {
                return false;
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// WeiqiGaugeKernel Implementation
// ---------------------------------------------------------------------------

/// Exact discrete $\mathbb{Z}_2$ Harary Sheaf + Two-Eyed Weiqi + Ko-Threat epistemic kernel.
#[derive(Clone, Debug)]
pub struct WeiqiGaugeKernel {
    pub nodes: BTreeMap<String, EpistemicNode>,
    pub edges: BTreeMap<String, EpistemicEdge>,
    include_rebuttals: bool,
    max_cycle_len: usize,
}

impl WeiqiGaugeKernel {
    /// Construct a kernel from nodes and edges (default: `include_rebuttals = true`,
    /// `max_cycle_len = 6`).
    pub fn new(nodes: BTreeMap<String, EpistemicNode>, edges: Vec<EpistemicEdge>) -> Self {
        let edge_map = edges
            .into_iter()
            .map(|e| (e.edge_id.clone(), e))
            .collect::<BTreeMap<_, _>>();
        Self {
            nodes,
            edges: edge_map,
            include_rebuttals: true,
            max_cycle_len: DEFAULT_MAX_CYCLE_LEN,
        }
    }

    /// Configure whether rebuttal relations (`stet:rebuttal_to`, `stet:refutes`, `refutes`) carry
    /// negative polarity (`true` by default).
    pub fn with_include_rebuttals(mut self, include_rebuttals: bool) -> Self {
        self.include_rebuttals = include_rebuttals;
        self
    }

    /// Configure maximum cycle length for shortest frustrated-cycle localization (`2..=6`).
    pub fn with_max_cycle_len(mut self, max_cycle_len: usize) -> Self {
        self.max_cycle_len = max_cycle_len.clamp(2, 6);
        self
    }

    #[inline]
    fn edge_polarity(&self, e: &EpistemicEdge) -> Option<i8> {
        relation_polarity_with_rebuttals(&e.relation, self.include_rebuttals)
    }

    /// Compute the Signed $\mathbb{Z}_2$ Harary Sheaf Laplacian $L_\sigma = D - A_\sigma$ spectrum
    /// across connected components of `(active_n, active_e)`.
    pub fn signed_laplacian_spectrum(
        &self,
        active_n: &BTreeSet<String>,
        active_e: &BTreeSet<String>,
    ) -> SignedLaplacianSpectrum {
        let mut adj: BTreeMap<&str, Vec<(&str, i8)>> = BTreeMap::new();
        for eid in active_e {
            let Some(e) = self.edges.get(eid) else {
                continue;
            };
            let Some(pol) = self.edge_polarity(e) else {
                continue;
            };
            if active_n.contains(&e.u) && active_n.contains(&e.v) && e.u != e.v {
                adj.entry(e.u.as_str())
                    .or_default()
                    .push((e.v.as_str(), pol));
                adj.entry(e.v.as_str())
                    .or_default()
                    .push((e.u.as_str(), pol));
            }
        }

        let mut seen: HashSet<&str> = HashSet::with_capacity(active_n.len());
        let mut max_l0 = 0.0f64;
        let mut n_frust = 0usize;

        for s in active_n {
            if !seen.insert(s.as_str()) {
                continue;
            }
            let mut comp: Vec<&str> = Vec::new();
            let mut q = VecDeque::new();
            q.push_back(s.as_str());
            while let Some(x) = q.pop_front() {
                comp.push(x);
                if let Some(nbrs) = adj.get(x) {
                    for &(y, _) in nbrs {
                        if seen.insert(y) {
                            q.push_back(y);
                        }
                    }
                }
            }
            if comp.len() < 2 {
                continue;
            }
            let idx: HashMap<&str, usize> = comp.iter().enumerate().map(|(i, &u)| (u, i)).collect();
            let n = comp.len();
            let mut local_adj: Vec<Vec<(usize, i8)>> = vec![Vec::new(); n];
            for (iu, &u) in comp.iter().enumerate() {
                if let Some(nbrs) = adj.get(u) {
                    for &(v, sgn) in nbrs {
                        if let Some(&iv) = idx.get(v) {
                            local_adj[iu].push((iv, sgn));
                        }
                    }
                }
            }

            if component_is_balanced(n, &local_adj) {
                continue;
            }

            n_frust += 1;
            let l0 = if n <= DENSE_EIG_MAX_N {
                let mut mat = vec![0.0f64; n * n];
                for (iu, nbrs) in local_adj.iter().enumerate() {
                    for &(iv, sgn) in nbrs {
                        mat[iu * n + iu] += 1.0;
                        mat[iu * n + iv] -= sgn as f64;
                    }
                }
                dense_symmetric_smallest_eigenvalue(n, &mut mat)
            } else {
                sparse_laplacian_lanczos_smallest_eigenvalue(n, &local_adj)
            };
            if l0 > max_l0 {
                max_l0 = l0;
            }
        }

        SignedLaplacianSpectrum {
            max_lambda0: max_l0,
            is_flat: n_frust == 0 && max_l0 <= FLAT_EPS,
            frustrated_components: n_frust,
        }
    }

    /// Max-provenance Kruskal spanning-forest gauge-fixing and fundamental-cycle holonomy.
    ///
    /// Returns `(gauge_spins, frustrated_chords)` where each frustrated chord entry is
    /// `(chord_edge_id, fundamental_cycle_edge_ids)`.
    pub fn spanning_tree_holonomy(
        &self,
        active_n: &BTreeSet<String>,
        active_e: &BTreeSet<String>,
    ) -> SpanningTreeHolonomy {
        let mut signed: Vec<(&EpistemicEdge, i8)> = active_e
            .iter()
            .filter_map(|eid| self.edges.get(eid))
            .filter_map(|e| {
                let pol = self.edge_polarity(e)?;
                if active_n.contains(&e.u) && active_n.contains(&e.v) && e.u != e.v {
                    Some((e, pol))
                } else {
                    None
                }
            })
            .collect();

        signed.sort_by(|(a, pa), (b, pb)| {
            b.weight()
                .total_cmp(&a.weight())
                .then_with(|| (*pb).max(0).cmp(&(*pa).max(0)))
                .then_with(|| a.edge_id.cmp(&b.edge_id))
        });

        // Integer-indexed Disjoint-Set Union for Kruskal spanning forest.
        let nodes_vec: Vec<&str> = active_n.iter().map(String::as_str).collect();
        let idx_map: HashMap<&str, usize> =
            nodes_vec.iter().enumerate().map(|(i, &u)| (u, i)).collect();
        let mut par: Vec<usize> = (0..nodes_vec.len()).collect();
        fn find(par: &mut [usize], mut x: usize) -> usize {
            while par[x] != x {
                par[x] = par[par[x]];
                x = par[x];
            }
            x
        }

        let mut tadj: Vec<Vec<(usize, &str, i8)>> = vec![Vec::new(); nodes_vec.len()];
        let mut chords: Vec<(&EpistemicEdge, i8)> = Vec::new();
        for (e, pol) in signed {
            let iu = idx_map[e.u.as_str()];
            let iv = idx_map[e.v.as_str()];
            let ru = find(&mut par, iu);
            let rv = find(&mut par, iv);
            if ru != rv {
                par[ru] = rv;
                tadj[iu].push((iv, e.edge_id.as_str(), pol));
                tadj[iv].push((iu, e.edge_id.as_str(), pol));
            } else {
                chords.push((e, pol));
            }
        }

        let mut gauge_vec: Vec<i8> = vec![0; nodes_vec.len()];
        for start in 0..nodes_vec.len() {
            if gauge_vec[start] != 0 {
                continue;
            }
            gauge_vec[start] = 1;
            let mut q = VecDeque::new();
            q.push_back(start);
            while let Some(x) = q.pop_front() {
                let gx = gauge_vec[x];
                for &(y, _, sgn) in &tadj[x] {
                    if gauge_vec[y] == 0 {
                        gauge_vec[y] = gx * sgn;
                        q.push_back(y);
                    }
                }
            }
        }

        let mut frustrated = Vec::new();
        for (e, pol) in chords {
            let iu = idx_map[e.u.as_str()];
            let iv = idx_map[e.v.as_str()];
            if gauge_vec[iu] * pol * gauge_vec[iv] == -1 {
                // BFS tree path from iu to iv.
                let mut prev: Vec<Option<(usize, &str)>> = vec![None; nodes_vec.len()];
                let mut visited = vec![false; nodes_vec.len()];
                let mut q = VecDeque::new();
                visited[iu] = true;
                q.push_back(iu);
                while let Some(x) = q.pop_front() {
                    if x == iv {
                        break;
                    }
                    for &(y, eid, _) in &tadj[x] {
                        if !visited[y] {
                            visited[y] = true;
                            prev[y] = Some((x, eid));
                            q.push_back(y);
                        }
                    }
                }
                let mut path = Vec::new();
                let mut cur = iv;
                while let Some((p, eid)) = prev[cur] {
                    path.push(eid.to_owned());
                    cur = p;
                }
                path.reverse();
                path.push(e.edge_id.clone());
                frustrated.push((e.edge_id.clone(), path));
            }
        }

        let gauge = nodes_vec
            .into_iter()
            .enumerate()
            .map(|(i, u)| (u.to_owned(), gauge_vec[i]))
            .collect();
        (gauge, frustrated)
    }

    /// Localize shortest vertex-simple frustrated cycles of lengths `2..=max_len`.
    pub fn find_shortest_frustrated_cycles(
        &self,
        active_n: &BTreeSet<String>,
        active_e: &BTreeSet<String>,
        max_len: usize,
    ) -> Vec<Vec<String>> {
        let max_len = max_len.max(2);
        let (_, fchords) = self.spanning_tree_holonomy(active_n, active_e);
        if fchords.is_empty() {
            return Vec::new();
        }

        let mut adj: BTreeMap<&str, Vec<(&str, &str, i8)>> = BTreeMap::new();
        for eid in active_e {
            let Some(e) = self.edges.get(eid) else {
                continue;
            };
            let Some(pol) = self.edge_polarity(e) else {
                continue;
            };
            if active_n.contains(&e.u) && active_n.contains(&e.v) && e.u != e.v {
                adj.entry(e.u.as_str())
                    .or_default()
                    .push((e.v.as_str(), e.edge_id.as_str(), pol));
                adj.entry(e.v.as_str())
                    .or_default()
                    .push((e.u.as_str(), e.edge_id.as_str(), pol));
            }
        }
        for nbrs in adj.values_mut() {
            nbrs.sort_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(b.0)));
        }

        let seed_eids: BTreeSet<&str> = fchords
            .iter()
            .flat_map(|(_, cyc)| cyc.iter().map(String::as_str))
            .collect();

        let mut cycles: BTreeSet<Vec<String>> = BTreeSet::new();
        for eid in seed_eids {
            let Some(e) = self.edges.get(eid) else {
                continue;
            };
            let Some(e_pol) = self.edge_polarity(e) else {
                continue;
            };
            let mut best_d = max_len;
            let mut q: VecDeque<(&str, i8, Vec<&str>, Vec<&str>)> = VecDeque::new();
            let mut seen: HashMap<(&str, i8), usize> = HashMap::new();
            q.push_back((e.u.as_str(), 1, vec![e.u.as_str()], Vec::new()));
            seen.insert((e.u.as_str(), 1), 0);

            while let Some((x, p, vp, ep)) = q.pop_front() {
                let d = ep.len();
                if d >= best_d || d + 2 > max_len {
                    continue;
                }
                let Some(nbrs) = adj.get(x) else {
                    continue;
                };
                for &(y, ne, sgn) in nbrs {
                    if ne == eid {
                        continue;
                    }
                    let np = p * sgn;
                    if y == e.v.as_str() {
                        if np == -e_pol {
                            let mut cyc: Vec<String> = ep
                                .iter()
                                .copied()
                                .chain([ne, eid])
                                .map(str::to_owned)
                                .collect();
                            cyc.sort();
                            cycles.insert(cyc);
                            best_d = d + 1;
                        }
                        continue;
                    }
                    if vp.contains(&y) || seen.get(&(y, np)).copied().unwrap_or(usize::MAX) < d + 1
                    {
                        continue;
                    }
                    seen.insert((y, np), d + 1);
                    let mut next_vp = vp.clone();
                    next_vp.push(y);
                    let mut next_ep = ep.clone();
                    next_ep.push(ne);
                    q.push_back((y, np, next_vp, next_ep));
                }
            }
        }

        if cycles.is_empty() {
            for (_, mut cyc) in fchords {
                cyc.sort();
                cycles.insert(cyc);
            }
        }

        let mut out: Vec<Vec<String>> = cycles.into_iter().collect();
        out.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        out
    }

    /// Exact Menger vertex-disjoint path count from `src` to `anchors \ {src}` over positive
    /// edges `pos_e`, capped at `cap` (default `2` for Weiqi Two-Eyed life).
    ///
    /// Uses vertex-splitting (`u_in -> u_out` capacity `1`) with Edmonds-Karp max-flow:
    /// - When `|targets| == 1` (single root anchor, e.g., Credo DAG): finds up to `cap`
    ///   internally vertex-disjoint paths from `src` to that single root (`root_in -> T` cap `cap`).
    /// - When `|targets| >= 2`: enforces unit total vertex capacity on every non-`src` node
    ///   (including target anchors via `t_out -> T` capacity `1`), so a single cut-vertex anchor
    ///   can NEVER carry two paths.
    pub fn vertex_disjoint_anchor_paths(
        &self,
        src: &str,
        active_n: &BTreeSet<String>,
        pos_e: &BTreeSet<String>,
        anchors: &BTreeSet<String>,
        cap: usize,
    ) -> usize {
        self.vertex_disjoint_anchor_paths_inner(src, active_n, pos_e, anchors, cap, true)
    }

    fn vertex_disjoint_anchor_paths_inner(
        &self,
        src: &str,
        active_n: &BTreeSet<String>,
        pos_e: &BTreeSet<String>,
        anchors: &BTreeSet<String>,
        cap: usize,
        allow_single_target: bool,
    ) -> usize {
        if cap == 0 || !active_n.contains(src) {
            return 0;
        }
        let target_count = anchors
            .iter()
            .filter(|a| a.as_str() != src && active_n.contains(a.as_str()))
            .count();
        if target_count == 0 {
            return 0;
        }

        let nodes_vec: Vec<&str> = active_n.iter().map(String::as_str).collect();
        let idx_map: HashMap<&str, usize> =
            nodes_vec.iter().enumerate().map(|(i, &u)| (u, i)).collect();
        let n = nodes_vec.len();
        let Some(&src_idx) = idx_map.get(src) else {
            return 0;
        };

        let mut adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
        for eid in pos_e {
            let Some(e) = self.edges.get(eid) else {
                continue;
            };
            if self.edge_polarity(e) != Some(1) || e.u == e.v {
                continue;
            }
            if let (Some(&iu), Some(&iv)) = (idx_map.get(e.u.as_str()), idx_map.get(e.v.as_str())) {
                adj[iu].insert(iv);
                adj[iv].insert(iu);
            }
        }

        // Flow network vertices: 2*i = i#in, 2*i + 1 = i#out, 2*n = SINK.
        let sink = 2 * n;
        let source = 2 * src_idx + 1;
        let total_v = 2 * n + 1;

        #[derive(Clone)]
        struct FlowEdge {
            to: usize,
            rev: usize,
            cap: usize,
        }
        let mut graph: Vec<Vec<FlowEdge>> = vec![Vec::new(); total_v];
        let add_arc = |g: &mut Vec<Vec<FlowEdge>>, a: usize, b: usize, c: usize| {
            let rev_a = g[b].len();
            let rev_b = g[a].len();
            g[a].push(FlowEdge {
                to: b,
                rev: rev_a,
                cap: c,
            });
            g[b].push(FlowEdge {
                to: a,
                rev: rev_b,
                cap: 0,
            });
        };

        let single_target = allow_single_target && target_count == 1;
        for (i, &u_id) in nodes_vec.iter().enumerate() {
            let u_in = 2 * i;
            let u_out = 2 * i + 1;
            let is_target = i != src_idx && anchors.contains(u_id);
            if i != src_idx {
                add_arc(&mut graph, u_in, u_out, 1);
            }
            if is_target {
                if single_target {
                    add_arc(&mut graph, u_in, sink, cap);
                } else {
                    add_arc(&mut graph, u_out, sink, 1);
                }
            }
            for &j in &adj[i] {
                if j != src_idx {
                    add_arc(&mut graph, u_out, 2 * j, 1);
                }
            }
        }

        let mut flow = 0usize;
        let mut par_node = vec![usize::MAX; total_v];
        let mut par_edge = vec![usize::MAX; total_v];
        let mut q = VecDeque::new();

        while flow < cap {
            par_node.fill(usize::MAX);
            q.clear();
            par_node[source] = source;
            q.push_back(source);

            while let Some(x) = q.pop_front() {
                if x == sink {
                    break;
                }
                for (ei, edge) in graph[x].iter().enumerate() {
                    if edge.cap > 0 && par_node[edge.to] == usize::MAX {
                        par_node[edge.to] = x;
                        par_edge[edge.to] = ei;
                        q.push_back(edge.to);
                    }
                }
            }
            if par_node[sink] == usize::MAX {
                break;
            }
            let mut cur = sink;
            while cur != source {
                let p = par_node[cur];
                let ei = par_edge[cur];
                let rev = graph[p][ei].rev;
                graph[p][ei].cap -= 1;
                graph[cur][rev].cap += 1;
                cur = p;
            }
            flow += 1;
        }
        flow
    }

    /// Compute the Two-Eyed anchored core: anchor roots having $\ge 2$ vertex-disjoint positive
    /// anchored paths to distinct anchor roots.
    ///
    /// Exact acceleration: iteratively peels non-anchor dead-end leaves (`deg < 2`, which can never
    /// lie on any simple path between anchors), decomposes into connected components over `cpos`,
    /// skips anchors with peeled degree `< 2`, and runs Menger max-flow strictly on each component.
    /// Mathematically identical to running global Menger flow per anchor while running `~100x`
    /// faster on sparse multi-thousand-node vaults.
    pub fn compute_two_eyed_core(
        &self,
        active_n: &BTreeSet<String>,
        active_e: &BTreeSet<String>,
    ) -> BTreeSet<String> {
        let anchors: BTreeSet<String> = active_n
            .iter()
            .filter(|u| {
                self.nodes
                    .get(*u)
                    .is_some_and(|n| is_anchored_provenance(&n.provenance) && n.is_anchor_root)
            })
            .cloned()
            .collect();
        if anchors.len() < 3 {
            return BTreeSet::new();
        }
        let cpos: Vec<&EpistemicEdge> = active_e
            .iter()
            .filter_map(|eid| self.edges.get(eid))
            .filter(|e| {
                self.edge_polarity(e) == Some(1)
                    && is_anchored_provenance(&e.provenance)
                    && active_n.contains(&e.u)
                    && active_n.contains(&e.v)
                    && e.u != e.v
            })
            .collect();
        if cpos.is_empty() {
            return BTreeSet::new();
        }

        let mut adj: HashMap<&str, BTreeSet<&str>> = HashMap::new();
        for e in &cpos {
            adj.entry(e.u.as_str()).or_default().insert(e.v.as_str());
            adj.entry(e.v.as_str()).or_default().insert(e.u.as_str());
        }

        // Exact dead-end leaf peel: remove non-anchor vertices with degree < 2 (anchors are never
        // peeled because a degree-1 anchor can still terminate one vertex-disjoint path).
        let mut peeled: HashSet<&str> = HashSet::new();
        let mut q: VecDeque<&str> = adj
            .iter()
            .filter(|(&u, nbrs)| !anchors.contains(u) && nbrs.len() < 2)
            .map(|(&u, _)| u)
            .collect();
        while let Some(u) = q.pop_front() {
            if !peeled.insert(u) {
                continue;
            }
            if let Some(nbrs) = adj.remove(u) {
                for v in nbrs {
                    if let Some(vnbrs) = adj.get_mut(v) {
                        vnbrs.remove(u);
                        if !anchors.contains(v) && vnbrs.len() < 2 && !peeled.contains(v) {
                            q.push_back(v);
                        }
                    }
                }
            }
        }

        // Decompose remaining peeled graph into connected components and run Menger per component.
        let mut comp_id: HashMap<&str, usize> = HashMap::new();
        let mut comp_nodes: Vec<BTreeSet<String>> = Vec::new();
        for &start in adj.keys() {
            if comp_id.contains_key(start) || adj[start].is_empty() {
                continue;
            }
            let cid = comp_nodes.len();
            let mut cset: BTreeSet<String> = BTreeSet::new();
            let mut bfs = VecDeque::new();
            comp_id.insert(start, cid);
            bfs.push_back(start);
            while let Some(x) = bfs.pop_front() {
                cset.insert(x.to_owned());
                if let Some(nbrs) = adj.get(x) {
                    for &y in nbrs {
                        if !comp_id.contains_key(y) {
                            comp_id.insert(y, cid);
                            bfs.push_back(y);
                        }
                    }
                }
            }
            comp_nodes.push(cset);
        }

        let mut comp_edges: Vec<BTreeSet<String>> = vec![BTreeSet::new(); comp_nodes.len()];
        for e in &cpos {
            if let (Some(&cu), Some(&cv)) = (comp_id.get(e.u.as_str()), comp_id.get(e.v.as_str())) {
                if cu == cv {
                    comp_edges[cu].insert(e.edge_id.clone());
                }
            }
        }

        let mut two_eyed = BTreeSet::new();
        for (cid, cn) in comp_nodes.iter().enumerate() {
            let comp_anchors: BTreeSet<String> = cn
                .iter()
                .filter(|u| anchors.contains(*u))
                .cloned()
                .collect();
            if comp_anchors.len() < 3 {
                continue;
            }
            let ce = &comp_edges[cid];
            for u in &comp_anchors {
                if adj.get(u.as_str()).is_none_or(|nbrs| nbrs.len() < 2) {
                    continue;
                }
                if self.vertex_disjoint_anchor_paths_inner(u, cn, ce, &comp_anchors, 2, false) >= 2
                {
                    two_eyed.insert(u.clone());
                }
            }
        }
        two_eyed
    }

    /// Weiqi zero-liberty zombie-belief capture-and-clear with `aji` traces.
    ///
    /// Finds every live positive-connected component touching a retired `supersedes` boundary wall
    /// that has `0` surviving anchored eyes (`is_anchor_root && is_anchored_provenance`).
    pub fn capture_and_clear(
        &self,
        retired: &BTreeSet<String>,
        excised: &BTreeSet<String>,
    ) -> (BTreeSet<String>, Vec<AjiTrace>) {
        let live: BTreeSet<String> = self
            .nodes
            .keys()
            .filter(|id| !retired.contains(*id))
            .cloned()
            .collect();

        let mut pos_adj: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        let mut wall_touch: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();

        for (eid, e) in &self.edges {
            if excised.contains(eid) || e.is_retirement() || self.edge_polarity(e) != Some(1) {
                continue;
            }
            let u_live = live.contains(&e.u);
            let v_live = live.contains(&e.v);
            let u_ret = retired.contains(&e.u);
            let v_ret = retired.contains(&e.v);
            if u_live && v_ret {
                wall_touch
                    .entry(e.u.as_str())
                    .or_default()
                    .insert(e.v.as_str());
            } else if v_live && u_ret {
                wall_touch
                    .entry(e.v.as_str())
                    .or_default()
                    .insert(e.u.as_str());
            } else if u_live && v_live && e.u != e.v {
                pos_adj
                    .entry(e.u.as_str())
                    .or_default()
                    .insert(e.v.as_str());
                pos_adj
                    .entry(e.v.as_str())
                    .or_default()
                    .insert(e.u.as_str());
            }
        }

        let mut seen: HashSet<&str> = HashSet::with_capacity(live.len());
        let mut captured: BTreeSet<String> = BTreeSet::new();
        let mut aji: Vec<AjiTrace> = Vec::new();

        for s in &live {
            if !seen.insert(s.as_str()) {
                continue;
            }
            let mut comp: BTreeSet<&str> = BTreeSet::new();
            let mut q = VecDeque::new();
            q.push_back(s.as_str());
            while let Some(x) = q.pop_front() {
                comp.insert(x);
                if let Some(nbrs) = pos_adj.get(x) {
                    for &y in nbrs {
                        if seen.insert(y) {
                            q.push_back(y);
                        }
                    }
                }
            }

            let eyes = comp
                .iter()
                .filter(|&&u| {
                    self.nodes
                        .get(u)
                        .is_some_and(|n| n.is_anchor_root && is_anchored_provenance(&n.provenance))
                })
                .count();
            let mut walls: BTreeSet<String> = BTreeSet::new();
            for &u in &comp {
                if let Some(ws) = wall_touch.get(u) {
                    for &w in ws {
                        walls.insert(w.to_owned());
                    }
                }
            }
            if !walls.is_empty() && eyes == 0 {
                let comp_owned: Vec<String> = comp.iter().map(|&u| u.to_owned()).collect();
                for u in &comp_owned {
                    captured.insert(u.clone());
                }
                aji.push(AjiTrace {
                    captured_nodes: comp_owned,
                    boundary_walls: walls.into_iter().collect(),
                    external_liberties: 0,
                    surviving_eyes: 0,
                });
            }
        }

        (captured, aji)
    }

    /// Build a Stage-2 initial spin gauge over `(active_n, work_e)` by locking `core_flat_e`
    /// edges into the Kruskal spanning forest first, then seeding BFS from `two_eyed` nodes using
    /// `core_g` signs so every connected component touching `two_eyed` propagates outward
    /// consistent with `core_g` (never splicing an independent `tree_g` against `core_g`).
    fn core_anchored_spanning_gauge(
        &self,
        active_n: &BTreeSet<String>,
        work_e: &BTreeSet<String>,
        two_eyed: &BTreeSet<String>,
        core_flat_e: &BTreeSet<String>,
        core_g: &BTreeMap<String, i8>,
    ) -> BTreeMap<String, i8> {
        let mut signed: Vec<(&EpistemicEdge, i8, bool)> = work_e
            .iter()
            .filter_map(|eid| self.edges.get(eid))
            .filter_map(|e| {
                let pol = self.edge_polarity(e)?;
                if active_n.contains(&e.u) && active_n.contains(&e.v) && e.u != e.v {
                    Some((e, pol, core_flat_e.contains(&e.edge_id)))
                } else {
                    None
                }
            })
            .collect();

        signed.sort_by(|(a, pa, a_core), (b, pb, b_core)| {
            b_core
                .cmp(a_core)
                .then_with(|| b.weight().total_cmp(&a.weight()))
                .then_with(|| (*pb).max(0).cmp(&(*pa).max(0)))
                .then_with(|| a.edge_id.cmp(&b.edge_id))
        });

        let nodes_vec: Vec<&str> = active_n.iter().map(String::as_str).collect();
        let idx_map: HashMap<&str, usize> =
            nodes_vec.iter().enumerate().map(|(i, &u)| (u, i)).collect();
        let mut par: Vec<usize> = (0..nodes_vec.len()).collect();
        fn find(par: &mut [usize], mut x: usize) -> usize {
            while par[x] != x {
                par[x] = par[par[x]];
                x = par[x];
            }
            x
        }

        let mut tadj: Vec<Vec<(usize, i8)>> = vec![Vec::new(); nodes_vec.len()];
        for (e, pol, _) in signed {
            let iu = idx_map[e.u.as_str()];
            let iv = idx_map[e.v.as_str()];
            let ru = find(&mut par, iu);
            let rv = find(&mut par, iv);
            if ru != rv {
                par[ru] = rv;
                tadj[iu].push((iv, pol));
                tadj[iv].push((iu, pol));
            }
        }

        let mut gauge_vec: Vec<i8> = vec![0; nodes_vec.len()];
        let propagate = |start: usize, init_sign: i8, gvec: &mut [i8]| {
            gvec[start] = init_sign;
            let mut q = VecDeque::new();
            q.push_back(start);
            while let Some(x) = q.pop_front() {
                let gx = gvec[x];
                for &(y, sgn) in &tadj[x] {
                    if gvec[y] == 0 {
                        gvec[y] = gx * sgn;
                        q.push_back(y);
                    }
                }
            }
        };

        // Seed connected components touching `two_eyed` from `core_g` first.
        for u in two_eyed {
            if let Some(&start) = idx_map.get(u.as_str()) {
                if gauge_vec[start] == 0 {
                    let init_sign = core_g.get(u).copied().unwrap_or(1);
                    propagate(start, init_sign, &mut gauge_vec);
                }
            }
        }
        // Components completely disjoint from `two_eyed` pick their own arbitrary `+1` root.
        for start in 0..nodes_vec.len() {
            if gauge_vec[start] == 0 {
                propagate(start, 1, &mut gauge_vec);
            }
        }

        nodes_vec
            .into_iter()
            .enumerate()
            .map(|(i, u)| (u.to_owned(), gauge_vec[i]))
            .collect()
    }

    /// Execute the full 3-stage discrete Weiqi-Gauge Epistemic Kernel.
    pub fn run(&self) -> WeiqiGaugeOutcome {
        let retired: BTreeSet<String> = self
            .edges
            .values()
            .filter(|e| {
                e.is_retirement()
                    && is_anchored_provenance(&e.provenance)
                    && self.nodes.contains_key(&e.u)
                    && self.nodes.contains_key(&e.v)
                    && e.u != e.v
            })
            .map(|e| e.v.clone())
            .collect();

        let active_n: BTreeSet<String> = self
            .nodes
            .keys()
            .filter(|id| !retired.contains(*id))
            .cloned()
            .collect();

        let active_e: BTreeSet<String> = self
            .edges
            .iter()
            .filter(|(_, e)| {
                self.edge_polarity(e).is_some()
                    && active_n.contains(&e.u)
                    && active_n.contains(&e.v)
                    && e.u != e.v
            })
            .map(|(eid, _)| eid.clone())
            .collect();

        let spec_before = self.signed_laplacian_spectrum(&active_n, &active_e);
        let two_eyed = self.compute_two_eyed_core(&active_n, &active_e);

        // Exact flat-graph short-circuit: zero scope splits, zero excised edges, zero ko ties.
        if spec_before.is_flat {
            let (spins, _) = self.spanning_tree_holonomy(&active_n, &active_e);
            let excised_set: BTreeSet<String> = BTreeSet::new();
            let (zombies_captured, aji_traces) = self.capture_and_clear(&retired, &excised_set);
            let live_canon: BTreeSet<String> =
                active_n.difference(&zombies_captured).cloned().collect();
            let rem_e: BTreeSet<String> = active_e
                .iter()
                .filter(|eid| {
                    let e = &self.edges[*eid];
                    live_canon.contains(&e.u) && live_canon.contains(&e.v)
                })
                .cloned()
                .collect();
            let spec_after = self.signed_laplacian_spectrum(&live_canon, &rem_e);
            return WeiqiGaugeOutcome {
                retired_walls: retired,
                zombies_captured,
                aji_traces,
                live_canon,
                two_eyed_core: two_eyed,
                excised_eids: Vec::new(),
                scope_splits: Vec::new(),
                ko_ties: Vec::new(),
                spins,
                spec_before,
                spec_after,
            };
        }

        // Stage 1: Protected-Vortex Scope-Split on Two-Eyed anchored core.
        let core_e: BTreeSet<String> = active_e
            .iter()
            .filter(|eid| {
                self.edges.get(*eid).is_some_and(|e| {
                    is_anchored_provenance(&e.provenance)
                        && two_eyed.contains(&e.u)
                        && two_eyed.contains(&e.v)
                })
            })
            .cloned()
            .collect();

        let mut scope_splits: Vec<ScopeSplit> = Vec::new();
        let mut split_seams: BTreeSet<String> = BTreeSet::new();
        loop {
            let core_rem: BTreeSet<String> = core_e.difference(&split_seams).cloned().collect();
            let vcycles =
                self.find_shortest_frustrated_cycles(&two_eyed, &core_rem, self.max_cycle_len);
            let Some(c) = vcycles.into_iter().next() else {
                break;
            };
            let seam = c
                .iter()
                .min_by(|a, b| {
                    let ea = &self.edges[a.as_str()];
                    let eb = &self.edges[b.as_str()];
                    let pa = if self.edge_polarity(ea) == Some(-1) {
                        0u8
                    } else {
                        1u8
                    };
                    let pb = if self.edge_polarity(eb) == Some(-1) {
                        0u8
                    } else {
                        1u8
                    };
                    pa.cmp(&pb)
                        .then_with(|| ea.weight().total_cmp(&eb.weight()))
                        .then_with(|| a.cmp(b))
                })
                .cloned()
                .expect("non-empty frustrated cycle");
            split_seams.insert(seam.clone());

            let mut cnodes: BTreeSet<String> = BTreeSet::new();
            for eid in &c {
                if let Some(e) = self.edges.get(eid) {
                    cnodes.insert(e.u.clone());
                    cnodes.insert(e.v.clone());
                }
            }
            scope_splits.push(ScopeSplit {
                cycle_edges: c,
                cycle_nodes: cnodes.into_iter().collect(),
                seam_edge: seam,
                context_sheets: [0, 1],
            });
        }

        // Stage 2: Core-Anchored Provenance-Weighted Gauge Fixing.
        let core_flat_e: BTreeSet<String> = core_e.difference(&split_seams).cloned().collect();
        let (core_g, _) = self.spanning_tree_holonomy(&two_eyed, &core_flat_e);
        let work_e: BTreeSet<String> = active_e.difference(&split_seams).cloned().collect();

        let mut adj: BTreeMap<String, Vec<(String, i8, f64)>> = BTreeMap::new();
        for eid in &work_e {
            let e = &self.edges[eid];
            let pol = self.edge_polarity(e).expect("active edge has polarity");
            let w = e.weight();
            adj.entry(e.u.clone())
                .or_default()
                .push((e.v.clone(), pol, w));
            adj.entry(e.v.clone())
                .or_default()
                .push((e.u.clone(), pol, w));
        }

        let mut spins =
            self.core_anchored_spanning_gauge(&active_n, &work_e, &two_eyed, &core_flat_e, &core_g);

        let weak_n: Vec<String> = active_n.difference(&two_eyed).cloned().collect();
        let max_iters = 4.max(weak_n.len() * 3);

        for _ in 0..max_iters {
            let mut moved = false;
            for u in &weak_n {
                if let Some(nbrs) = adj.get(u) {
                    let su = spins[u];
                    let gain: f64 = nbrs
                        .iter()
                        .map(
                            |(v, sgn, w)| {
                                if su * *sgn * spins[v] == -1 {
                                    *w
                                } else {
                                    -*w
                                }
                            },
                        )
                        .sum();
                    if gain > ENERGY_EPS {
                        spins.insert(u.clone(), -su);
                        moved = true;
                    }
                }
            }
            if moved {
                continue;
            }
            'pair_search: for u in &weak_n {
                let Some(nbrs_u) = adj.get(u) else {
                    continue;
                };
                for (v, _, _) in nbrs_u {
                    if two_eyed.contains(v) || v <= u {
                        continue;
                    }
                    let su = spins[u];
                    let sv = spins[v];
                    let du: f64 = nbrs_u
                        .iter()
                        .filter(|(x, _, _)| x != v)
                        .map(
                            |(x, sgn, w)| {
                                if su * *sgn * spins[x] == -1 {
                                    *w
                                } else {
                                    -*w
                                }
                            },
                        )
                        .sum();
                    let dv: f64 = adj
                        .get(v)
                        .into_iter()
                        .flatten()
                        .filter(|(x, _, _)| x != u)
                        .map(
                            |(x, sgn, w)| {
                                if sv * *sgn * spins[x] == -1 {
                                    *w
                                } else {
                                    -*w
                                }
                            },
                        )
                        .sum();
                    if du + dv > ENERGY_EPS {
                        spins.insert(u.clone(), -su);
                        spins.insert(v.clone(), -sv);
                        moved = true;
                        break 'pair_search;
                    }
                }
            }
            if !moved {
                break;
            }
        }

        let ko_ties: Vec<String> = weak_n
            .iter()
            .filter(|u| {
                let Some(nbrs) = adj.get(*u) else {
                    return false;
                };
                if nbrs.is_empty() {
                    return false;
                }
                let su = spins[*u];
                let gain: f64 = nbrs
                    .iter()
                    .map(
                        |(v, sgn, w)| {
                            if su * *sgn * spins[v] == -1 {
                                *w
                            } else {
                                -*w
                            }
                        },
                    )
                    .sum();
                gain.abs() < FLAT_EPS
            })
            .cloned()
            .collect();

        let excised_eids: Vec<String> = work_e
            .iter()
            .filter(|eid| {
                let e = &self.edges[*eid];
                let pol = self.edge_polarity(e).expect("work edge has polarity");
                spins[&e.u] * pol * spins[&e.v] == -1
            })
            .cloned()
            .collect();
        let excised_set: BTreeSet<String> = excised_eids.iter().cloned().collect();

        // Stage 3: Weiqi Zero-Liberty Zombie-Belief Capture-and-Clear (+ `aji` traces).
        let (zombies_captured, aji_traces) = self.capture_and_clear(&retired, &excised_set);
        let live_canon: BTreeSet<String> =
            active_n.difference(&zombies_captured).cloned().collect();
        let rem_e: BTreeSet<String> = work_e
            .iter()
            .filter(|eid| {
                if excised_set.contains(*eid) {
                    return false;
                }
                let e = &self.edges[*eid];
                live_canon.contains(&e.u) && live_canon.contains(&e.v)
            })
            .cloned()
            .collect();
        let spec_after = self.signed_laplacian_spectrum(&live_canon, &rem_e);

        WeiqiGaugeOutcome {
            retired_walls: retired,
            zombies_captured,
            aji_traces,
            live_canon,
            two_eyed_core: two_eyed,
            excised_eids,
            scope_splits,
            ko_ties,
            spins,
            spec_before,
            spec_after,
        }
    }

    /// Exact max-Shannon-entropy Ko-Threat active disambiguation query selector over competing
    /// spin hypotheses (`hypotheses: hyp_id -> { node_id -> spin }`).
    pub fn select_ko_threat_query(
        &self,
        hypotheses: &BTreeMap<String, BTreeMap<String, i8>>,
        candidate_pairs: &[(String, String)],
        anchor_ids: &BTreeSet<String>,
    ) -> Option<KoThreatQuery> {
        let n_h = hypotheses.len();
        if n_h <= 1 {
            return None;
        }
        let mut best_key: Option<(i64, u8, Reverse<&str>, Reverse<&str>)> = None;
        let mut best_query: Option<KoThreatQuery> = None;

        for (u, w) in candidate_pairs {
            let mut n_pos = 0usize;
            let mut valid = true;
            for g in hypotheses.values() {
                match (g.get(u), g.get(w)) {
                    (Some(&su), Some(&sw)) => {
                        if su * sw == 1 {
                            n_pos += 1;
                        }
                    }
                    _ => {
                        valid = false;
                        break;
                    }
                }
            }
            if !valid || n_pos == 0 || n_pos == n_h {
                continue;
            }
            let p = (n_pos as f64) / (n_h as f64);
            let ig = -(p * p.log2() + (1.0 - p) * (1.0 - p).log2());
            let ig_quant = (ig * 1e9).round() as i64;
            let touches_anchor = u8::from(anchor_ids.contains(w) || anchor_ids.contains(u));
            let key = (
                ig_quant,
                touches_anchor,
                Reverse(u.as_str()),
                Reverse(w.as_str()),
            );
            let is_better = match best_key {
                None => true,
                Some(bk) => key.cmp(&bk) == Ordering::Greater,
            };
            if is_better {
                best_key = Some(key);
                best_query = Some(KoThreatQuery {
                    u: u.clone(),
                    w: w.clone(),
                    information_gain_bits: ig,
                });
            }
        }
        best_query
    }
}

// ---------------------------------------------------------------------------
// Vault Read-Only Audit DTOs & Integration
// ---------------------------------------------------------------------------

/// Read-only epistemic topology audit request (CLI, RPC, and MCP).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EpistemicAuditRequest {
    /// Slice scope: `"solo"` (default, Plane 1 personal thought-field),
    /// `"project:<slug>"` (Plane 2 project engineering memory), or `"all"`.
    #[serde(default)]
    pub slice_id: Option<String>,
    /// Optional bi-temporal point-in-time cutoff (Unix epoch ms).
    #[serde(default)]
    pub as_of: Option<i64>,
    /// Include active `status = 'proposed'` associative epistemic arrows alongside `canon`
    /// arrows (default `true`).
    #[serde(default)]
    pub include_proposed: Option<bool>,
    /// Treat rebuttal arrows (`stet:rebuttal_to`, `stet:refutes`, `refutes`) as negative-polarity
    /// edges (default `true`).
    #[serde(default)]
    pub include_rebuttals: Option<bool>,
    /// Maximum cycle length for shortest vertex-simple frustrated-cycle localization (`2..=6`,
    /// default `6`).
    #[serde(default)]
    pub max_cycle_len: Option<usize>,
    /// Maximum items returned per detail list (`1..=200`, default `50`).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Compact node view cited in [`EpistemicAuditReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditNodeView {
    pub node_id: String,
    pub label: String,
    pub provenance: String,
    pub is_anchor_root: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pillar: String,
}

/// Compact edge view cited in [`EpistemicAuditReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEdgeView {
    pub edge_id: String,
    pub source_id: String,
    pub source_label: String,
    pub source_provenance: String,
    pub relation: String,
    pub polarity: i8,
    pub target_id: String,
    pub target_label: String,
    pub target_provenance: String,
    pub edge_provenance: String,
}

/// One shortest vertex-simple frustrated cycle localized before excision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditFrustratedCycle {
    pub length: usize,
    pub edge_ids: Vec<String>,
    pub edges: Vec<AuditEdgeView>,
}

/// One Protected-Vortex scope-split diagnostic emitted on the Two-Eyed core.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditScopeSplit {
    pub cycle_len: usize,
    pub cycle_edges: Vec<String>,
    pub cycle_nodes: Vec<AuditNodeView>,
    pub seam_edge: AuditEdgeView,
    pub context_sheets: [u8; 2],
}

/// One Weiqi zero-liberty captured zombie cluster (`aji` trace).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditAjiTrace {
    pub captured_nodes: Vec<AuditNodeView>,
    pub boundary_walls: Vec<AuditNodeView>,
    pub external_liberties: usize,
    pub surviving_eyes: usize,
}

/// Suggested Ko-Threat disambiguation query pairing a tied node with an unlinked anchor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuditKoThreatSuggestion {
    pub node: AuditNodeView,
    pub anchor: AuditNodeView,
    pub information_gain_bits: f64,
}

/// High-level summary metrics for [`EpistemicAuditReport`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EpistemicAuditSummary {
    pub node_count: usize,
    pub edge_count: usize,
    pub signed_edge_count: usize,
    pub retirement_edge_count: usize,
    pub retired_wall_count: usize,
    pub two_eyed_core_count: usize,
    pub live_canon_count: usize,
    pub frustrated_cycles_before_count: usize,
    pub scope_split_count: usize,
    pub excised_suspect_count: usize,
    pub zombies_captured_count: usize,
    pub ko_tie_count: usize,
    pub spec_before: SignedLaplacianSpectrum,
    pub spec_after: SignedLaplacianSpectrum,
}

/// Strictly read-only Weiqi-Gauge epistemic integrity & topology audit report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EpistemicAuditReport {
    pub read_only: bool,
    pub slice_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<i64>,
    pub include_proposed: bool,
    pub include_rebuttals: bool,
    pub checked_at: i64,
    pub summary: EpistemicAuditSummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frustrated_cycles: Vec<AuditFrustratedCycle>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope_splits: Vec<AuditScopeSplit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excised_suspects: Vec<AuditEdgeView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aji_traces: Vec<AuditAjiTrace>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub two_eyed_core: Vec<AuditNodeView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired_walls: Vec<AuditNodeView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ko_ties: Vec<AuditNodeView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ko_threat_suggestions: Vec<AuditKoThreatSuggestion>,
}

fn clean_label(raw: &str) -> String {
    let first = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .trim_start_matches('#')
        .trim();
    let mut out: String = first.chars().take(120).collect();
    if first.chars().count() > 120 {
        out.push_str("...");
    }
    out
}

fn node_view(n: &EpistemicNode) -> AuditNodeView {
    AuditNodeView {
        node_id: n.node_id.clone(),
        label: n.label.clone(),
        provenance: n.provenance.clone(),
        is_anchor_root: n.is_anchor_root,
        pillar: n.pillar.clone(),
    }
}

fn edge_view(kernel: &WeiqiGaugeKernel, eid: &str) -> Option<AuditEdgeView> {
    let e = kernel.edges.get(eid)?;
    let u = kernel.nodes.get(&e.u)?;
    let v = kernel.nodes.get(&e.v)?;
    let pol = kernel.edge_polarity(e).unwrap_or(0);
    Some(AuditEdgeView {
        edge_id: e.edge_id.clone(),
        source_id: u.node_id.clone(),
        source_label: u.label.clone(),
        source_provenance: u.provenance.clone(),
        relation: e.relation.clone(),
        polarity: pol,
        target_id: v.node_id.clone(),
        target_label: v.label.clone(),
        target_provenance: v.provenance.clone(),
        edge_provenance: e.provenance.clone(),
    })
}

fn has_trace_commitment(meta: Option<&Value>) -> bool {
    meta.and_then(|v| v.get("trace"))
        .is_some_and(Value::is_object)
}

fn explicit_anchor_override(meta: Option<&Value>, local_meta: Option<&Value>) -> Option<bool> {
    local_meta
        .and_then(|v| v.get("is_anchor_root"))
        .and_then(Value::as_bool)
        .or_else(|| {
            meta.and_then(|v| v.get("is_anchor_root"))
                .and_then(Value::as_bool)
        })
}

fn explicit_provenance_override(
    meta: Option<&Value>,
    local_meta: Option<&Value>,
) -> Option<String> {
    let extract = |val: Option<&Value>| -> Option<String> {
        val.and_then(|v| v.get("grounding").or_else(|| v.get("epistemic_provenance")))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
    };
    extract(meta).or_else(|| extract(local_meta))
}

/// Hard cryptographic `AuthorRole` provenance ceiling applied after both
/// [`explicit_provenance_override`] and [`resolve_node_provenance_role`] for every non-`Meme`
/// node and every `Meme` without verified quote glosses:
/// - `Bot` / `ProxySim` can NEVER obtain anchored provenance or `coauthored` (`human_accepted_ai`),
///   clamping any spoofed value down to `"model_only"`.
/// - `HumanAcceptedAi` can NEVER obtain anchored provenance, clamping down to `"coauthored"`.
fn clamp_provenance_by_author_role(author_role: AuthorRole, prov: String) -> String {
    match author_role {
        AuthorRole::Human => prov,
        AuthorRole::HumanAcceptedAi => {
            if is_anchored_provenance(&prov) {
                "coauthored".to_owned()
            } else {
                prov
            }
        }
        AuthorRole::Bot | AuthorRole::ProxySim => {
            if is_anchored_provenance(&prov) || prov == "coauthored" || prov == "human_accepted_ai"
            {
                "model_only".to_owned()
            } else {
                prov
            }
        }
    }
}

fn is_non_epistemic_node(node: &Node, meta: Option<&Value>) -> bool {
    if node.kind == NodeKind::ToolRun {
        return true;
    }
    if node.kind == NodeKind::Meme && is_opaque_filename_meme(&node.content) {
        return true;
    }
    if node.kind == NodeKind::Snapshot {
        let role = meta
            .and_then(|v| v.get("snapshot_role"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if role == "l2_burst" {
            return true;
        }
    }
    if meta
        .and_then(|v| v.get("crawler_finding"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return true;
    }
    false
}

/// Strictly read-only SQLite execution of [`EpistemicAuditReport`] on an open connection.
pub(crate) fn audit_epistemic_topology_in_conn(
    conn: &Connection,
    req: &EpistemicAuditRequest,
) -> Result<EpistemicAuditReport, McpToolError> {
    let slice_scope = SliceScope::parse_mcp(req.slice_id.as_deref())?;
    let as_of = req.as_of;
    if let Some(ts) = as_of {
        if ts < 0 {
            return Err(StoreError::InvalidInput("as_of must be >= 0".into()).into());
        }
    }
    let include_proposed = req.include_proposed.unwrap_or(true);
    let include_rebuttals = req.include_rebuttals.unwrap_or(true);
    let max_cycle_len = req.max_cycle_len.unwrap_or(DEFAULT_MAX_CYCLE_LEN);
    if !(2..=6).contains(&max_cycle_len) {
        return Err(StoreError::InvalidInput("max_cycle_len must be in 2..=6".into()).into());
    }
    let limit = req.limit.unwrap_or(DEFAULT_AUDIT_LIMIT);
    if !(1..=200).contains(&limit) {
        return Err(StoreError::InvalidInput("limit must be in 1..=200".into()).into());
    }

    // Atomic read-only WAL snapshot (`BEGIN DEFERRED`): guarantees a consistent point-in-time view
    // across `v8_project_nodes`, `nodes`, `attestations`, `arrows`, and meme block lookups even
    // while the daemon commits concurrently. Legal under `SQLITE_OPEN_READ_ONLY` + `query_only=ON`.
    let tx = conn.unchecked_transaction().map_err(StoreError::from)?;

    // 1. Load Plane 2 project metadata if initialized (read-only probe, never runs DDL).
    let mut project_meta: HashMap<String, (String, String, String, bool)> = HashMap::new();
    if project_tables_exist(&tx)? {
        let mut stmt = tx.prepare(
            "SELECT node_id, project_slug, note_kind, title, thought_field_visible \
             FROM v8_project_nodes",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)? != 0,
            ))
        })?;
        for row in rows {
            let (nid, slug, note_kind, title, tfv) = row?;
            project_meta.insert(nid, (slug, note_kind, title, tfv));
        }
    }

    // 2. Load readable nodes under fail-closed `READABLE_PREDICATE` + `as_of` + `SliceScope`.
    let node_sql = format!(
        "SELECT {NODE_COLUMNS} FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE {READABLE_PREDICATE} \
         ORDER BY n.created_at ASC, n.id ASC"
    );
    let mut n_stmt = tx.prepare(&node_sql)?;
    let all_readable: Vec<Node> = n_stmt
        .query_map([], row_to_node)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(n_stmt);

    let mut readable_by_id: HashMap<String, Node> = HashMap::with_capacity(all_readable.len());
    let mut root_blocks: HashMap<String, Node> = HashMap::new();
    let mut slice_node_ids: BTreeSet<String> = BTreeSet::new();

    for node in all_readable {
        if let Some(ts) = as_of {
            if node.created_at > ts {
                continue;
            }
        }
        let meta = serde_json::from_str::<Value>(&node.meta_json).ok();
        if node.kind == NodeKind::Block && node.parent_id.is_none() {
            root_blocks.insert(node.id.clone(), node.clone());
        }
        let in_slice = match &slice_scope {
            SliceScope::Solo => match project_meta.get(&node.id) {
                Some((_, _, _, tfv)) => *tfv,
                None => true,
            },
            SliceScope::All => true,
            SliceScope::Project(slug) => project_meta
                .get(&node.id)
                .is_some_and(|(s, _, _, _)| s == slug),
        };
        if in_slice && !is_non_epistemic_node(&node, meta.as_ref()) {
            slice_node_ids.insert(node.id.clone());
        }
        readable_by_id.insert(node.id.clone(), node);
    }

    // 3. Load human-signed active canon attestations so human-accepted bot arrows count as canon.
    let human_canon_attested: HashSet<String> = {
        let mut stmt = tx.prepare(
            "SELECT att.target_id, att.created_at, att.valid_until \
             FROM attestations att \
             JOIN actors act ON act.pubkey = att.author_pubkey \
             WHERE act.author_role = 'human' AND att.standing = 'canon'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<i64>>(2)?,
            ))
        })?;
        let mut out = HashSet::new();
        for row in rows {
            let (tid, created_at, valid_until) = row?;
            let active = match as_of {
                Some(ts) => created_at <= ts && valid_until.is_none_or(|u| u > ts),
                None => valid_until.is_none(),
            };
            if active {
                out.insert(tid);
            }
        }
        out
    };

    // 4. Load associative epistemic arrows whose endpoints lie in `slice_node_ids`.
    //
    // Two-pass load: in `stet` (`v8::mod::insert_arrow_returning_id_impl_in_tx`), canonizing a
    // `supersedes` arrow at `t_ret` automatically stamps `valid_until = t_ret` on the retired
    // target's earlier outgoing arrows (`source_id = target_id AND valid_from < t_ret`). Pass 1
    // records ALL active anchored retirement timestamps `t_ret` per retired wall; Pass 2 keeps
    // active arrows AND positive outgoing boundary edges from a retired wall that were closed by
    // any active retirement (`valid_from < t_ret && valid_until >= t_ret`), so `capture_and_clear`
    // detects downstream zero-liberty zombies even across multiple `supersedes` events without
    // resurrecting pre-expired edges.
    let mut edges: Vec<EpistemicEdge> = Vec::new();
    let mut edge_participants: BTreeSet<String> = BTreeSet::new();
    let mut signed_edge_count = 0usize;
    let mut retirement_edge_count = 0usize;
    {
        struct CandidateArrow {
            aid: String,
            src: String,
            dst: String,
            rel: String,
            is_ret: bool,
            pol: Option<i8>,
            valid_from: i64,
            valid_until: Option<i64>,
            active: bool,
            edge_prov: &'static str,
        }

        let mut stmt = tx.prepare(
            "SELECT a.id, a.source_id, a.target_id, a.type, a.status, a.valid_from, \
                    a.valid_until, act.author_role \
             FROM arrows a \
             JOIN actors act ON act.pubkey = a.author_pubkey \
             WHERE a.role = 'associative' AND a.status <> 'pruned' \
             ORDER BY a.created_at ASC, a.id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?;

        let mut candidates: Vec<CandidateArrow> = Vec::new();
        let mut retired_at: HashMap<String, Vec<i64>> = HashMap::new();

        for row in rows {
            let (aid, src, dst, rel, status_raw, valid_from, valid_until, actor_role_raw) = row?;
            if src == dst || !slice_node_ids.contains(&src) || !slice_node_ids.contains(&dst) {
                continue;
            }
            let status = ArrowStatus::from_stored(&status_raw)?;
            if !include_proposed && status != ArrowStatus::Canon {
                continue;
            }
            let is_ret = is_retirement_relation(&rel);
            let pol = relation_polarity_with_rebuttals(&rel, include_rebuttals);
            if !is_ret && pol.is_none() {
                continue;
            }
            let active = match as_of {
                Some(ts) => valid_from <= ts && valid_until.is_none_or(|u| u > ts),
                None => valid_until.is_none(),
            };
            let actor_role = AuthorRole::from_stored(&actor_role_raw)?;
            let human_attested = human_canon_attested.contains(&aid);
            let edge_prov = if status == ArrowStatus::Canon
                && (actor_role == AuthorRole::Human || human_attested)
            {
                "canon"
            } else if status == ArrowStatus::Canon && actor_role == AuthorRole::HumanAcceptedAi {
                "coauthored"
            } else if status == ArrowStatus::Proposed {
                "proposed"
            } else {
                "model_only"
            };

            if is_ret && active && is_anchored_provenance(edge_prov) {
                retired_at.entry(dst.clone()).or_default().push(valid_from);
            }

            candidates.push(CandidateArrow {
                aid,
                src,
                dst,
                rel,
                is_ret,
                pol,
                valid_from,
                valid_until,
                active,
                edge_prov,
            });
        }

        for cand in candidates {
            let closed_by_retirement = !cand.is_ret
                && cand.pol == Some(1)
                && !cand.active
                && retired_at.get(&cand.src).is_some_and(|ts| {
                    ts.iter().any(|&t_ret| {
                        cand.valid_from < t_ret && cand.valid_until.is_some_and(|u| u >= t_ret)
                    })
                });
            if !cand.active && !closed_by_retirement {
                continue;
            }
            if cand.is_ret {
                retirement_edge_count += 1;
            } else {
                signed_edge_count += 1;
            }
            edge_participants.insert(cand.src.clone());
            edge_participants.insert(cand.dst.clone());
            edges.push(EpistemicEdge {
                edge_id: cand.aid,
                u: cand.src,
                v: cand.dst,
                relation: cand.rel,
                provenance: cand.edge_prov.to_owned(),
            });
        }
    }

    // 5. Build participating EpistemicNode map with exact grounding/provenance resolution.
    let kept_node_ids: BTreeSet<String> = match &slice_scope {
        SliceScope::Project(_) => slice_node_ids,
        SliceScope::Solo | SliceScope::All => edge_participants,
    };

    // Resolve essay authored_at cache only if needed for meme quote ordering.
    let mut essay_authored_cache: HashMap<String, i64> = HashMap::new();
    let mut nodes: BTreeMap<String, EpistemicNode> = BTreeMap::new();
    for nid in kept_node_ids {
        let Some(node) = readable_by_id.get(&nid) else {
            continue;
        };
        let meta = serde_json::from_str::<Value>(&node.meta_json).ok();
        let local_meta = serde_json::from_str::<Value>(&node.local_meta_json).ok();

        let (provenance, label, pillar) = if node.kind == NodeKind::Meme {
            let synth = extract_meme_synthesis(node);
            let mut quotes = Vec::new();
            for mut g in synth.quote_glosses {
                let Some(bnode) = readable_by_id.get(&g.block_id) else {
                    continue;
                };
                let root_id = bnode.parent_id.as_deref().unwrap_or(&bnode.id);
                let owner_root = root_blocks.get(root_id);
                if g.authored_at.is_none() {
                    if let Some(root) = owner_root {
                        let dt = *essay_authored_cache
                            .entry(root.id.clone())
                            .or_insert_with(|| resolve_essay_authored_at_in_conn(&tx, root).0);
                        g.authored_at = Some(dt);
                    }
                }
                let qprov = resolve_block_provenance_in_conn(&tx, bnode, owner_root);
                g.author_role = Some(qprov.author_role);
                g.author_label = Some(qprov.author_label);
                g.traced = Some(qprov.traced);
                g.provenance_source = Some(qprov.provenance_source);
                quotes.push(g);
            }
            let prov = if !quotes.is_empty() {
                classify_meme_grounding(&quotes).0
            } else {
                let raw_prov = if let Some(ov) =
                    explicit_provenance_override(meta.as_ref(), local_meta.as_ref())
                {
                    ov
                } else {
                    let role = resolve_node_provenance_role(
                        node.author_role,
                        meta.as_ref(),
                        local_meta.as_ref(),
                    );
                    match role.as_str() {
                        "human" => {
                            if has_trace_commitment(meta.as_ref()) {
                                "human_traced".to_owned()
                            } else {
                                "human_voiced".to_owned()
                            }
                        }
                        "human_accepted_ai" => "coauthored".to_owned(),
                        "external" => "external_only".to_owned(),
                        "bot" | "proxy_sim" => "model_only".to_owned(),
                        _ => "unverified".to_owned(),
                    }
                };
                clamp_provenance_by_author_role(node.author_role, raw_prov)
            };
            let pillar = local_meta
                .as_ref()
                .and_then(|v| v.get("essay").and_then(Value::as_str))
                .or_else(|| {
                    meta.as_ref()
                        .and_then(|v| v.get("essay").and_then(Value::as_str))
                })
                .unwrap_or("")
                .to_owned();
            (prov, clean_label(&node.content), pillar)
        } else {
            let proj = project_meta.get(&nid);
            let raw_prov = if let Some(ov) =
                explicit_provenance_override(meta.as_ref(), local_meta.as_ref())
            {
                ov
            } else if let Some((_, nk, _, _)) = proj {
                if nk == "invariant" && node.author_role == AuthorRole::Human {
                    "verified_invariant".to_owned()
                } else {
                    match node.author_role {
                        AuthorRole::Human => {
                            if has_trace_commitment(meta.as_ref()) {
                                "human_traced".to_owned()
                            } else {
                                "human_voiced".to_owned()
                            }
                        }
                        AuthorRole::HumanAcceptedAi => "coauthored".to_owned(),
                        AuthorRole::Bot | AuthorRole::ProxySim => "model_only".to_owned(),
                    }
                }
            } else {
                let role = resolve_node_provenance_role(
                    node.author_role,
                    meta.as_ref(),
                    local_meta.as_ref(),
                );
                match role.as_str() {
                    "human" => {
                        if has_trace_commitment(meta.as_ref()) {
                            "human_traced".to_owned()
                        } else {
                            "human_voiced".to_owned()
                        }
                    }
                    "human_accepted_ai" => "coauthored".to_owned(),
                    "external" => "external_only".to_owned(),
                    "bot" | "proxy_sim" => "model_only".to_owned(),
                    _ => "unverified".to_owned(),
                }
            };
            let prov = clamp_provenance_by_author_role(node.author_role, raw_prov);
            let lbl = proj
                .map(|(_, _, title, _)| title.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    local_meta
                        .as_ref()
                        .and_then(|v| v.get("title").and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| {
                    meta.as_ref()
                        .and_then(|v| v.get("title").and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .map(clean_label)
                .unwrap_or_else(|| clean_label(&node.content));
            let pillar = proj
                .map(|(slug, _, _, _)| slug.clone())
                .or_else(|| {
                    local_meta
                        .as_ref()
                        .and_then(|v| v.get("essay").and_then(Value::as_str))
                        .map(ToOwned::to_owned)
                })
                .unwrap_or_default();
            (prov, lbl, pillar)
        };

        let anchored = is_anchored_provenance(&provenance);
        let is_anchor_root = anchored
            && explicit_anchor_override(meta.as_ref(), local_meta.as_ref()).unwrap_or(true);

        nodes.insert(
            nid.clone(),
            EpistemicNode {
                node_id: nid,
                label,
                provenance,
                is_anchor_root,
                pillar,
                status: default_live_canon_status(),
            },
        );
    }

    // Release the read-only WAL snapshot before executing the pure-Rust kernel.
    tx.finish().map_err(StoreError::from)?;

    // 6. Execute the Weiqi-Gauge Epistemic Kernel.
    let node_count = nodes.len();
    let edge_count = edges.len();
    let kernel = WeiqiGaugeKernel::new(nodes, edges)
        .with_include_rebuttals(include_rebuttals)
        .with_max_cycle_len(max_cycle_len);

    let outcome = kernel.run();

    // Shortest frustrated cycles localized on active post-retirement graph before excision.
    let active_n: BTreeSet<String> = kernel
        .nodes
        .keys()
        .filter(|id| !outcome.retired_walls.contains(*id))
        .cloned()
        .collect();
    let active_e: BTreeSet<String> = kernel
        .edges
        .iter()
        .filter(|(_, e)| {
            kernel.edge_polarity(e).is_some()
                && active_n.contains(&e.u)
                && active_n.contains(&e.v)
                && e.u != e.v
        })
        .map(|(eid, _)| eid.clone())
        .collect();
    let raw_cycles = kernel.find_shortest_frustrated_cycles(&active_n, &active_e, max_cycle_len);
    let frustrated_cycles_before_count = raw_cycles.len();

    let frustrated_cycles: Vec<AuditFrustratedCycle> = raw_cycles
        .into_iter()
        .take(limit)
        .map(|c| {
            let views: Vec<AuditEdgeView> =
                c.iter().filter_map(|eid| edge_view(&kernel, eid)).collect();
            AuditFrustratedCycle {
                length: c.len(),
                edge_ids: c,
                edges: views,
            }
        })
        .collect();

    let scope_splits: Vec<AuditScopeSplit> = outcome
        .scope_splits
        .iter()
        .take(limit)
        .filter_map(|s| {
            let seam = edge_view(&kernel, &s.seam_edge)?;
            let cycle_nodes = s
                .cycle_nodes
                .iter()
                .filter_map(|nid| kernel.nodes.get(nid).map(node_view))
                .collect();
            Some(AuditScopeSplit {
                cycle_len: s.cycle_edges.len(),
                cycle_edges: s.cycle_edges.clone(),
                cycle_nodes,
                seam_edge: seam,
                context_sheets: s.context_sheets,
            })
        })
        .collect();

    let excised_suspects: Vec<AuditEdgeView> = outcome
        .excised_eids
        .iter()
        .take(limit)
        .filter_map(|eid| edge_view(&kernel, eid))
        .collect();

    let aji_traces: Vec<AuditAjiTrace> = outcome
        .aji_traces
        .iter()
        .take(limit)
        .map(|tr| AuditAjiTrace {
            captured_nodes: tr
                .captured_nodes
                .iter()
                .filter_map(|nid| kernel.nodes.get(nid).map(node_view))
                .collect(),
            boundary_walls: tr
                .boundary_walls
                .iter()
                .filter_map(|nid| kernel.nodes.get(nid).map(node_view))
                .collect(),
            external_liberties: tr.external_liberties,
            surviving_eyes: tr.surviving_eyes,
        })
        .collect();

    let two_eyed_core: Vec<AuditNodeView> = outcome
        .two_eyed_core
        .iter()
        .take(limit)
        .filter_map(|nid| kernel.nodes.get(nid).map(node_view))
        .collect();

    let retired_walls: Vec<AuditNodeView> = outcome
        .retired_walls
        .iter()
        .take(limit)
        .filter_map(|nid| kernel.nodes.get(nid).map(node_view))
        .collect();

    let ko_ties: Vec<AuditNodeView> = outcome
        .ko_ties
        .iter()
        .take(limit)
        .filter_map(|nid| kernel.nodes.get(nid).map(node_view))
        .collect();

    // Generate Ko-Threat disambiguation suggestions for any tied non-core nodes against
    // graph-nearest unlinked anchor roots (breaking IG ties by shortest topological hop distance
    // so suggestions stay semantically local to the tied belief's neighborhood).
    let mut ko_threat_suggestions: Vec<AuditKoThreatSuggestion> = Vec::new();
    if !outcome.ko_ties.is_empty() {
        let all_anchors: BTreeSet<String> = active_n
            .iter()
            .filter(|u| {
                kernel
                    .nodes
                    .get(*u)
                    .is_some_and(|n| n.is_anchor_root && is_anchored_provenance(&n.provenance))
            })
            .cloned()
            .collect();
        let core_anchors: BTreeSet<String> = outcome.two_eyed_core.clone();
        if !all_anchors.is_empty() {
            let mut full_adj: HashMap<&str, Vec<&str>> = HashMap::new();
            let mut existing_pairs: HashSet<(&str, &str)> = HashSet::new();
            for eid in &active_e {
                if let Some(e) = kernel.edges.get(eid) {
                    full_adj.entry(e.u.as_str()).or_default().push(e.v.as_str());
                    full_adj.entry(e.v.as_str()).or_default().push(e.u.as_str());
                    if e.u <= e.v {
                        existing_pairs.insert((e.u.as_str(), e.v.as_str()));
                    } else {
                        existing_pairs.insert((e.v.as_str(), e.u.as_str()));
                    }
                }
            }

            for tied_id in outcome.ko_ties.iter().take(limit) {
                let mut h_pos = outcome.spins.clone();
                let mut h_neg = outcome.spins.clone();
                h_pos.insert(tied_id.clone(), 1);
                h_neg.insert(tied_id.clone(), -1);
                let mut hyps = BTreeMap::new();
                hyps.insert("spin_pos".to_owned(), h_pos);
                hyps.insert("spin_neg".to_owned(), h_neg);

                // BFS shortest hop distance from `tied_id` across `active_e`.
                let mut dist: HashMap<&str, usize> = HashMap::new();
                let mut bfs = VecDeque::new();
                dist.insert(tied_id.as_str(), 0);
                bfs.push_back(tied_id.as_str());
                while let Some(x) = bfs.pop_front() {
                    let dx = dist[x];
                    if let Some(nbrs) = full_adj.get(x) {
                        for &y in nbrs {
                            if !dist.contains_key(y) {
                                dist.insert(y, dx + 1);
                                bfs.push_back(y);
                            }
                        }
                    }
                }

                let is_unlinked = |a: &str| -> bool {
                    let key = if tied_id.as_str() <= a {
                        (tied_id.as_str(), a)
                    } else {
                        (a, tied_id.as_str())
                    };
                    a != tied_id.as_str() && !existing_pairs.contains(&key)
                };

                // Strictly minimum finite BFS hop distance across `all_anchors`; prefer
                // `core_anchors` ONLY when they achieve that exact same minimum hop distance
                // `min_d` (never jumping over a closer local anchor).
                let mut min_d = usize::MAX;
                let mut nearest_all: Vec<&String> = Vec::new();
                for a in &all_anchors {
                    if !is_unlinked(a.as_str()) {
                        continue;
                    }
                    if let Some(&d) = dist.get(a.as_str()) {
                        match d.cmp(&min_d) {
                            Ordering::Less => {
                                min_d = d;
                                nearest_all.clear();
                                nearest_all.push(a);
                            }
                            Ordering::Equal => nearest_all.push(a),
                            Ordering::Greater => {}
                        }
                    }
                }

                let mut candidate_anchors: Vec<&String> = if !nearest_all.is_empty() {
                    let nearest_core: Vec<&String> = nearest_all
                        .iter()
                        .copied()
                        .filter(|a| core_anchors.contains(*a))
                        .collect();
                    if !nearest_core.is_empty() {
                        nearest_core
                    } else {
                        nearest_all
                    }
                } else {
                    let fallback_core: Vec<&String> = core_anchors
                        .iter()
                        .filter(|a| is_unlinked(a.as_str()))
                        .collect();
                    if !fallback_core.is_empty() {
                        fallback_core
                    } else {
                        all_anchors
                            .iter()
                            .filter(|a| is_unlinked(a.as_str()))
                            .collect()
                    }
                };

                // Deterministic semantic tie-break: (degree DESC, label ASC, node_id ASC).
                candidate_anchors.sort_by(|a, b| {
                    let deg_a = full_adj.get(a.as_str()).map_or(0, Vec::len);
                    let deg_b = full_adj.get(b.as_str()).map_or(0, Vec::len);
                    let lbl_a = kernel.nodes.get(*a).map_or("", |n| n.label.as_str());
                    let lbl_b = kernel.nodes.get(*b).map_or("", |n| n.label.as_str());
                    deg_b
                        .cmp(&deg_a)
                        .then_with(|| lbl_a.cmp(lbl_b))
                        .then_with(|| a.cmp(b))
                });

                let best_query = candidate_anchors
                    .into_iter()
                    .filter_map(|a| {
                        let pair = [(tied_id.clone(), a.clone())];
                        let q = kernel.select_ko_threat_query(&hyps, &pair, &all_anchors)?;
                        let ig_quant = (q.information_gain_bits * 1e9).round() as i64;
                        Some((ig_quant, q))
                    })
                    .fold(None, |best: Option<(i64, KoThreatQuery)>, cur| match best {
                        None => Some(cur),
                        // Strict `>` preserves `(degree DESC, label ASC, node_id ASC)` on equal IG.
                        Some((best_ig, best_q)) => {
                            if cur.0 > best_ig {
                                Some(cur)
                            } else {
                                Some((best_ig, best_q))
                            }
                        }
                    })
                    .map(|(_, q)| q);

                if let Some(q) = best_query {
                    if let (Some(un), Some(wn)) = (kernel.nodes.get(&q.u), kernel.nodes.get(&q.w)) {
                        ko_threat_suggestions.push(AuditKoThreatSuggestion {
                            node: node_view(un),
                            anchor: node_view(wn),
                            information_gain_bits: q.information_gain_bits,
                        });
                    }
                }
            }
        }
    }

    Ok(EpistemicAuditReport {
        read_only: true,
        slice_id: slice_scope.as_wire(),
        as_of,
        include_proposed,
        include_rebuttals,
        checked_at: now_ms(),
        summary: EpistemicAuditSummary {
            node_count,
            edge_count,
            signed_edge_count,
            retirement_edge_count,
            retired_wall_count: outcome.retired_walls.len(),
            two_eyed_core_count: outcome.two_eyed_core.len(),
            live_canon_count: outcome.live_canon.len(),
            frustrated_cycles_before_count,
            scope_split_count: outcome.scope_splits.len(),
            excised_suspect_count: outcome.excised_eids.len(),
            zombies_captured_count: outcome.zombies_captured.len(),
            ko_tie_count: outcome.ko_ties.len(),
            spec_before: outcome.spec_before,
            spec_after: outcome.spec_after,
        },
        frustrated_cycles,
        scope_splits,
        excised_suspects,
        aji_traces,
        two_eyed_core,
        retired_walls,
        ko_ties,
        ko_threat_suggestions,
    })
}

impl Vault {
    /// Run a strictly read-only discrete Weiqi-Gauge epistemic integrity & topology audit on this
    /// vault (`self.read_only(...)`; zero writes, zero schema migrations, fail-closed against
    /// `vault_only`, and strictly isolated by `slice_id`).
    pub fn audit_epistemic_topology(
        &self,
        request: EpistemicAuditRequest,
    ) -> Result<EpistemicAuditReport, McpToolError> {
        let outer =
            self.read_only(move |conn| Ok(audit_epistemic_topology_in_conn(conn, &request)));
        match outer {
            Ok(inner) => inner,
            Err(err) => Err(McpToolError::Store(err)),
        }
    }

    /// Run [`Vault::audit_epistemic_topology`] directly against a file-backed SQLCipher vault
    /// opened at the OS/SQLite level with `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`.
    /// Never creates files, never runs migrations, and cannot write a single byte.
    pub fn audit_epistemic_topology_readonly_file(
        path: impl AsRef<Path>,
        key: &Key,
        request: EpistemicAuditRequest,
    ) -> Result<EpistemicAuditReport, McpToolError> {
        let path = path.as_ref();
        if !path.is_file() {
            return Err(StoreError::InvalidInput(format!(
                "vault database not found at {}",
                path.display()
            ))
            .into());
        }
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(StoreError::from)?;
        set_busy_timeout(&conn)?;
        unlock(&conn, key)?;
        conn.pragma_update(None, "query_only", "ON")
            .map_err(StoreError::from)?;
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(StoreError::from)?;
        if version != SCHEMA_VERSION_V8 {
            return Err(StoreError::SchemaVersion {
                found: version,
                expected: SCHEMA_VERSION_V8,
            }
            .into());
        }
        audit_epistemic_topology_in_conn(&conn, &request)
    }
}

// ---------------------------------------------------------------------------
// Comprehensive Unit & Kill-Gate Verification Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v8::identity::RootEntropy;
    use crate::v8::model::{ArrowRole, ArrowType, NewArrow, NewNode, Visibility};
    use crate::v8::project::{ProjectNoteKind, RecordProjectNoteRequest};

    fn make_biconnected_pillar(
        nodes: &mut BTreeMap<String, EpistemicNode>,
        edges: &mut Vec<EpistemicEdge>,
        prefix: &str,
        count: usize,
        pillar_name: &str,
        edge_counter: &mut usize,
    ) -> Vec<String> {
        let ids: Vec<String> = (0..count).map(|i| format!("{prefix}_{i}")).collect();
        for (i, nid) in ids.iter().enumerate() {
            nodes.insert(
                nid.clone(),
                EpistemicNode {
                    node_id: nid.clone(),
                    label: format!("{pillar_name}_inv_{i}"),
                    provenance: "human_traced".into(),
                    is_anchor_root: true,
                    pillar: pillar_name.into(),
                    status: "live_canon".into(),
                },
            );
        }
        for i in 0..count {
            *edge_counter += 1;
            edges.push(EpistemicEdge::new(
                format!("e{:04}", *edge_counter),
                &ids[i],
                &ids[(i + 1) % count],
                "stet:entails",
                "human_traced",
            ));
        }
        let half = count / 2;
        for i in 0..half {
            *edge_counter += 1;
            edges.push(EpistemicEdge::new(
                format!("e{:04}", *edge_counter),
                &ids[i],
                &ids[i + half],
                "supports",
                "human_traced",
            ));
        }
        ids
    }

    #[test]
    fn signed_laplacian_matches_exact_analytical_eigenvalues_and_large_lanczos() {
        // 1. Balanced 4-cycle (two negative edges -> product = +1) => lambda_0 = 0.0 exact.
        let mut nodes = BTreeMap::new();
        for i in 0..4 {
            nodes.insert(
                format!("n{i}"),
                EpistemicNode::new(format!("n{i}"), format!("n{i}"), "human_traced", true),
            );
        }
        let balanced_edges = vec![
            EpistemicEdge::new("e1", "n0", "n1", "supports", "canon"),
            EpistemicEdge::new("e2", "n1", "n2", "contradicts", "canon"),
            EpistemicEdge::new("e3", "n2", "n3", "supports", "canon"),
            EpistemicEdge::new("e4", "n3", "n0", "contradicts", "canon"),
        ];
        let k_bal = WeiqiGaugeKernel::new(nodes.clone(), balanced_edges);
        let all_n: BTreeSet<String> = nodes.keys().cloned().collect();
        let all_e: BTreeSet<String> = k_bal.edges.keys().cloned().collect();
        let spec_bal = k_bal.signed_laplacian_spectrum(&all_n, &all_e);
        assert!(spec_bal.is_flat);
        assert_eq!(spec_bal.frustrated_components, 0);
        assert_eq!(spec_bal.max_lambda0, 0.0);

        // 2. Frustrated C_k cycles (1 negative edge) => exact lambda_0 = 2 - 2*cos(pi / k).
        for k_len in [3usize, 4, 5, 6] {
            let mut cn = BTreeMap::new();
            let mut ce = Vec::new();
            for i in 0..k_len {
                cn.insert(
                    format!("c{i}"),
                    EpistemicNode::new(format!("c{i}"), format!("c{i}"), "human_traced", true),
                );
                let rel = if i == 0 {
                    "contradicts"
                } else {
                    "stet:entails"
                };
                ce.push(EpistemicEdge::new(
                    format!("e{i}"),
                    format!("c{i}"),
                    format!("c{}", (i + 1) % k_len),
                    rel,
                    "canon",
                ));
            }
            let ker = WeiqiGaugeKernel::new(cn.clone(), ce);
            let ns: BTreeSet<String> = cn.keys().cloned().collect();
            let es: BTreeSet<String> = ker.edges.keys().cloned().collect();
            let spec = ker.signed_laplacian_spectrum(&ns, &es);
            let expected = 2.0 - 2.0 * (std::f64::consts::PI / (k_len as f64)).cos();
            assert!(!spec.is_flat);
            assert_eq!(spec.frustrated_components, 1);
            assert!(
                (spec.max_lambda0 - expected).abs() < 1e-10,
                "C_{k_len}: got {}, expected {}",
                spec.max_lambda0,
                expected
            );
        }

        // 3. Large frustrated cycle (n = 300 > DENSE_EIG_MAX_N) exercises sparse Lanczos.
        let big_n = 300usize;
        let mut bn = BTreeMap::new();
        let mut be = Vec::new();
        for i in 0..big_n {
            bn.insert(
                format!("b{i:03}"),
                EpistemicNode::new(format!("b{i:03}"), format!("b{i:03}"), "human_traced", true),
            );
            let rel = if i == 0 { "contradicts" } else { "supports" };
            be.push(EpistemicEdge::new(
                format!("be{i:03}"),
                format!("b{i:03}"),
                format!("b{:03}", (i + 1) % big_n),
                rel,
                "canon",
            ));
        }
        let k_big = WeiqiGaugeKernel::new(bn.clone(), be);
        let ns: BTreeSet<String> = bn.keys().cloned().collect();
        let es: BTreeSet<String> = k_big.edges.keys().cloned().collect();
        let spec_big = k_big.signed_laplacian_spectrum(&ns, &es);
        assert!(!spec_big.is_flat);
        assert_eq!(spec_big.frustrated_components, 1);
        assert!(spec_big.max_lambda0 > 0.0);
    }

    #[test]
    fn kill_gate_1_indirect_3_to_5_hop_cycles_and_dialectical_consistency() {
        let mut nodes = BTreeMap::new();
        let mut edges = Vec::new();
        let mut ec = 0usize;
        let p1 = make_biconnected_pillar(&mut nodes, &mut edges, "P1", 10, "core_A", &mut ec);

        // Consistent dialectical defense triangle: OBJ --[objection_to]--> P1_0, P1_1 --[rebuttal_to]--> OBJ.
        // Product around P1_0 - P1_1 - OBJ - P1_0 = (+1)*(-1)*(-1) = +1 (FLAT! Must NOT excise!)
        nodes.insert(
            "OBJ_0".into(),
            EpistemicNode::new("OBJ_0", "objection_0", "human_voiced", false),
        );
        let d_e1 = {
            ec += 1;
            let id = format!("e{ec:04}");
            edges.push(EpistemicEdge::new(
                &id,
                "OBJ_0",
                &p1[0],
                "stet:objection_to",
                "human_voiced",
            ));
            id
        };
        let d_e2 = {
            ec += 1;
            let id = format!("e{ec:04}");
            edges.push(EpistemicEdge::new(
                &id,
                &p1[1],
                "OBJ_0",
                "stet:rebuttal_to",
                "human_voiced",
            ));
            id
        };

        // Planted 3-hop, 4-hop, and 5-hop indirect frustrated cycles with a model_only corrupt edge.
        let mut corrupt_eids = Vec::new();
        // 3-hop: P1_2 --(coauthored)-- BR3 --(model_only neg)-- P1_3 (with P1_2--P1_3 canon pos)
        nodes.insert(
            "BR3".into(),
            EpistemicNode::new("BR3", "bridge_3hop", "model_only", false),
        );
        ec += 1;
        edges.push(EpistemicEdge::new(
            format!("e{ec:04}"),
            &p1[2],
            "BR3",
            "stet:premise_of",
            "coauthored",
        ));
        ec += 1;
        let bad3 = format!("e{ec:04}");
        edges.push(EpistemicEdge::new(
            &bad3,
            "BR3",
            &p1[3],
            "stet:objection_to",
            "model_only",
        ));
        corrupt_eids.push(bad3);

        // 4-hop: P1_4 -- BR4a --(model_only neg)-- BR4b -- P1_5
        for b in ["BR4a", "BR4b"] {
            nodes.insert(b.into(), EpistemicNode::new(b, b, "model_only", false));
        }
        ec += 1;
        edges.push(EpistemicEdge::new(
            format!("e{ec:04}"),
            &p1[4],
            "BR4a",
            "stet:premise_of",
            "coauthored",
        ));
        ec += 1;
        let bad4 = format!("e{ec:04}");
        edges.push(EpistemicEdge::new(
            &bad4,
            "BR4a",
            "BR4b",
            "contradicts",
            "model_only",
        ));
        corrupt_eids.push(bad4);
        ec += 1;
        edges.push(EpistemicEdge::new(
            format!("e{ec:04}"),
            "BR4b",
            &p1[5],
            "supports",
            "coauthored",
        ));

        // 5-hop: P1_6 -- BR5a -- BR5b --(model_only neg)-- BR5c -- P1_7
        for b in ["BR5a", "BR5b", "BR5c"] {
            nodes.insert(b.into(), EpistemicNode::new(b, b, "proposed", false));
        }
        ec += 1;
        edges.push(EpistemicEdge::new(
            format!("e{ec:04}"),
            &p1[6],
            "BR5a",
            "stet:premise_of",
            "coauthored",
        ));
        ec += 1;
        edges.push(EpistemicEdge::new(
            format!("e{ec:04}"),
            "BR5a",
            "BR5b",
            "stet:entails",
            "coauthored",
        ));
        ec += 1;
        let bad5 = format!("e{ec:04}");
        edges.push(EpistemicEdge::new(
            &bad5,
            "BR5b",
            "BR5c",
            "stet:objection_to",
            "model_only",
        ));
        corrupt_eids.push(bad5);
        ec += 1;
        edges.push(EpistemicEdge::new(
            format!("e{ec:04}"),
            "BR5c",
            &p1[7],
            "supports",
            "coauthored",
        ));

        let kernel = WeiqiGaugeKernel::new(nodes, edges);
        let all_n: BTreeSet<String> = kernel.nodes.keys().cloned().collect();
        let all_e: BTreeSet<String> = kernel.edges.keys().cloned().collect();
        let cycles = kernel.find_shortest_frustrated_cycles(&all_n, &all_e, 6);
        let lens: BTreeSet<usize> = cycles.iter().map(Vec::len).collect();
        assert!(lens.contains(&3), "must detect 3-hop cycle: {lens:?}");
        assert!(lens.contains(&4), "must detect 4-hop cycle: {lens:?}");
        assert!(lens.contains(&5), "must detect 5-hop cycle: {lens:?}");

        let out = kernel.run();
        assert!(!out.spec_before.is_flat);
        assert!(out.spec_after.is_flat);
        assert_eq!(out.scope_splits.len(), 0);
        for bad in &corrupt_eids {
            assert!(
                out.excised_eids.contains(bad),
                "expected corrupt edge {bad} in excised {:?}",
                out.excised_eids
            );
        }
        assert!(
            !out.excised_eids.contains(&d_e1) && !out.excised_eids.contains(&d_e2),
            "consistent dialectical defense triangle must have 0% false positives"
        );
    }

    #[test]
    fn kill_gate_2_weiqi_zero_liberty_zombie_capture_and_independent_pillar_safety() {
        let mut nodes = BTreeMap::new();
        let mut edges = Vec::new();
        let mut ec = 0usize;
        let p1 = make_biconnected_pillar(&mut nodes, &mut edges, "P1", 6, "core_A", &mut ec);
        let p4 = make_biconnected_pillar(
            &mut nodes,
            &mut edges,
            "P4",
            6,
            "independent_core_D",
            &mut ec,
        );

        // Retired boundary walls B0, B1 superseded by human_traced P1_0, P1_1.
        for b in ["SUP_B0", "SUP_B1"] {
            nodes.insert(b.into(), EpistemicNode::new(b, b, "human_voiced", false));
        }
        ec += 1;
        edges.push(EpistemicEdge::new(
            format!("e{ec:04}"),
            &p1[0],
            "SUP_B0",
            "supersedes",
            "human_traced",
        ));
        ec += 1;
        edges.push(EpistemicEdge::new(
            format!("e{ec:04}"),
            &p1[1],
            "SUP_B1",
            "supersedes",
            "human_traced",
        ));

        // 3-node multi-hop zombie cluster including a derived `human_voiced` FALSE EYE (is_anchor_root = false).
        nodes.insert(
            "Z0".into(),
            EpistemicNode::new("Z0", "zombie_false_eye", "human_voiced", false),
        );
        nodes.insert(
            "Z1".into(),
            EpistemicNode::new("Z1", "zombie_mid", "coauthored", false),
        );
        nodes.insert(
            "Z2".into(),
            EpistemicNode::new("Z2", "zombie_leaf", "model_only", false),
        );
        for (u, v) in [
            ("SUP_B0", "Z0"),
            ("SUP_B1", "Z1"),
            ("Z0", "Z1"),
            ("Z1", "Z2"),
            ("Z2", "Z0"),
        ] {
            ec += 1;
            edges.push(EpistemicEdge::new(
                format!("e{ec:04}"),
                u,
                v,
                "stet:entails",
                "coauthored",
            ));
        }

        let kernel = WeiqiGaugeKernel::new(nodes, edges);
        let out = kernel.run();

        // 100% zombie capture (0.0% leakage) with exact aji trace.
        for z in ["Z0", "Z1", "Z2"] {
            assert!(
                out.zombies_captured.contains(z),
                "zombie {z} must be captured"
            );
            assert!(
                !out.live_canon.contains(z),
                "zombie {z} must not leak into live_canon"
            );
        }
        assert_eq!(out.aji_traces.len(), 1);
        assert_eq!(out.aji_traces[0].captured_nodes, vec!["Z0", "Z1", "Z2"]);
        assert_eq!(out.aji_traces[0].boundary_walls, vec!["SUP_B0", "SUP_B1"]);
        assert_eq!(out.aji_traces[0].external_liberties, 0);
        assert_eq!(out.aji_traces[0].surviving_eyes, 0);

        // Independent pillar P4 has 0% false capture.
        for nid in &p4 {
            assert!(
                out.live_canon.contains(nid),
                "independent pillar node {nid} must never be falsely captured"
            );
        }
    }

    #[test]
    fn kill_gate_3_protected_vortex_two_eyed_core_protection_and_scope_split() {
        let mut nodes = BTreeMap::new();
        let mut edges = Vec::new();
        let mut ec = 0usize;
        let p1 = make_biconnected_pillar(&mut nodes, &mut edges, "P1", 6, "core_A", &mut ec);
        let p2 = make_biconnected_pillar(&mut nodes, &mut edges, "P2", 6, "core_B", &mut ec);
        let core_edges_before: BTreeSet<String> = edges.iter().map(|e| e.edge_id.clone()).collect();

        // Genuine Protected-Vortex paradox purely inside the Two-Eyed human_traced core:
        // P1_0 --[stet:entails]--> P2_0 and P1_1 --[contradicts]--> P2_1.
        ec += 1;
        let pos_bridge = format!("e{ec:04}");
        edges.push(EpistemicEdge::new(
            &pos_bridge,
            &p1[0],
            &p2[0],
            "stet:entails",
            "human_traced",
        ));
        ec += 1;
        let seam_neg = format!("e{ec:04}");
        edges.push(EpistemicEdge::new(
            &seam_neg,
            &p1[1],
            &p2[1],
            "contradicts",
            "human_traced",
        ));

        // Also inject noisy model_only contradictions on core to verify 0% core harm.
        ec += 1;
        let noise_e = format!("e{ec:04}");
        edges.push(EpistemicEdge::new(
            &noise_e,
            &p1[2],
            &p1[4],
            "contradicts",
            "model_only",
        ));

        let kernel = WeiqiGaugeKernel::new(nodes, edges);
        let out = kernel.run();

        // Every P1 & P2 node must be Two-Eyed and survive in live_canon.
        for nid in p1.iter().chain(p2.iter()) {
            assert!(out.two_eyed_core.contains(nid), "{nid} must be two-eyed");
            assert!(
                out.live_canon.contains(nid),
                "{nid} must survive in live_canon"
            );
        }
        // Protected-Vortex emits exact ScopeSplit on the negative seam rather than excising canon!
        assert_eq!(out.scope_splits.len(), 1);
        assert_eq!(out.scope_splits[0].seam_edge, seam_neg);
        assert_eq!(out.scope_splits[0].context_sheets, [0, 1]);

        // 0% human canon harm: neither pillar edges nor vortex bridge/seam are excised!
        let excised_set: BTreeSet<&str> = out.excised_eids.iter().map(String::as_str).collect();
        for ce in &core_edges_before {
            assert!(
                !excised_set.contains(ce.as_str()),
                "core edge {ce} must not be excised"
            );
        }
        assert!(!excised_set.contains(pos_bridge.as_str()));
        assert!(!excised_set.contains(seam_neg.as_str()));
        assert!(
            excised_set.contains(noise_e.as_str()),
            "noisy model edge must be excised"
        );
        assert!(out.spec_after.is_flat);
    }

    #[test]
    fn kill_gate_4_sybil_proof_menger_two_eyes() {
        let mut nodes = BTreeMap::new();
        let mut edges = Vec::new();
        let mut ec = 0usize;
        let core = make_biconnected_pillar(&mut nodes, &mut edges, "CORE", 6, "core", &mut ec);

        // Attach a 100-node densely interconnected Sybil clique behind 1 bottleneck node `BOTTLE`.
        nodes.insert(
            "BOTTLE".into(),
            EpistemicNode::new("BOTTLE", "single_bottleneck", "human_traced", false),
        );
        ec += 1;
        edges.push(EpistemicEdge::new(
            format!("e{ec:04}"),
            &core[0],
            "BOTTLE",
            "supports",
            "human_traced",
        ));
        ec += 1;
        edges.push(EpistemicEdge::new(
            format!("e{ec:04}"),
            &core[1],
            "BOTTLE",
            "supports",
            "human_traced",
        ));

        // Even if a Sybil node claims anchor status behind `BOTTLE`, Menger max-flow through
        // `BOTTLE` is strictly <= 1!
        nodes.insert(
            "SYBIL_LEADER".into(),
            EpistemicNode::new("SYBIL_LEADER", "sybil_leader", "human_traced", true),
        );
        ec += 1;
        edges.push(EpistemicEdge::new(
            format!("e{ec:04}"),
            "BOTTLE",
            "SYBIL_LEADER",
            "supports",
            "human_traced",
        ));

        for i in 0..100 {
            let sid = format!("SYB_{i:03}");
            nodes.insert(
                sid.clone(),
                EpistemicNode::new(&sid, &sid, "model_only", false),
            );
            ec += 1;
            edges.push(EpistemicEdge::new(
                format!("e{ec:04}"),
                "SYBIL_LEADER",
                &sid,
                "supports",
                "human_traced",
            ));
            ec += 1;
            edges.push(EpistemicEdge::new(
                format!("e{ec:04}"),
                "BOTTLE",
                &sid,
                "supports",
                "human_traced",
            ));
        }

        // Also test an ANCHOR cut-vertex bottleneck: `DANGLING_ANCHOR` connects via two paths
        // through `X1` and `X2` to a SINGLE anchor `CORE_2` -> still 1-vertex-cut => NOT 2-eyed!
        nodes.insert(
            "DANGLING_ANCHOR".into(),
            EpistemicNode::new("DANGLING_ANCHOR", "dangling", "human_traced", true),
        );
        for x in ["X1", "X2"] {
            nodes.insert(x.into(), EpistemicNode::new(x, x, "human_traced", false));
            ec += 1;
            edges.push(EpistemicEdge::new(
                format!("e{ec:04}"),
                "DANGLING_ANCHOR",
                x,
                "supports",
                "human_traced",
            ));
            ec += 1;
            edges.push(EpistemicEdge::new(
                format!("e{ec:04}"),
                x,
                &core[2],
                "supports",
                "human_traced",
            ));
        }

        let kernel = WeiqiGaugeKernel::new(nodes, edges);
        let all_n: BTreeSet<String> = kernel.nodes.keys().cloned().collect();
        let all_e: BTreeSet<String> = kernel.edges.keys().cloned().collect();
        let two_eyed = kernel.compute_two_eyed_core(&all_n, &all_e);

        for c in &core {
            assert!(
                two_eyed.contains(c),
                "biconnected core node {c} must be 2-eyed"
            );
        }
        assert!(
            !two_eyed.contains("SYBIL_LEADER"),
            "100 Sybils behind 1 bottleneck must NEVER achieve Two-Eyed core protection"
        );
        assert!(
            !two_eyed.contains("BOTTLE"),
            "non-anchor bottleneck must not be in Two-Eyed core"
        );
        assert!(
            !two_eyed.contains("DANGLING_ANCHOR"),
            "anchor separated by a single anchor cut-vertex must NOT be 2-eyed"
        );
        for i in 0..100 {
            assert!(!two_eyed.contains(&format!("SYB_{i:03}")));
        }
    }

    #[test]
    fn kill_gate_5_lambda0_flatness_and_ko_threat_max_entropy_disambiguation() {
        // Test Ko-threat active disambiguation across chain lengths k = 2..=5.
        for k in 2usize..=5 {
            let mut nodes = BTreeMap::new();
            nodes.insert(
                "a0".into(),
                EpistemicNode::new("a0", "anchor_0", "human_traced", true),
            );
            nodes.insert(
                "a1".into(),
                EpistemicNode::new("a1", "anchor_1", "human_traced", true),
            );
            nodes.insert(
                "w_ext".into(),
                EpistemicNode::new("w_ext", "ext_anchor", "human_traced", true),
            );
            let mut chain = vec!["a0".to_owned()];
            for i in 1..k {
                let m = format!("m{i}");
                nodes.insert(m.clone(), EpistemicNode::new(&m, &m, "model_only", false));
                chain.push(m);
            }
            chain.push("a1".to_owned());

            // True spins all +1; fault is edge index `fault_idx`.
            let fault_idx = k / 2;
            let mut edges = vec![
                EpistemicEdge::new("ec0", "a0", "a1", "stet:entails", "human_traced"),
                EpistemicEdge::new("ec1", "a0", "w_ext", "stet:entails", "human_traced"),
            ];
            let mut tied_eids = Vec::new();
            for i in 0..k {
                let eid = format!("eb_{i}");
                let rel = if i == fault_idx {
                    "contradicts"
                } else {
                    "stet:entails"
                };
                edges.push(EpistemicEdge::new(
                    &eid,
                    &chain[i],
                    &chain[i + 1],
                    rel,
                    "model_only",
                ));
                tied_eids.push(eid);
            }

            let kernel = WeiqiGaugeKernel::new(nodes.clone(), edges.clone());
            let outcome = kernel.run();
            assert!(
                !outcome.spec_before.is_flat,
                "k={k} must be frustrated before"
            );
            assert!(outcome.spec_before.max_lambda0 > 0.0);
            assert!(outcome.spec_after.is_flat, "k={k} must be flat after");
            assert_eq!(outcome.spec_after.max_lambda0, 0.0);
            assert!(
                !outcome.ko_ties.is_empty(),
                "equal-weight chain must surface ko_ties"
            );

            // Build all k single-fault hypotheses.
            let mut hyps: BTreeMap<String, BTreeMap<String, i8>> = BTreeMap::new();
            for h_eid in &tied_eids {
                let mut g = BTreeMap::new();
                g.insert("a0".to_owned(), 1i8);
                g.insert("a1".to_owned(), 1i8);
                g.insert("w_ext".to_owned(), 1i8);
                for i in 0..(k - 1) {
                    let ei = &edges[2 + i];
                    let pol = ei.polarity().unwrap();
                    let eff = if ei.edge_id == *h_eid { -pol } else { pol };
                    let prev = g[&chain[i]];
                    g.insert(chain[i + 1].clone(), prev * eff);
                }
                hyps.insert(h_eid.clone(), g);
            }

            let existing: HashSet<(String, String)> = edges
                .iter()
                .map(|e| {
                    if e.u <= e.v {
                        (e.u.clone(), e.v.clone())
                    } else {
                        (e.v.clone(), e.u.clone())
                    }
                })
                .collect();
            let all_u: Vec<String> = nodes.keys().cloned().collect();
            let mut cand_pairs = Vec::new();
            for i in 0..all_u.len() {
                for j in (i + 1)..all_u.len() {
                    let pair = (all_u[i].clone(), all_u[j].clone());
                    if !existing.contains(&pair) {
                        cand_pairs.push(pair);
                    }
                }
            }
            let anchor_ids: BTreeSet<String> = ["a0", "a1", "w_ext"]
                .into_iter()
                .map(str::to_owned)
                .collect();

            let mut queries = 0usize;
            while hyps.len() > 1 {
                let q = kernel
                    .select_ko_threat_query(&hyps, &cand_pairs, &anchor_ids)
                    .expect("must select a splitting Ko-threat query");
                assert!(q.information_gain_bits > 0.0);
                queries += 1;
                // True answer is always +1 since all true_sigma = +1.
                hyps.retain(|_, g| g[&q.u] * g[&q.w] == 1);
            }
            let winner = hyps.keys().next().unwrap();
            assert_eq!(winner, &format!("eb_{fault_idx}"));
            let ceil_log2 = (k as f64).log2().ceil() as usize;
            assert!(
                queries <= ceil_log2,
                "k={k} should resolve in <= ceil(log2(k))={ceil_log2} queries, took {queries}"
            );
        }
    }

    #[test]
    fn end_to_end_sqlcipher_vault_audit_enforces_slice_isolation_privacy_and_readonly() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("vault.db");
        let key = Key::from_bytes([0x42; 32]);
        let vault =
            Vault::open_with_entropy(&db_path, key.clone(), RootEntropy::from_bytes([0x19; 32]))
                .unwrap();
        let root = vault.root_actor().unwrap().pubkey;
        let bot = vault
            .ensure_derived_actor(AuthorRole::Bot, "stet:audit-tester")
            .unwrap()
            .pubkey;

        // 1. Seed Plane 1 ("solo"): 4-node biconnected human canon core + bot 3-hop contradiction
        //    + human `supersedes` boundary wall capturing a zombie + a `vault_only` secret node!
        for (id, text, vis) in [
            ("m0", "core axiom zero", Visibility::Public),
            ("m1", "core axiom one", Visibility::Public),
            ("m2", "core axiom two", Visibility::Public),
            ("m3", "core axiom three", Visibility::Public),
            ("m_wall", "retired belief wall", Visibility::Public),
            ("m_zomb", "interior zombie belief", Visibility::Public),
            (
                "m_secret",
                "vault_only private belief",
                Visibility::VaultOnly,
            ),
        ] {
            let author = if id == "m_zomb" {
                bot.clone()
            } else {
                root.clone()
            };
            vault
                .insert_node(NewNode {
                    id: id.into(),
                    kind: NodeKind::Meme,
                    author_pubkey: author,
                    parent_id: None,
                    span: None,
                    content: text.into(),
                    visibility: vis,
                    publish_after: None,
                    heads: vec![],
                    meta_json: None,
                    created_at: 1_000,
                })
                .unwrap();
        }
        // Biconnected core m0-m1-m2-m3 + chords m0-m2, m1-m3 (all canon human).
        for (idx, (u, v)) in [
            ("m0", "m1"),
            ("m1", "m2"),
            ("m2", "m3"),
            ("m3", "m0"),
            ("m0", "m2"),
            ("m1", "m3"),
        ]
        .into_iter()
        .enumerate()
        {
            vault
                .insert_arrow(NewArrow {
                    id: format!("a_core_{idx}"),
                    source_id: u.into(),
                    target_id: v.into(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Namespaced("stet:entails".into()),
                    author_pubkey: root.clone(),
                    status: ArrowStatus::Canon,
                    rationale: Some("core entailment".into()),
                    meta_json: None,
                    valid_from: 1_000,
                    valid_until: None,
                    created_at: 1_000,
                })
                .unwrap();
        }
        // Bot-proposed contradiction on core (must be localized as excised_suspect, 0% core harm!).
        vault
            .insert_arrow(NewArrow {
                id: "a_bot_bad".into(),
                source_id: "m0".into(),
                target_id: "m1".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Contradicts,
                author_pubkey: bot.clone(),
                status: ArrowStatus::Proposed,
                rationale: Some("hallucinated contradiction".into()),
                meta_json: None,
                valid_from: 1_100,
                valid_until: None,
                created_at: 1_100,
            })
            .unwrap();
        // Bot-proposed supersedes against core m3 (MUST NOT retire core m3!).
        vault
            .insert_arrow(NewArrow {
                id: "a_bot_sup".into(),
                source_id: "m_zomb".into(),
                target_id: "m3".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supersedes,
                author_pubkey: bot.clone(),
                status: ArrowStatus::Proposed,
                rationale: Some("unauthorized bot supersedes".into()),
                meta_json: None,
                valid_from: 1_150,
                valid_until: None,
                created_at: 1_150,
            })
            .unwrap();
        // Human canon supersedes retiring m_wall + zombie m_zomb hanging off m_wall.
        vault
            .insert_arrow(NewArrow {
                id: "a_hum_sup".into(),
                source_id: "m0".into(),
                target_id: "m_wall".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supersedes,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: Some("m0 supersedes m_wall".into()),
                meta_json: None,
                valid_from: 1_200,
                valid_until: None,
                created_at: 1_200,
            })
            .unwrap();
        vault
            .insert_arrow(NewArrow {
                id: "a_wall_zomb".into(),
                source_id: "m_wall".into(),
                target_id: "m_zomb".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                author_pubkey: bot.clone(),
                status: ArrowStatus::Proposed,
                rationale: Some("derived from retired wall".into()),
                meta_json: None,
                valid_from: 1_210,
                valid_until: None,
                created_at: 1_210,
            })
            .unwrap();
        // Contradiction touching vault_only m_secret (must NEVER appear in audit!).
        vault
            .insert_arrow(NewArrow {
                id: "a_secret_neg".into(),
                source_id: "m_secret".into(),
                target_id: "m0".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Contradicts,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: Some("private contradiction".into()),
                meta_json: None,
                valid_from: 1_220,
                valid_until: None,
                created_at: 1_220,
            })
            .unwrap();

        // 2. Seed Plane 2 ("project:alpha"): isolated from "solo"!
        let p_inv = vault
            .record_project_note(RecordProjectNoteRequest {
                project: "alpha".into(),
                note_kind: ProjectNoteKind::Invariant,
                title: Some("Alpha Invariant 1".into()),
                content: "Never mutate vault_only rows.".into(),
                code_refs: vec![],
                supersedes: vec![],
                contradicts: vec![],
                supports: vec![],
                tags: vec![],
                source_ref: None,
                visibility: Some(Visibility::Public),
                thought_field_visible: Some(false),
                as_human: true,
                model: None,
                created_at: Some(2_000),
            })
            .unwrap();
        let p_dec = vault
            .record_project_note(RecordProjectNoteRequest {
                project: "alpha".into(),
                note_kind: ProjectNoteKind::Decision,
                title: Some("Alpha Decision 2".into()),
                content: "Audit engine runs strictly read-only.".into(),
                code_refs: vec![],
                supersedes: vec![],
                contradicts: vec![],
                supports: vec![p_inv.node.id.clone()],
                tags: vec![],
                source_ref: None,
                visibility: Some(Visibility::Public),
                thought_field_visible: Some(false),
                as_human: true,
                model: None,
                created_at: Some(2_100),
            })
            .unwrap();

        let epoch_before = vault.graph_epoch();

        // Audit Plane 1 ("solo"): strictly excludes Plane 2 and `vault_only`.
        let solo_rep = vault
            .audit_epistemic_topology(EpistemicAuditRequest::default())
            .unwrap();
        assert_eq!(
            vault.graph_epoch(),
            epoch_before,
            "audit MUST NOT increment write epoch"
        );
        assert!(solo_rep.read_only);
        assert_eq!(solo_rep.slice_id, "solo");
        assert_eq!(solo_rep.summary.two_eyed_core_count, 4);
        assert_eq!(solo_rep.summary.retired_wall_count, 1);
        assert_eq!(solo_rep.retired_walls[0].node_id, "m_wall");
        assert_eq!(solo_rep.summary.zombies_captured_count, 1);
        assert_eq!(solo_rep.aji_traces[0].captured_nodes[0].node_id, "m_zomb");
        assert_eq!(solo_rep.summary.excised_suspect_count, 1);
        assert_eq!(solo_rep.excised_suspects[0].edge_id, "a_bot_bad");
        assert!(!solo_rep.summary.spec_before.is_flat);
        assert!(solo_rep.summary.spec_after.is_flat);

        // Fail-closed privacy & Plane 1/2 isolation checks on serialized JSON.
        let solo_json = serde_json::to_string(&solo_rep).unwrap();
        assert!(
            !solo_json.contains("m_secret"),
            "vault_only node must NEVER leak"
        );
        assert!(!solo_json.contains("vault_only private belief"));
        assert!(
            !solo_json.contains(&p_inv.node.id),
            "Plane 2 note must stay out of solo"
        );
        assert!(
            !solo_json.contains(&p_dec.node.id),
            "Plane 2 note must stay out of solo"
        );

        // Audit Plane 2 ("project:alpha"): strictly scoped to Plane 2, flat!
        let proj_rep = vault
            .audit_epistemic_topology(EpistemicAuditRequest {
                slice_id: Some("project:alpha".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(proj_rep.slice_id, "project:alpha");
        assert_eq!(proj_rep.summary.node_count, 2);
        assert_eq!(proj_rep.summary.edge_count, 1);
        assert!(proj_rep.summary.spec_before.is_flat);
        assert!(proj_rep.summary.spec_after.is_flat);
        let proj_json = serde_json::to_string(&proj_rep).unwrap();
        assert!(
            !proj_json.contains("core axiom zero"),
            "Plane 1 must stay out of project:alpha"
        );

        // Canon-only audit excludes `a_bot_bad`, so Plane 1 canon is already flat!
        let canon_rep = vault
            .audit_epistemic_topology(EpistemicAuditRequest {
                include_proposed: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert!(canon_rep.summary.spec_before.is_flat);
        assert_eq!(canon_rep.summary.excised_suspect_count, 0);

        vault.close().unwrap();

        // OS-level strictly SQLITE_OPEN_READ_ONLY direct file audit!
        let ro_rep = Vault::audit_epistemic_topology_readonly_file(
            &db_path,
            &key,
            EpistemicAuditRequest::default(),
        )
        .unwrap();
        assert_eq!(ro_rep.summary, solo_rep.summary);
        assert_eq!(ro_rep.excised_suspects, solo_rep.excised_suspects);
        assert_eq!(ro_rep.aji_traces, solo_rep.aji_traces);
    }

    #[test]
    fn chronological_supersedes_captures_multi_hop_zombies_and_blocks_bot_meta_spoof() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("chrono_weiqi.db");
        let key = Key::from_bytes([0x5a; 32]);
        let vault =
            Vault::open_with_entropy(&db_path, key.clone(), RootEntropy::from_bytes([0x5b; 32]))
                .unwrap();
        let root = vault.root_actor().unwrap().pubkey;
        let bot = vault
            .ensure_derived_actor(AuthorRole::Bot, "stet:chrono-tester")
            .unwrap()
            .pubkey;

        for (id, text, author, meta) in [
            ("n_new", "Updated principle", root.as_str(), None),
            ("n_old", "Retired premise", root.as_str(), None),
            ("z_hop1", "Derived claim hop 1", bot.as_str(), None),
            ("z_hop2", "Derived claim hop 2", bot.as_str(), None),
            ("z_pre_expired", "Pre-expired bystander", bot.as_str(), None),
            (
                "z_spoof",
                "Bot trying to spoof human_traced",
                bot.as_str(),
                Some(r#"{"grounding":"human_traced","is_anchor_root":true}"#),
            ),
        ] {
            vault
                .insert_node(NewNode {
                    id: id.into(),
                    kind: NodeKind::Meme,
                    author_pubkey: author.into(),
                    parent_id: None,
                    span: None,
                    content: text.into(),
                    visibility: Visibility::Public,
                    publish_after: None,
                    heads: vec![],
                    meta_json: meta.map(str::to_owned),
                    created_at: 950,
                })
                .unwrap();
        }

        // 1. Chronologically EARLIER outgoing edges from `n_old` (valid_from=1000 < supersedes 1200):
        //    `n_old --[stet:entails]--> z_hop1 --[stet:entails]--> z_hop2`
        //    and `n_old --[supports]--> z_spoof`.
        vault
            .insert_arrow(NewArrow {
                id: "e_old_hop1".into(),
                source_id: "n_old".into(),
                target_id: "z_hop1".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Namespaced("stet:entails".into()),
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: None,
                meta_json: None,
                valid_from: 1_000,
                valid_until: None,
                created_at: 1_000,
            })
            .unwrap();
        vault
            .insert_arrow(NewArrow {
                id: "e_hop1_hop2".into(),
                source_id: "z_hop1".into(),
                target_id: "z_hop2".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Namespaced("stet:entails".into()),
                author_pubkey: bot.clone(),
                status: ArrowStatus::Proposed,
                rationale: None,
                meta_json: None,
                valid_from: 1_050,
                valid_until: None,
                created_at: 1_050,
            })
            .unwrap();
        vault
            .insert_arrow(NewArrow {
                id: "e_old_spoof".into(),
                source_id: "n_old".into(),
                target_id: "z_spoof".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                author_pubkey: bot.clone(),
                status: ArrowStatus::Proposed,
                rationale: None,
                meta_json: None,
                valid_from: 1_060,
                valid_until: None,
                created_at: 1_060,
            })
            .unwrap();
        // Edge explicitly invalidated BEFORE retirement (valid_until=1100 < 1200) must NOT resurrect!
        vault
            .insert_arrow(NewArrow {
                id: "e_old_pre_expired".into(),
                source_id: "n_old".into(),
                target_id: "z_pre_expired".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: None,
                meta_json: None,
                valid_from: 1_000,
                valid_until: Some(1_100),
                created_at: 1_000,
            })
            .unwrap();

        // 2. Chronologically LATER canon human `supersedes` at valid_from=1200:
        //    `mod.rs` automatically stamps `valid_until = 1200` on `e_old_hop1` and `e_old_spoof`!
        vault
            .insert_arrow(NewArrow {
                id: "e_sup".into(),
                source_id: "n_new".into(),
                target_id: "n_old".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supersedes,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: Some("supersede old premise".into()),
                meta_json: None,
                valid_from: 1_200,
                valid_until: None,
                created_at: 1_200,
            })
            .unwrap();

        // Verify SQLite really stamped `valid_until = 1200` on `e_old_hop1` (reproducing production!).
        let stamped: Option<i64> = vault
            .read_only(|conn| {
                conn.query_row(
                    "SELECT valid_until FROM arrows WHERE id = 'e_old_hop1'",
                    [],
                    |r| r.get(0),
                )
                .map_err(StoreError::from)
            })
            .unwrap();
        assert_eq!(stamped, Some(1_200));

        // Time-travel BEFORE retirement (`as_of = 1150`): nothing retired, 0 zombies.
        let before = vault
            .audit_epistemic_topology(EpistemicAuditRequest {
                as_of: Some(1_150),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(before.summary.retired_wall_count, 0);
        assert_eq!(before.summary.zombies_captured_count, 0);

        // Current state (`as_of = None`): captures `z_hop1`, `z_hop2`, AND `z_spoof` (bot spoof
        // blocked so `z_spoof` has 0 anchored eyes!), while `z_pre_expired` is NOT captured.
        let after = vault
            .audit_epistemic_topology(EpistemicAuditRequest::default())
            .unwrap();
        assert_eq!(after.summary.retired_wall_count, 1);
        let captured_ids: BTreeSet<String> = after
            .aji_traces
            .iter()
            .flat_map(|t| t.captured_nodes.iter().map(|n| n.node_id.clone()))
            .collect();
        assert!(
            captured_ids.contains("z_hop1"),
            "missed hop-1 chronological zombie: {captured_ids:?}"
        );
        assert!(
            captured_ids.contains("z_hop2"),
            "missed hop-2 chronological zombie: {captured_ids:?}"
        );
        assert!(
            captured_ids.contains("z_spoof"),
            "bot meta spoof escaped zombie capture: {captured_ids:?}"
        );
        assert!(
            !captured_ids.contains("z_pre_expired"),
            "pre-expired edge resurrected: {captured_ids:?}"
        );
        let spoof_node = after
            .aji_traces
            .iter()
            .flat_map(|t| t.captured_nodes.iter())
            .find(|n| n.node_id == "z_spoof")
            .unwrap();
        assert_eq!(spoof_node.provenance, "model_only");
        assert!(!spoof_node.is_anchor_root);

        // Same result with explicit `as_of = 1250` post-retirement.
        let post = vault
            .audit_epistemic_topology(EpistemicAuditRequest {
                as_of: Some(1_250),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(post.summary.zombies_captured_count, 3);
    }

    #[test]
    fn regression_1_author_role_provenance_ceiling_blocks_meta_and_human_accepted_ai_spoofs() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("prov_ceiling.db");
        let key = Key::from_bytes([0x61; 32]);
        let vault =
            Vault::open_with_entropy(&db_path, key.clone(), RootEntropy::from_bytes([0x62; 32]))
                .unwrap();
        let root = vault.root_actor().unwrap().pubkey;
        let bot = vault
            .ensure_derived_actor(AuthorRole::Bot, "stet:spoof-bot")
            .unwrap()
            .pubkey;
        let proxy = vault
            .ensure_derived_actor(AuthorRole::ProxySim, "stet:spoof-proxy")
            .unwrap()
            .pubkey;
        let coauth = vault
            .ensure_derived_actor(AuthorRole::HumanAcceptedAi, "stet:spoof-coauth")
            .unwrap()
            .pubkey;

        // Genuine human essay block for verifying quote-grounded memes remain anchored.
        vault
            .insert_node(NewNode {
                id: "b_human".into(),
                kind: NodeKind::Block,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: "Authentic human essay block.".into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 900,
            })
            .unwrap();

        for (id, kind, author, meta) in [
            ("n_new", NodeKind::Meme, root.as_str(), None),
            ("n_old", NodeKind::Meme, root.as_str(), None),
            // 1. Bot spoofing `provenance_role = "human"` + `trace` + `is_anchor_root`.
            (
                "bot_prov_role_meme",
                NodeKind::Meme,
                bot.as_str(),
                Some(r#"{"provenance_role":"human","trace":{},"is_anchor_root":true}"#),
            ),
            // 2. Bot spoofing `grounding = "coauthored"`.
            (
                "bot_coauth_meme",
                NodeKind::Meme,
                bot.as_str(),
                Some(r#"{"grounding":"coauthored","is_anchor_root":true}"#),
            ),
            // 3. ProxySim spoofing `grounding = "canon"` on a non-Meme Block.
            (
                "proxy_canon_block",
                NodeKind::Block,
                proxy.as_str(),
                Some(r#"{"grounding":"canon","provenance_role":"human","is_anchor_root":true}"#),
            ),
            // 4. Bot spoofing `provenance_role = "human"` on a non-Meme Block.
            (
                "bot_prov_role_block",
                NodeKind::Block,
                bot.as_str(),
                Some(r#"{"provenance_role":"human","trace":{},"is_anchor_root":true}"#),
            ),
            // 5. HumanAcceptedAi spoofing `grounding = "human_traced"`.
            (
                "coauth_grounding_meme",
                NodeKind::Meme,
                coauth.as_str(),
                Some(r#"{"grounding":"human_traced","is_anchor_root":true}"#),
            ),
            // 6. HumanAcceptedAi spoofing `provenance_role = "human"` on a non-Meme Block.
            (
                "coauth_prov_role_block",
                NodeKind::Block,
                coauth.as_str(),
                Some(r#"{"provenance_role":"human","trace":{},"is_anchor_root":true}"#),
            ),
            // 7. Legitimate bot-synthesized Meme with verified human quote gloss -> stays anchored!
            ("meme_human_quoted", NodeKind::Meme, bot.as_str(), None),
        ] {
            vault
                .insert_node(NewNode {
                    id: id.into(),
                    kind,
                    author_pubkey: author.into(),
                    parent_id: None,
                    span: None,
                    content: format!("node {id}"),
                    visibility: Visibility::Public,
                    publish_after: None,
                    heads: vec![],
                    meta_json: meta.map(str::to_owned),
                    created_at: 950,
                })
                .unwrap();
        }
        vault
            .update_local_meta(
                "meme_human_quoted",
                serde_json::json!({
                    "quote_glosses": [{
                        "block_id": "b_human",
                        "quote": "Authentic human essay block.",
                        "translation": "Verified human quote gloss."
                    }]
                }),
            )
            .unwrap();

        // Attach every spoofed node and the genuinely quoted meme positively to `n_old`.
        for (idx, dst) in [
            "bot_prov_role_meme",
            "bot_coauth_meme",
            "proxy_canon_block",
            "bot_prov_role_block",
            "coauth_grounding_meme",
            "coauth_prov_role_block",
            "meme_human_quoted",
        ]
        .into_iter()
        .enumerate()
        {
            vault
                .insert_arrow(NewArrow {
                    id: format!("e_dep_{idx}"),
                    source_id: "n_old".into(),
                    target_id: dst.into(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Supports,
                    author_pubkey: bot.clone(),
                    status: ArrowStatus::Proposed,
                    rationale: None,
                    meta_json: None,
                    valid_from: 1_000,
                    valid_until: None,
                    created_at: 1_000,
                })
                .unwrap();
        }

        // Human canon `supersedes` retires `n_old`.
        vault
            .insert_arrow(NewArrow {
                id: "e_retire".into(),
                source_id: "n_new".into(),
                target_id: "n_old".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supersedes,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: Some("retire n_old".into()),
                meta_json: None,
                valid_from: 1_200,
                valid_until: None,
                created_at: 1_200,
            })
            .unwrap();

        let rep = vault
            .audit_epistemic_topology(EpistemicAuditRequest::default())
            .unwrap();

        let captured: HashMap<String, AuditNodeView> = rep
            .aji_traces
            .iter()
            .flat_map(|t| t.captured_nodes.iter())
            .map(|n| (n.node_id.clone(), n.clone()))
            .collect();

        // All 4 Bot / ProxySim spoofs are clamped to `model_only`, non-anchor, and captured!
        for id in [
            "bot_prov_role_meme",
            "bot_coauth_meme",
            "proxy_canon_block",
            "bot_prov_role_block",
        ] {
            let n = captured
                .get(id)
                .unwrap_or_else(|| panic!("spoofed node {id} escaped capture: {captured:?}"));
            assert_eq!(n.provenance, "model_only", "expected model_only for {id}");
            assert!(!n.is_anchor_root, "{id} must never be anchor root");
        }

        // Both HumanAcceptedAi spoofs are clamped to `coauthored`, non-anchor, and captured!
        for id in ["coauth_grounding_meme", "coauth_prov_role_block"] {
            let n = captured
                .get(id)
                .unwrap_or_else(|| panic!("coauth spoof {id} escaped capture: {captured:?}"));
            assert_eq!(n.provenance, "coauthored", "expected coauthored for {id}");
            assert!(!n.is_anchor_root, "{id} must never be anchor root");
        }

        // Genuine human-block-quoted Meme keeps anchored provenance & survives (NOT captured)!
        assert!(
            !captured.contains_key("meme_human_quoted"),
            "quote-grounded human meme must remain anchored and survive"
        );
    }

    #[test]
    fn regression_2_stage2_gauge_splice_zero_false_excisions_on_flat_graph_and_flat_component() {
        // Exact 7-node flat-graph gauge-splice counterexample:
        // - 4-node weak clique `a0..a3` (lexicographically BEFORE core `c0..c2`, all positive).
        // - 3-node Two-Eyed core `c0..c2` (triangle of human_traced positive edges).
        // - Single negative bridge `a0 --[contradicts]--> c0`.
        // The graph is 100% FLAT (balanced). Previously, independent `tree_g` rooted at `a0`
        // assigned `c0..c2 = -1`, splicing `core_g` (+1) created an artificial domain wall across
        // `(a0, c0)` that neither 1-flip nor 2-flip could escape, falsely excising `(a0, c0)`!
        let mut nodes = BTreeMap::new();
        for a in ["a0", "a1", "a2", "a3"] {
            nodes.insert(a.into(), EpistemicNode::new(a, a, "coauthored", false));
        }
        for c in ["c0", "c1", "c2"] {
            nodes.insert(c.into(), EpistemicNode::new(c, c, "human_traced", true));
        }

        let mut edges = Vec::new();
        let mut ec = 0usize;
        // 4-clique on a0..a3 (6 positive edges, weight 1.5 each).
        let weak = ["a0", "a1", "a2", "a3"];
        for i in 0..weak.len() {
            for j in (i + 1)..weak.len() {
                ec += 1;
                edges.push(EpistemicEdge::new(
                    format!("ew_{ec}"),
                    weak[i],
                    weak[j],
                    "supports",
                    "coauthored",
                ));
            }
        }
        // Two-Eyed triangle on c0..c2.
        for (u, v) in [("c0", "c1"), ("c1", "c2"), ("c2", "c0")] {
            ec += 1;
            edges.push(EpistemicEdge::new(
                format!("ec_{ec}"),
                u,
                v,
                "stet:entails",
                "human_traced",
            ));
        }
        // Single negative bridge `a0 --[contradicts]--> c0`.
        edges.push(EpistemicEdge::new(
            "e_bridge_neg",
            "a0",
            "c0",
            "contradicts",
            "coauthored",
        ));

        // 1. Pure 7-node flat graph: must trigger flat path with 0 excised edges.
        let k_flat = WeiqiGaugeKernel::new(nodes.clone(), edges.clone());
        let out_flat = k_flat.run();
        assert!(out_flat.spec_before.is_flat);
        assert_eq!(out_flat.spec_before.max_lambda0, 0.0);
        assert_eq!(out_flat.two_eyed_core.len(), 3);
        assert!(
            out_flat.excised_eids.is_empty(),
            "flat 7-node graph must have 0 excised edges, got {:?}",
            out_flat.excised_eids
        );
        assert!(out_flat.scope_splits.is_empty());
        assert!(out_flat.ko_ties.is_empty());
        for e in k_flat.edges.values() {
            let pol = k_flat.edge_polarity(e).unwrap();
            assert_eq!(
                out_flat.spins[&e.u] * pol * out_flat.spins[&e.v],
                1,
                "edge {} must be flat in gauge",
                e.edge_id
            );
        }

        // 2. Add a disconnected frustrated 3-cycle `f0-f1-f2` so `!spec_before.is_flat` and
        //    Stage 2 (`core_anchored_spanning_gauge`) runs directly: STILL 0 false excisions on
        //    the 7-node flat component!
        for f in ["f0", "f1", "f2"] {
            nodes.insert(f.into(), EpistemicNode::new(f, f, "model_only", false));
        }
        edges.push(EpistemicEdge::new(
            "ef_1",
            "f0",
            "f1",
            "supports",
            "model_only",
        ));
        edges.push(EpistemicEdge::new(
            "ef_2",
            "f1",
            "f2",
            "supports",
            "model_only",
        ));
        edges.push(EpistemicEdge::new(
            "ef_neg",
            "f2",
            "f0",
            "contradicts",
            "model_only",
        ));

        // Also add a second Two-Eyed core `d0..d2` connected to `c1` via a single clean negative
        // coauthored bridge `e_core_bridge_neg` -> must NOT be falsely excised either!
        for d in ["d0", "d1", "d2"] {
            nodes.insert(d.into(), EpistemicNode::new(d, d, "human_traced", true));
        }
        for (idx, (u, v)) in [("d0", "d1"), ("d1", "d2"), ("d2", "d0")]
            .into_iter()
            .enumerate()
        {
            edges.push(EpistemicEdge::new(
                format!("ed_{idx}"),
                u,
                v,
                "stet:entails",
                "human_traced",
            ));
        }
        edges.push(EpistemicEdge::new(
            "e_core_bridge_neg",
            "c1",
            "d0",
            "contradicts",
            "coauthored",
        ));

        let k_mixed = WeiqiGaugeKernel::new(nodes, edges);
        let out_mixed = k_mixed.run();
        assert!(!out_mixed.spec_before.is_flat);
        assert!(out_mixed.spec_after.is_flat);
        assert_eq!(out_mixed.excised_eids.len(), 1);
        assert!(
            out_mixed.excised_eids[0].starts_with("ef_"),
            "only the frustrated component should have an excision, got {:?}",
            out_mixed.excised_eids
        );
        assert!(!out_mixed.excised_eids.contains(&"e_bridge_neg".to_owned()));
        assert!(!out_mixed
            .excised_eids
            .contains(&"e_core_bridge_neg".to_owned()));
    }

    #[test]
    fn regression_3_two_eyed_core_matches_global_menger_on_4_cycle_diamond_counterexample() {
        // Exact 4-cycle diamond counterexample:
        // A = {a1, a2, a3}, C1 = a1 - x - a2 - y - a1, a3 isolated.
        // Previously, per-component decomposition saw `|comp_anchors| == 2` (`{a1, a2}`), which
        // triggered `single_target = true` inside `vertex_disjoint_anchor_paths` and falsely
        // returned `{a1, a2}` while global Menger returned `{}`!
        let mut nodes = BTreeMap::new();
        for a in ["a1", "a2", "a3"] {
            nodes.insert(a.into(), EpistemicNode::new(a, a, "human_traced", true));
        }
        for mid in ["x", "y"] {
            nodes.insert(
                mid.into(),
                EpistemicNode::new(mid, mid, "human_traced", false),
            );
        }
        let edges = vec![
            EpistemicEdge::new("e1", "a1", "x", "supports", "human_traced"),
            EpistemicEdge::new("e2", "x", "a2", "supports", "human_traced"),
            EpistemicEdge::new("e3", "a2", "y", "supports", "human_traced"),
            EpistemicEdge::new("e4", "y", "a1", "supports", "human_traced"),
        ];

        let kernel = WeiqiGaugeKernel::new(nodes, edges);
        let all_n: BTreeSet<String> = kernel.nodes.keys().cloned().collect();
        let all_e: BTreeSet<String> = kernel.edges.keys().cloned().collect();
        let anchors: BTreeSet<String> = ["a1", "a2", "a3"].into_iter().map(str::to_owned).collect();

        // Direct global Menger reference (`allow_single_target = false`).
        let global_two_eyed: BTreeSet<String> = anchors
            .iter()
            .filter(|u| {
                kernel.vertex_disjoint_anchor_paths_inner(u, &all_n, &all_e, &anchors, 2, false)
                    >= 2
            })
            .cloned()
            .collect();
        let accel_two_eyed = kernel.compute_two_eyed_core(&all_n, &all_e);

        assert!(
            global_two_eyed.is_empty(),
            "global Menger must return empty set on 2-anchor diamond"
        );
        assert_eq!(
            accel_two_eyed, global_two_eyed,
            "accelerated compute_two_eyed_core must be bit-identical to global Menger"
        );

        // Public backward-compatible `vertex_disjoint_anchor_paths` still supports single-target
        // Credo mode (`allow_single_target = true`) when called directly with 1 target anchor.
        let c1_n: BTreeSet<String> = ["a1", "a2", "x", "y"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let c1_anchors: BTreeSet<String> = ["a1", "a2"].into_iter().map(str::to_owned).collect();
        assert_eq!(
            kernel.vertex_disjoint_anchor_paths("a1", &c1_n, &all_e, &c1_anchors, 2),
            2
        );
        // Even with ONLY 2 anchors total in the graph, `compute_two_eyed_core` returns `{}`.
        assert!(kernel.compute_two_eyed_core(&c1_n, &all_e).is_empty());

        // Connecting `a3` to both `x` and `y` gives all 3 anchors >= 2 vertex-disjoint paths to
        // distinct other anchors -> BOTH global and accelerated return `{a1, a2, a3}`.
        let mut edges_3 = kernel.edges.values().cloned().collect::<Vec<_>>();
        edges_3.push(EpistemicEdge::new(
            "e5",
            "a3",
            "x",
            "supports",
            "human_traced",
        ));
        edges_3.push(EpistemicEdge::new(
            "e6",
            "a3",
            "y",
            "supports",
            "human_traced",
        ));
        let k3 = WeiqiGaugeKernel::new(kernel.nodes.clone(), edges_3);
        let all_e3: BTreeSet<String> = k3.edges.keys().cloned().collect();
        let global_3: BTreeSet<String> = anchors
            .iter()
            .filter(|u| {
                k3.vertex_disjoint_anchor_paths_inner(u, &all_n, &all_e3, &anchors, 2, false) >= 2
            })
            .cloned()
            .collect();
        let accel_3 = k3.compute_two_eyed_core(&all_n, &all_e3);
        assert_eq!(global_3, anchors);
        assert_eq!(accel_3, global_3);
    }

    #[test]
    fn regression_4_capture_and_clear_does_not_capture_negative_objectors_touching_retired_wall() {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "n_new".into(),
            EpistemicNode::new("n_new", "Updated principle", "human_traced", true),
        );
        nodes.insert(
            "n_old".into(),
            EpistemicNode::new("n_old", "Refuted premise", "human_traced", true),
        );
        nodes.insert(
            "obj_contradicts".into(),
            EpistemicNode::new(
                "obj_contradicts",
                "Winning objection 1",
                "coauthored",
                false,
            ),
        );
        nodes.insert(
            "obj_objection".into(),
            EpistemicNode::new("obj_objection", "Winning objection 2", "model_only", false),
        );
        nodes.insert(
            "obj_rev".into(),
            EpistemicNode::new("obj_rev", "Reverse refutation target", "model_only", false),
        );
        nodes.insert(
            "z_dep".into(),
            EpistemicNode::new("z_dep", "Positive dependent zombie", "coauthored", false),
        );

        let edges = vec![
            EpistemicEdge::new("e_sup", "n_new", "n_old", "supersedes", "canon"),
            EpistemicEdge::new(
                "e_obj1",
                "obj_contradicts",
                "n_old",
                "contradicts",
                "coauthored",
            ),
            EpistemicEdge::new(
                "e_obj2",
                "obj_objection",
                "n_old",
                "stet:objection_to",
                "model_only",
            ),
            EpistemicEdge::new("e_obj3", "n_old", "obj_rev", "stet:refutes", "model_only"),
            EpistemicEdge::new("e_zomb", "n_old", "z_dep", "stet:entails", "coauthored"),
        ];

        let kernel = WeiqiGaugeKernel::new(nodes, edges);
        let out = kernel.run();

        assert_eq!(out.retired_walls, BTreeSet::from(["n_old".to_owned()]));
        assert_eq!(out.zombies_captured, BTreeSet::from(["z_dep".to_owned()]));
        for survivor in ["obj_contradicts", "obj_objection", "obj_rev"] {
            assert!(
                !out.zombies_captured.contains(survivor),
                "negative objector {survivor} must NEVER be falsely captured as a zombie"
            );
            assert!(
                out.live_canon.contains(survivor),
                "negative objector {survivor} must remain in live_canon"
            );
        }
    }

    #[test]
    fn regression_5_readonly_wal_snapshot_transaction_succeeds_on_chmod_0444_vault() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("readonly_0444.db");
        let key = Key::from_bytes([0x71; 32]);
        let vault =
            Vault::open_with_entropy(&db_path, key.clone(), RootEntropy::from_bytes([0x72; 32]))
                .unwrap();
        let root = vault.root_actor().unwrap().pubkey;
        let bot = vault
            .ensure_derived_actor(AuthorRole::Bot, "stet:ro-tester")
            .unwrap()
            .pubkey;

        for (id, author) in [("c0", &root), ("c1", &root), ("c2", &root), ("n_bad", &bot)] {
            vault
                .insert_node(NewNode {
                    id: id.into(),
                    kind: NodeKind::Meme,
                    author_pubkey: author.clone(),
                    parent_id: None,
                    span: None,
                    content: format!("proposition {id}"),
                    visibility: Visibility::Public,
                    publish_after: None,
                    heads: vec![],
                    meta_json: None,
                    created_at: 1_000,
                })
                .unwrap();
        }
        for (idx, (u, v, ty, author, status)) in [
            ("c0", "c1", ArrowType::Supports, &root, ArrowStatus::Canon),
            ("c1", "c2", ArrowType::Supports, &root, ArrowStatus::Canon),
            ("c2", "c0", ArrowType::Supports, &root, ArrowStatus::Canon),
            (
                "c0",
                "n_bad",
                ArrowType::Supports,
                &bot,
                ArrowStatus::Proposed,
            ),
            (
                "n_bad",
                "c1",
                ArrowType::Contradicts,
                &bot,
                ArrowStatus::Proposed,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            vault
                .insert_arrow(NewArrow {
                    id: format!("a_{idx}"),
                    source_id: u.into(),
                    target_id: v.into(),
                    role: ArrowRole::Associative,
                    arrow_type: ty,
                    author_pubkey: author.clone(),
                    status,
                    rationale: None,
                    meta_json: None,
                    valid_from: 1_000,
                    valid_until: None,
                    created_at: 1_000,
                })
                .unwrap();
        }

        let live_rep = vault
            .audit_epistemic_topology(EpistemicAuditRequest::default())
            .unwrap();
        vault.close().unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o444)).unwrap();
        }

        let ro_rep = Vault::audit_epistemic_topology_readonly_file(
            &db_path,
            &key,
            EpistemicAuditRequest::default(),
        )
        .expect("BEGIN DEFERRED read-only WAL snapshot must succeed on chmod 0444 file");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o644));
        }

        assert!(ro_rep.read_only);
        assert_eq!(ro_rep.summary, live_rep.summary);
        assert_eq!(ro_rep.summary.two_eyed_core_count, 3);
        assert!(!ro_rep.summary.spec_before.is_flat);
        assert!(ro_rep.summary.spec_after.is_flat);
    }

    #[test]
    fn regression_6_multi_supersedes_and_local_ko_threat_selection() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("multi_sup_ko.db");
        let key = Key::from_bytes([0x81; 32]);
        let vault =
            Vault::open_with_entropy(&db_path, key.clone(), RootEntropy::from_bytes([0x82; 32]))
                .unwrap();
        let root = vault.root_actor().unwrap().pubkey;
        let bot = vault
            .ensure_derived_actor(AuthorRole::Bot, "stet:multi-sup-bot")
            .unwrap()
            .pubkey;

        // --- Part A: Multi-`supersedes` (`t=1200` and `t=1500` with outgoing `valid_from=1300`) ---
        for (id, author) in [
            ("n_old", &root),
            ("n_new_1", &root),
            ("n_new_2", &root),
            ("z_early", &bot),
            ("z_mid", &bot),
            ("z_pre_exp", &bot),
        ] {
            vault
                .insert_node(NewNode {
                    id: id.into(),
                    kind: NodeKind::Meme,
                    author_pubkey: author.clone(),
                    parent_id: None,
                    span: None,
                    content: format!("node {id}"),
                    visibility: Visibility::Public,
                    publish_after: None,
                    heads: vec![],
                    meta_json: None,
                    created_at: 900,
                })
                .unwrap();
        }
        // Outgoing edge before first supersedes (`valid_from = 1000`).
        vault
            .insert_arrow(NewArrow {
                id: "e_early".into(),
                source_id: "n_old".into(),
                target_id: "z_early".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: None,
                meta_json: None,
                valid_from: 1_000,
                valid_until: None,
                created_at: 1_000,
            })
            .unwrap();
        // Pre-expired edge (`valid_until = 1100 < 1200`) must NOT resurrect.
        vault
            .insert_arrow(NewArrow {
                id: "e_pre".into(),
                source_id: "n_old".into(),
                target_id: "z_pre_exp".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: None,
                meta_json: None,
                valid_from: 1_000,
                valid_until: Some(1_100),
                created_at: 1_000,
            })
            .unwrap();
        // First supersedes at `t = 1200`.
        vault
            .insert_arrow(NewArrow {
                id: "e_sup_1".into(),
                source_id: "n_new_1".into(),
                target_id: "n_old".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supersedes,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: Some("first supersession".into()),
                meta_json: None,
                valid_from: 1_200,
                valid_until: None,
                created_at: 1_200,
            })
            .unwrap();
        // Outgoing edge created BETWEEN the two supersessions (`valid_from = 1300`).
        vault
            .insert_arrow(NewArrow {
                id: "e_mid".into(),
                source_id: "n_old".into(),
                target_id: "z_mid".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                author_pubkey: bot.clone(),
                status: ArrowStatus::Proposed,
                rationale: None,
                meta_json: None,
                valid_from: 1_300,
                valid_until: None,
                created_at: 1_300,
            })
            .unwrap();
        // Second supersedes at `t = 1500` stamps `valid_until = 1500` on `e_mid`.
        vault
            .insert_arrow(NewArrow {
                id: "e_sup_2".into(),
                source_id: "n_new_2".into(),
                target_id: "n_old".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supersedes,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: Some("second supersession".into()),
                meta_json: None,
                valid_from: 1_500,
                valid_until: None,
                created_at: 1_500,
            })
            .unwrap();

        let rep_a = vault
            .audit_epistemic_topology(EpistemicAuditRequest::default())
            .unwrap();
        let captured_a: BTreeSet<String> = rep_a
            .aji_traces
            .iter()
            .flat_map(|t| t.captured_nodes.iter().map(|n| n.node_id.clone()))
            .collect();
        assert!(captured_a.contains("z_early"));
        assert!(
            captured_a.contains("z_mid"),
            "second supersedes at t=1500 must still capture outgoing z_mid (valid_from=1300): {captured_a:?}"
        );
        assert!(!captured_a.contains("z_pre_exp"));

        // --- Part B: Local Ko-Threat Selection (strict min BFS hop + degree/label/id tie-break) ---
        let dir_b = tempfile::tempdir().unwrap();
        let vault_b = Vault::open_with_entropy(
            dir_b.path().join("ko_local.db"),
            Key::from_bytes([0x83; 32]),
            RootEntropy::from_bytes([0x84; 32]),
        )
        .unwrap();
        let root_b = vault_b.root_actor().unwrap().pubkey;
        let bot_b = vault_b
            .ensure_derived_actor(AuthorRole::Bot, "stet:ko-bot")
            .unwrap()
            .pubkey;

        // Build a tied node `m_tie` between `a_left` and `a_right` (equal weight +1 and -1),
        // with TWO local unlinked anchors at BFS distance 2:
        //   - `000_local_hub` (label "Hub", higher degree via extra leaf `a_leaf`, SMALL hex ID)
        //   - `fff_local_low` (label "Zeta", lower degree, LARGE hex ID — old MAX-SHA256 trap!)
        // AND a Two-Eyed core `c0-c1-c2` at BFS distance 3 (via `000_local_hub -- c0`), which
        // the old `d <= 3` heuristic wrongly jumped over the distance-2 local anchors to pick!
        for (id, label, author) in [
            ("a_left", "Left anchor", &root_b),
            ("a_right", "Right anchor", &root_b),
            ("m_tie", "Tied claim", &bot_b),
            ("000_local_hub", "Hub local anchor", &root_b),
            ("fff_local_low", "Zeta local anchor", &root_b),
            ("a_leaf", "Extra leaf anchor", &root_b),
            ("c0", "Far core zero", &root_b),
            ("c1", "Far core one", &root_b),
            ("c2", "Far core two", &root_b),
        ] {
            vault_b
                .insert_node(NewNode {
                    id: id.into(),
                    kind: NodeKind::Meme,
                    author_pubkey: author.clone(),
                    parent_id: None,
                    span: None,
                    content: label.into(),
                    visibility: Visibility::Public,
                    publish_after: None,
                    heads: vec![],
                    meta_json: None,
                    created_at: 1_000,
                })
                .unwrap();
        }

        for (idx, (u, v, ty, author, status)) in [
            // Positive canon edge `a_left -- a_right` makes `a_left - m_tie - a_right` frustrated,
            // with `m_tie` tied between `a_left` (+1, proposed) and `a_right` (-1, proposed).
            (
                "a_left",
                "a_right",
                ArrowType::Supports,
                &root_b,
                ArrowStatus::Canon,
            ),
            (
                "a_left",
                "m_tie",
                ArrowType::Supports,
                &bot_b,
                ArrowStatus::Proposed,
            ),
            (
                "m_tie",
                "a_right",
                ArrowType::Contradicts,
                &bot_b,
                ArrowStatus::Proposed,
            ),
            // Distance-2 unlinked non-core anchors from `m_tie` (proposed bridges so only
            // `c0-c1-c2` forms the Two-Eyed core at distance 3):
            (
                "a_left",
                "000_local_hub",
                ArrowType::Supports,
                &bot_b,
                ArrowStatus::Proposed,
            ),
            (
                "a_right",
                "fff_local_low",
                ArrowType::Supports,
                &bot_b,
                ArrowStatus::Proposed,
            ),
            // Give `000_local_hub` strictly higher degree than `fff_local_low`.
            (
                "000_local_hub",
                "a_leaf",
                ArrowType::Supports,
                &bot_b,
                ArrowStatus::Proposed,
            ),
            // Distance-3 Two-Eyed core `c0-c1-c2` reachable from `000_local_hub`.
            (
                "000_local_hub",
                "c0",
                ArrowType::Supports,
                &bot_b,
                ArrowStatus::Proposed,
            ),
            ("c0", "c1", ArrowType::Supports, &root_b, ArrowStatus::Canon),
            ("c1", "c2", ArrowType::Supports, &root_b, ArrowStatus::Canon),
            ("c2", "c0", ArrowType::Supports, &root_b, ArrowStatus::Canon),
        ]
        .into_iter()
        .enumerate()
        {
            vault_b
                .insert_arrow(NewArrow {
                    id: format!("k_{idx}"),
                    source_id: u.into(),
                    target_id: v.into(),
                    role: ArrowRole::Associative,
                    arrow_type: ty,
                    author_pubkey: author.clone(),
                    status,
                    rationale: None,
                    meta_json: None,
                    valid_from: 1_000,
                    valid_until: None,
                    created_at: 1_000,
                })
                .unwrap();
        }

        let rep_b = vault_b
            .audit_epistemic_topology(EpistemicAuditRequest::default())
            .unwrap();
        assert_eq!(rep_b.summary.two_eyed_core_count, 3);
        let suggestion = rep_b
            .ko_threat_suggestions
            .iter()
            .find(|s| s.node.node_id == "m_tie")
            .expect("expected ko_threat suggestion for m_tie");
        assert_eq!(
            suggestion.anchor.node_id, "000_local_hub",
            "must select strictly nearest (d=2) highest-degree local anchor, never jumping to d=3 core or MAX hex ID"
        );

        // When a Two-Eyed core anchor (`c1`) reaches the EXACT SAME `min_d = 2`, prefer the core
        // anchor over non-core distance-2 anchors without ever jumping over closer anchors.
        vault_b
            .insert_arrow(NewArrow {
                id: "k_same_d_core".into(),
                source_id: "a_right".into(),
                target_id: "c1".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                author_pubkey: bot_b.clone(),
                status: ArrowStatus::Proposed,
                rationale: None,
                meta_json: None,
                valid_from: 1_010,
                valid_until: None,
                created_at: 1_010,
            })
            .unwrap();
        let rep_b2 = vault_b
            .audit_epistemic_topology(EpistemicAuditRequest::default())
            .unwrap();
        let suggestion2 = rep_b2
            .ko_threat_suggestions
            .iter()
            .find(|s| s.node.node_id == "m_tie")
            .expect("expected ko_threat suggestion for m_tie after adding same-min-d core");
        assert_eq!(
            suggestion2.anchor.node_id, "c1",
            "at equal minimum BFS hop distance, Two-Eyed core anchor must be preferred"
        );
    }
}
