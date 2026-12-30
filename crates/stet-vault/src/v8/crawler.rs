//! Pluggable Markov Crawler Engine ("The Subconscious Drone"), Hasse-Diagram Memosome
//! Decomposition, TAD-Bounded Receptive-Field Patch Builder, and Stacked Peer-Memome Crossing Over.
//!
//! Five regulatory species share one reusable epigenetically-gated Markov walker:
//! - `pioneer`  — FoxA1 / SWI-SNF chromatin remodeler opening 0-degree dark-matter heterochromatin
//! - `logician` — Mismatch-repair & poised-tension inspector (single-TAD `spar` extrusion + optional `audit` LLM)
//! - `chiasma`  — Cohesin/Mediator E–P looper performing BOTH intra-memome crossover (between
//!   disconnected memosomes) AND stacked inter-memome crossover against verified
//!   `peer_slice_records` ("automated social media via proximity in space")
//! - `repair`   — Zero-LLM base-excision / piRNA silencer auto-insulating filename `#meme`s &
//!   super-hubs and flagging duplicate captures / anomalies
//! - `eraser`   — Zero-LLM HDAC/KDM homeostatic maintenance + PMI/Relational CRM `motif` assembly
//!
//! Strict safety invariants:
//! - Nodes stay immutable; crawlers never mutate human `canon` arrows or `TASTE`.
//! - Fail-closed against `vault_only` / `off_the_record` (both in graph walks and before LLM calls).
//! - Anti-echo-loop: crawlers ignore `is_crawler_finding` `trace_gloss` nodes in walks, never
//!   self-`promote`, and leave mandatory exponential `refractory` marks on visited loci.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::field::ppr::{ppr_with_stance, EdgeStance, NodeStance, PprOptions, SignedPprEdge};
use crate::store::StoreError;

use super::autowire::stem_word;
use super::embedding::{cosine_similarity, hash_embedding_384, vector_from_blob, EMBEDDING_DIM};
use super::memome::{
    emit_crawler_finding_with_cap_in_tx, excerpt_clean, flag_decay_factor, is_crawler_anchor_type,
    resolve_binding_profiles_in_conn, set_memome_flag_in_tx, species_unread_inbox_count_in_conn,
    EmitCrawlerFindingRequest, FindingKind, FlagMarkKind, FlagPolarity, FlagSource, MemomeFlag,
    ResolvedBindingProfile, SetMemomeFlagRequest, SuggestedEdge, MAX_UNREAD_PER_SPECIES,
};
use super::model::{ArrowRole, ArrowStatus, ArrowType, NodeKind};
use super::protocol::promote_recurring_motifs_in_tx;
use super::retrieval::{CompactArrowMeta, TopologySnapshot, READABLE_PREDICATE};
use super::routing::{
    call_chat_completion, is_opaque_filename_meme, load_model_routing_in_conn, HttpChatEndpoint,
};
use super::{now_ms, schema, Vault};

const ONE_HOUR_MS: i64 = 60 * 60 * 1_000;
const TWELVE_HOURS_MS: i64 = 12 * 60 * 60 * 1_000;
const SEVENTY_TWO_HOURS_MS: i64 = 72 * 60 * 60 * 1_000;
const FOURTEEN_DAYS_MS: i64 = 14 * 24 * 60 * 60 * 1_000;
const SEVEN_DAYS_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

/// The five canonical regulatory crawler species.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrawlerSpecies {
    Pioneer,
    Logician,
    Chiasma,
    Repair,
    Eraser,
}

impl CrawlerSpecies {
    pub const ALL: [CrawlerSpecies; 5] = [
        Self::Repair,
        Self::Eraser,
        Self::Pioneer,
        Self::Logician,
        Self::Chiasma,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pioneer => "pioneer",
            Self::Logician => "logician",
            Self::Chiasma => "chiasma",
            Self::Repair => "repair",
            Self::Eraser => "eraser",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pioneer" | "archaeologist" => Some(Self::Pioneer),
            "logician" | "inquisitor" => Some(Self::Logician),
            "chiasma" | "dreamer" | "crossover" => Some(Self::Chiasma),
            "repair" | "janitor" => Some(Self::Repair),
            "eraser" | "homeostasis" => Some(Self::Eraser),
            _ => None,
        }
    }
}

/// Efficiency-bounded working window for one crawler binding event.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PatchBudget {
    /// Approximate token ceiling (estimated at `chars / 4`).
    pub max_tokens: usize,
    /// Hard node ceiling inside one receptive patch.
    pub max_nodes: usize,
    /// Fraction of `max_tokens` reserved for long-range Enhancer–Promoter / cross-TAD loops.
    pub ep_loop_ratio: f64,
    /// Minimum marginal utility floor so small crisp TADs aren't padded with noise.
    pub min_marginal_score: f64,
}

impl PatchBudget {
    pub fn default_for(species: CrawlerSpecies) -> Self {
        match species {
            CrawlerSpecies::Pioneer => Self {
                max_tokens: 4_000,
                max_nodes: 24,
                ep_loop_ratio: 0.75,
                min_marginal_score: 0.01,
            },
            CrawlerSpecies::Logician => Self {
                max_tokens: 6_000,
                max_nodes: 32,
                ep_loop_ratio: 0.20,
                min_marginal_score: 0.015,
            },
            CrawlerSpecies::Chiasma => Self {
                max_tokens: 6_000,
                max_nodes: 32,
                ep_loop_ratio: 0.50,
                min_marginal_score: 0.015,
            },
            CrawlerSpecies::Repair => Self {
                max_tokens: 2_000,
                max_nodes: 16,
                ep_loop_ratio: 0.25,
                min_marginal_score: 0.01,
            },
            CrawlerSpecies::Eraser => Self {
                max_tokens: 0,
                max_nodes: 0,
                ep_loop_ratio: 0.0,
                min_marginal_score: 0.0,
            },
        }
    }
}

/// One node packed inside a crawler's TAD-bounded receptive-field patch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PatchNode {
    pub node_id: String,
    pub kind: NodeKind,
    pub excerpt: String,
    pub created_at: i64,
    pub stance: String,
    pub score: f64,
    pub is_ep_loop: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// Assembled TAD + Enhancer–Promoter receptive field held in view by a bound crawler.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReceptivePatch {
    pub species: CrawlerSpecies,
    pub anchor_ids: Vec<String>,
    pub core_ids: Vec<String>,
    pub tad_nodes: Vec<PatchNode>,
    pub ep_loop_nodes: Vec<PatchNode>,
    pub boundary_insulators: Vec<String>,
    pub open_inbox_ids: Vec<String>,
    pub evidence_hash: String,
    pub est_tokens: usize,
}

/// Multiplicative Hill AND-gate separating fast zero-LLM graph scanning from finding emission /
/// LLM synthesis (Pol II Pause-Release).
#[derive(Clone, Debug)]
pub struct PauseReleaseGate {
    /// Each entry is `(signal_value, half_max_K, hill_n)`.
    pub factors: Vec<(f64, f64, f64)>,
    pub threshold: f64,
}

impl PauseReleaseGate {
    pub fn score(&self) -> f64 {
        if self.factors.is_empty() {
            return 0.0;
        }
        self.factors.iter().fold(1.0_f64, |acc, &(x, k, n)| {
            if !(x.is_finite() && x > 0.0 && k > 0.0 && n > 0.0) {
                return 0.0;
            }
            let xn = x.powf(n);
            acc * (xn / (k.powf(n) + xn))
        })
    }

    pub fn released(&self) -> bool {
        !self.factors.is_empty() && self.score() >= self.threshold
    }
}

// ---- Hasse-Diagram Memosome Decomposition --------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemosomeNodeView {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub depth_layer: usize,
    pub in_degree: usize,
    pub out_degree: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HasseEdgeView {
    pub source_id: String,
    pub target_id: String,
    pub relation: String,
}

/// One connected component ("memosome" / chromosome-like strand) of a person's memome, with its
/// partial-order Hasse transitive reduction over `#meme` + `motif` nodes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemosomeStrand {
    pub strand_id: String,
    pub size: usize,
    pub depth: usize,
    pub axiomatic_roots: Vec<String>,
    pub frontier_leaves: Vec<String>,
    pub hasse_edges: Vec<HasseEdgeView>,
    pub redundant_edge_count: usize,
    pub nodes: Vec<MemosomeNodeView>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemomeStrandsRequest {
    /// Inspect `"solo"` (default) or an imported verified peer slice ID.
    #[serde(default)]
    pub slice_id: Option<String>,
    /// Include singleton isolated `#meme` nodes as size-1 memosomes (default `false`).
    #[serde(default)]
    pub include_singletons: bool,
    #[serde(default)]
    pub limit_strands: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemomeStrandsReport {
    pub slice_id: String,
    pub unified: bool,
    pub total_meme_and_motif_nodes: usize,
    pub singleton_count: usize,
    pub strand_count: usize,
    pub strands: Vec<MemosomeStrand>,
}

// ---- Crawler Execution Request & Report ----------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CrawlRequest {
    /// Target species (`"pioneer"`, `"logician"`, `"chiasma"`, `"repair"`, `"eraser"`, or `"all"`).
    #[serde(default)]
    pub species: Option<String>,
    /// Number of Markov binding/walk steps per species (default `8`, max `64`).
    #[serde(default)]
    pub steps: Option<usize>,
    /// Hard cap on newly emitted findings in this run (default `5`, max `25`).
    #[serde(default)]
    pub max_findings: Option<usize>,
    /// Optional explicit seed node/meme IDs to bias the walk start.
    #[serde(default)]
    pub seed_ids: Vec<String>,
    /// Optional override for patch token budget (estimated `chars / 4`).
    #[serde(default)]
    pub patch_max_tokens: Option<usize>,
    /// Optional override for patch node cap.
    #[serde(default)]
    pub patch_max_nodes: Option<usize>,
    /// Optional verified peer slice ID to stack against `solo` for inter-memome `chiasma` crossover.
    #[serde(default)]
    pub peer_slice_id: Option<String>,
    /// When `true` (default for `chiasma`), scan imported verified peer slices for crossover too.
    #[serde(default)]
    pub include_peers: Option<bool>,
    /// Allow calling configured `audit`/`compile` LLM endpoints (default `true`; falls back cleanly
    /// to deterministic heuristics if unset or if `use_llm = false`).
    #[serde(default)]
    pub use_llm: Option<bool>,
    /// Compute steps & findings without mutating SQLite.
    #[serde(default)]
    pub dry_run: bool,
    /// Optional deterministic RNG seed for reproducible walks in tests.
    #[serde(default)]
    pub rng_seed: Option<u64>,
    /// Opt-in override to continue walking and emitting up to `max_findings` even when this
    /// species' unread inbox has reached `MAX_UNREAD_PER_SPECIES` (25). Defaults to `false`.
    #[serde(default)]
    pub ignore_inbox_cap: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CrawlerFindingSummary {
    pub species: String,
    pub finding_kind: FindingKind,
    pub salience: f64,
    pub summary: String,
    pub anchor_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arrow_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_slice_id: Option<String>,
    pub emitted: bool,
    pub deduplicated: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpeciesCrawlReport {
    pub species: String,
    pub steps_executed: usize,
    pub patches_inspected: usize,
    pub visited_ids: Vec<String>,
    pub findings_emitted: usize,
    pub findings_deduplicated: usize,
    pub flags_planted: usize,
    pub flags_pruned: usize,
    pub motifs_promoted: usize,
    pub llm_calls: usize,
    #[serde(default)]
    pub paused_inbox_full: bool,
    #[serde(default)]
    pub inbox_unread: usize,
    pub findings: Vec<CrawlerFindingSummary>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CrawlReport {
    pub dry_run: bool,
    pub ran_at: i64,
    pub total_findings_emitted: usize,
    pub total_flags_planted: usize,
    pub species_reports: Vec<SpeciesCrawlReport>,
}

// ---- Deterministic XorShift64* PRNG (zero extra crate dependencies) ------------------------

struct Rng64(u64);

impl Rng64 {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) / ((1u64 << 53) as f64)
    }

    fn weighted_pick<'a, T>(&mut self, items: &'a [(T, f64)]) -> Option<&'a T> {
        let total: f64 = items
            .iter()
            .map(|(_, w)| if w.is_finite() && *w > 0.0 { *w } else { 0.0 })
            .sum();
        if !(total.is_finite() && total > 0.0) {
            return None;
        }
        let mut r = self.next_f64() * total;
        for (item, w) in items {
            let ww = if w.is_finite() && *w > 0.0 { *w } else { 0.0 };
            if ww <= 0.0 {
                continue;
            }
            if r <= ww {
                return Some(item);
            }
            r -= ww;
        }
        items.last().map(|(item, _)| item)
    }
}

// ---- Hasse-Diagram Reduction & Memosome Strands --------------------------------------------

fn is_partial_order_relation(rel: &str) -> bool {
    matches!(
        rel,
        "stet:entails"
            | "stet:premise_of"
            | "abstracts"
            | "member_of"
            | "supersedes"
            | "synthesizes"
    )
}

fn compute_strands_from_items(
    slice_id: &str,
    nodes_raw: &[(String, String, String)], // (id, kind, label)
    edges_raw: &[(String, String, String)], // (src, dst, rel)
    include_singletons: bool,
    limit_strands: usize,
) -> MemomeStrandsReport {
    let node_map: BTreeMap<&str, (&str, &str)> = nodes_raw
        .iter()
        .map(|(id, kind, lbl)| (id.as_str(), (kind.as_str(), lbl.as_str())))
        .collect();

    // Build undirected adjacency across all active conceptual edges between meme/motif nodes
    // to find connected components ("memosomes").
    let mut undir: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut po_edges: BTreeMap<(&str, &str), &str> = BTreeMap::new();
    for (src, dst, rel) in edges_raw {
        if src == dst
            || !node_map.contains_key(src.as_str())
            || !node_map.contains_key(dst.as_str())
        {
            continue;
        }
        undir.entry(src.as_str()).or_default().insert(dst.as_str());
        undir.entry(dst.as_str()).or_default().insert(src.as_str());
        if is_partial_order_relation(rel) {
            po_edges
                .entry((src.as_str(), dst.as_str()))
                .or_insert(rel.as_str());
        }
    }

    let mut visited: BTreeSet<&str> = BTreeSet::new();
    let mut components: Vec<Vec<&str>> = Vec::new();
    for (id, _, _) in nodes_raw {
        let s = id.as_str();
        if !visited.insert(s) {
            continue;
        }
        let mut comp = Vec::new();
        let mut q = VecDeque::new();
        q.push_back(s);
        while let Some(cur) = q.pop_front() {
            comp.push(cur);
            if let Some(nbrs) = undir.get(cur) {
                for &nxt in nbrs {
                    if visited.insert(nxt) {
                        q.push_back(nxt);
                    }
                }
            }
        }
        comp.sort();
        components.push(comp);
    }

    let singleton_count = components.iter().filter(|c| c.len() == 1).count();
    let mut strands: Vec<MemosomeStrand> = Vec::new();

    for comp in components {
        if comp.len() == 1 && !include_singletons {
            continue;
        }
        let comp_set: BTreeSet<&str> = comp.iter().copied().collect();
        // Directed partial-order adjacency inside this memosome (breaking any rare associative
        // cycle deterministically via lexical edge order so Hasse reduction stays well-defined).
        let mut dir_adj: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
        let mut active_dir: Vec<(&str, &str, &str)> = Vec::new();
        for (&(u, v), &rel) in &po_edges {
            if !comp_set.contains(u) || !comp_set.contains(v) {
                continue;
            }
            // Check whether `u` is already reachable from `v` (would create a cycle).
            let mut seen = BTreeSet::new();
            let mut q = VecDeque::new();
            q.push_back(v);
            seen.insert(v);
            let mut creates_cycle = false;
            while let Some(cur) = q.pop_front() {
                if cur == u {
                    creates_cycle = true;
                    break;
                }
                if let Some(nexts) = dir_adj.get(cur) {
                    for &(nxt, _) in nexts {
                        if seen.insert(nxt) {
                            q.push_back(nxt);
                        }
                    }
                }
            }
            if !creates_cycle {
                dir_adj.entry(u).or_default().push((v, rel));
                active_dir.push((u, v, rel));
            }
        }

        // Hasse transitive reduction: keep `(u, v)` iff `v` is NOT reachable from `u` via any
        // path of length >= 2.
        let mut hasse_edges: Vec<HasseEdgeView> = Vec::new();
        let mut redundant_edge_count = 0usize;
        let mut hasse_out: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut in_deg: BTreeMap<&str, usize> = comp.iter().map(|&id| (id, 0)).collect();
        let mut out_deg: BTreeMap<&str, usize> = comp.iter().map(|&id| (id, 0)).collect();

        for &(u, v, rel) in &active_dir {
            let mut reachable_via_other = false;
            if let Some(first_hops) = dir_adj.get(u) {
                let mut seen = BTreeSet::new();
                let mut q = VecDeque::new();
                for &(mid, _) in first_hops {
                    if mid != v && seen.insert(mid) {
                        q.push_back(mid);
                    }
                }
                while let Some(cur) = q.pop_front() {
                    if cur == v {
                        reachable_via_other = true;
                        break;
                    }
                    if let Some(nexts) = dir_adj.get(cur) {
                        for &(nxt, _) in nexts {
                            if seen.insert(nxt) {
                                q.push_back(nxt);
                            }
                        }
                    }
                }
            }
            if reachable_via_other {
                redundant_edge_count += 1;
            } else {
                hasse_edges.push(HasseEdgeView {
                    source_id: u.to_owned(),
                    target_id: v.to_owned(),
                    relation: rel.to_owned(),
                });
                hasse_out.entry(u).or_default().push(v);
                *out_deg.entry(u).or_insert(0) += 1;
                *in_deg.entry(v).or_insert(0) += 1;
            }
        }

        // Longest-path topological layer assignment (`depth_layer`).
        let mut layer: BTreeMap<&str, usize> = comp.iter().map(|&id| (id, 0)).collect();
        let mut rem_in = in_deg.clone();
        let mut q: VecDeque<&str> = rem_in
            .iter()
            .filter(|(_, &d)| d == 0)
            .map(|(&id, _)| id)
            .collect();
        while let Some(u) = q.pop_front() {
            let lu = layer[u];
            if let Some(nexts) = hasse_out.get(u) {
                for &v in nexts {
                    let entry = layer.entry(v).or_insert(0);
                    *entry = (*entry).max(lu + 1);
                    if let Some(d) = rem_in.get_mut(v) {
                        *d = d.saturating_sub(1);
                        if *d == 0 {
                            q.push_back(v);
                        }
                    }
                }
            }
        }

        let depth = layer.values().copied().max().unwrap_or(0);
        let axiomatic_roots: Vec<String> = comp
            .iter()
            .filter(|&&id| in_deg.get(id).copied().unwrap_or(0) == 0)
            .map(|&id| id.to_owned())
            .collect();
        let frontier_leaves: Vec<String> = comp
            .iter()
            .filter(|&&id| out_deg.get(id).copied().unwrap_or(0) == 0)
            .map(|&id| id.to_owned())
            .collect();
        let strand_hash = schema::sha256_hex(comp.join("|").as_bytes());
        let mut member_views: Vec<MemosomeNodeView> = comp
            .iter()
            .filter_map(|&id| {
                let &(kind, lbl) = node_map.get(id)?;
                Some(MemosomeNodeView {
                    id: id.to_owned(),
                    kind: kind.to_owned(),
                    label: excerpt_clean(lbl, 120),
                    depth_layer: layer.get(id).copied().unwrap_or(0),
                    in_degree: in_deg.get(id).copied().unwrap_or(0),
                    out_degree: out_deg.get(id).copied().unwrap_or(0),
                })
            })
            .collect();
        member_views.sort_by(|a, b| {
            a.depth_layer
                .cmp(&b.depth_layer)
                .then_with(|| a.label.cmp(&b.label))
        });

        strands.push(MemosomeStrand {
            strand_id: format!("memosome_{}", &strand_hash[..12]),
            size: comp.len(),
            depth,
            axiomatic_roots,
            frontier_leaves,
            hasse_edges,
            redundant_edge_count,
            nodes: member_views,
        });
    }

    strands.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| b.depth.cmp(&a.depth))
            .then_with(|| a.strand_id.cmp(&b.strand_id))
    });
    let total_strands = strands.len();
    let unified = total_strands == 1 && singleton_count == 0;
    strands.truncate(limit_strands);

    MemomeStrandsReport {
        slice_id: slice_id.to_owned(),
        unified,
        total_meme_and_motif_nodes: nodes_raw.len(),
        singleton_count,
        strand_count: total_strands,
        strands,
    }
}

type MemosomeTriple = (String, String, String);
type MemosomeInputs = (Vec<MemosomeTriple>, Vec<MemosomeTriple>);

fn load_solo_memosome_inputs(conn: &Connection) -> Result<MemosomeInputs, StoreError> {
    let nodes_raw: Vec<(String, String, String)> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT n.id, n.kind, n.content \
             FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.kind IN ('meme','motif') AND {READABLE_PREDICATE} \
             ORDER BY n.created_at, n.id"
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let edges_raw: Vec<(String, String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT a.source_id, a.target_id, a.type \
             FROM arrows a \
             WHERE a.status <> 'pruned' AND a.valid_until IS NULL \
               AND a.role IN ('associative','structural') \
               AND NOT EXISTS (SELECT 1 FROM v8_inbox_markers m WHERE m.arrow_id = a.id) \
             ORDER BY a.id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    Ok((nodes_raw, edges_raw))
}

#[derive(Clone, Debug)]
struct PeerMemomeGraph {
    slice_id: String,
    nodes: BTreeMap<String, (String, String)>, // id -> (kind, content)
    edges: Vec<(String, String, String)>,      // (src, dst, rel)
}

fn load_peer_slice_graphs_in_conn(
    conn: &Connection,
    specific_slice: Option<&str>,
) -> Result<Vec<PeerMemomeGraph>, StoreError> {
    let exists: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'peer_slice_records'",
        [],
        |r| r.get(0),
    )?;
    if exists == 0 {
        return Ok(Vec::new());
    }
    let slice_ids: Vec<String> = match specific_slice {
        Some(s) => vec![s.to_owned()],
        None => {
            let mut stmt =
                conn.prepare("SELECT DISTINCT slice_id FROM peer_slice_records ORDER BY slice_id")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        }
    };

    let mut out = Vec::new();
    for slice_id in slice_ids {
        let mut stmt = conn.prepare(
            "SELECT record_id, record_kind, jcs_json \
             FROM peer_slice_records WHERE slice_id = ?1 ORDER BY imported_at, record_id",
        )?;
        let rows = stmt
            .query_map(params![slice_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.is_empty() {
            continue;
        }
        let mut revoked_ids: BTreeSet<String> = BTreeSet::new();
        for (_, kind, raw) in &rows {
            if kind == "attestation" {
                if let Ok(v) = serde_json::from_str::<Value>(raw) {
                    if let (Some(tid), Some(st)) = (
                        v.get("target_id").and_then(Value::as_str),
                        v.get("standing").and_then(Value::as_str),
                    ) {
                        if matches!(st, "pruned" | "revoked") {
                            revoked_ids.insert(tid.to_owned());
                        } else if st == "canon" {
                            revoked_ids.remove(tid);
                        }
                    }
                }
            }
        }
        let mut nodes = BTreeMap::new();
        let mut edges = Vec::new();
        for (rid, kind, raw) in rows {
            if revoked_ids.contains(&rid) {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if kind == "node" {
                let nkind = v.get("kind").and_then(Value::as_str).unwrap_or("block");
                let content = v
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if !content.is_empty() {
                    nodes.insert(rid, (nkind.to_owned(), content.to_owned()));
                }
            } else if kind == "arrow" {
                if let (Some(src), Some(dst), Some(ty)) = (
                    v.get("source_id").and_then(Value::as_str),
                    v.get("target_id").and_then(Value::as_str),
                    v.get("type").and_then(Value::as_str),
                ) {
                    edges.push((src.to_owned(), dst.to_owned(), ty.to_owned()));
                }
            }
        }
        if !nodes.is_empty() {
            out.push(PeerMemomeGraph {
                slice_id,
                nodes,
                edges,
            });
        }
    }
    Ok(out)
}

// ---- TAD-Bounded Receptive-Field Patch Builder ---------------------------------------------

fn est_tokens(text: &str) -> usize {
    (text.chars().count() / 4).max(8)
}

use super::util::extract_node_session_id_str as extract_session_id_from_meta;

fn root_doc_id(snapshot: &TopologySnapshot, node_id: &str, now: i64) -> Option<String> {
    let meta = snapshot.readable_node_at(node_id, now)?;
    if !matches!(meta.kind, NodeKind::Block | NodeKind::Span) {
        return None;
    }
    let mut cur_id = meta.id.as_str();
    let mut visited = BTreeSet::new();
    visited.insert(cur_id);
    for _ in 0..8 {
        let Some(cur_meta) = snapshot.readable_node_at(cur_id, now) else {
            break;
        };
        let Some(ref pid) = cur_meta.parent_id else {
            return Some(cur_meta.id.clone());
        };
        if !visited.insert(pid.as_str()) {
            return Some(cur_meta.id.clone());
        }
        if snapshot.readable_node_at(pid, now).is_some() {
            cur_id = pid.as_str();
        } else {
            return Some(cur_meta.id.clone());
        }
    }
    Some(cur_id.to_owned())
}

fn load_node_vector_in_conn(
    conn: &Connection,
    node_id: &str,
    content_fallback: &str,
) -> [f32; EMBEDDING_DIM] {
    if let Ok(Some(blob)) = conn
        .query_row(
            "SELECT embedding FROM nodes_semantic_vec WHERE node_id = ?1",
            params![node_id],
            |r| r.get::<_, Vec<u8>>(0),
        )
        .optional()
    {
        if let Some(v) = vector_from_blob(&blob) {
            return v;
        }
    }
    if let Ok(Some(blob)) = conn
        .query_row(
            "SELECT embedding FROM nodes_vec WHERE node_id = ?1",
            params![node_id],
            |r| r.get::<_, Vec<u8>>(0),
        )
        .optional()
    {
        if let Some(v) = vector_from_blob(&blob) {
            return v;
        }
    }
    hash_embedding_384(content_fallback)
}

fn knn_distant_nodes_in_conn(
    conn: &Connection,
    query_vec: &[f32; EMBEDDING_DIM],
    use_semantic: bool,
    k: usize,
) -> Vec<(String, f64)> {
    let table = if use_semantic {
        "nodes_semantic_vec"
    } else {
        "nodes_vec"
    };
    let Ok(blob) = super::embedding::vector_blob(query_vec) else {
        return Vec::new();
    };
    let sql = format!(
        "SELECT node_id, embedding FROM {table} \
         WHERE embedding MATCH ?1 AND k = ?2 ORDER BY distance"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![blob, k as i64], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
    }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for row in rows.flatten() {
        if let Some(v) = vector_from_blob(&row.1) {
            let cos = cosine_similarity(query_vec, &v);
            if cos.is_finite() && cos > 0.0 {
                out.push((row.0, cos));
            }
        }
    }
    out
}

fn compute_evidence_hash(anchors: &[String], active_arrows: &[&CompactArrowMeta]) -> String {
    let anc_set: BTreeSet<&str> = anchors.iter().map(String::as_str).collect();
    let mut incident: Vec<&str> = active_arrows
        .iter()
        .filter(|a| {
            !is_crawler_anchor_type(&a.arrow_type)
                && (anc_set.contains(a.source_id.as_str())
                    || anc_set.contains(a.target_id.as_str()))
        })
        .map(|a| a.id.as_str())
        .collect();
    incident.sort();
    incident.dedup();
    schema::sha256_hex(
        format!(
            "stet.patch.ev.v1\0{}\0{}",
            anchors.join("|"),
            incident.join(",")
        )
        .as_bytes(),
    )
}

/// 4-Stage TAD-Bounded Receptive-Field Patch Builder:
/// 1. Promoter core (<= 20% budget): anchors + parent/adjacent structural + direct memes/motifs.
/// 2. Cohesin loop extrusion (~60%): local `ppr_with_stance` halted at explicit `insulator` walls
///    or implicit topological sweep-cut conductance minimum.
/// 3. Selective long-range E–P semantic loops (`nodes_semantic_vec` / `nodes_vec` KNN at graph
///    distance >= 3 or disconnected).
/// 4. MMR sublinear token packing `(1 - max_cos) / tok^0.6` preventing near-duplicate saturation.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_receptive_patch_in_conn(
    conn: &Connection,
    snapshot: &TopologySnapshot,
    species: CrawlerSpecies,
    anchor_ids: &[String],
    profiles: &BTreeMap<String, ResolvedBindingProfile>,
    active_arrows: &[&CompactArrowMeta],
    budget: PatchBudget,
    now: i64,
) -> Result<ReceptivePatch, StoreError> {
    let evidence_hash = compute_evidence_hash(anchor_ids, active_arrows);
    if budget.max_nodes == 0 || anchor_ids.is_empty() {
        return Ok(ReceptivePatch {
            species,
            anchor_ids: anchor_ids.to_vec(),
            core_ids: anchor_ids.to_vec(),
            tad_nodes: Vec::new(),
            ep_loop_nodes: Vec::new(),
            boundary_insulators: Vec::new(),
            open_inbox_ids: Vec::new(),
            evidence_hash,
            est_tokens: 0,
        });
    }

    // Build readable undirected adjacency + tag degree map for IDF & distance checks.
    let mut adj: HashMap<&str, Vec<(&str, &CompactArrowMeta)>> = HashMap::new();
    let mut meme_deg: HashMap<&str, usize> = HashMap::new();
    for a in active_arrows {
        if is_crawler_anchor_type(&a.arrow_type) {
            continue;
        }
        if snapshot.readable_node_at(&a.source_id, now).is_none()
            || snapshot.readable_node_at(&a.target_id, now).is_none()
        {
            continue;
        }
        if a.arrow_type == ArrowType::TaggedWith {
            *meme_deg.entry(a.target_id.as_str()).or_insert(0) += 1;
        }
        adj.entry(a.source_id.as_str())
            .or_default()
            .push((a.target_id.as_str(), *a));
        adj.entry(a.target_id.as_str())
            .or_default()
            .push((a.source_id.as_str(), *a));
    }

    // 3-hop BFS from anchors to compute local graph distance & detect explicit insulator walls.
    let mut graph_dist: HashMap<String, usize> = HashMap::new();
    let mut q = VecDeque::new();
    for a in anchor_ids {
        if snapshot.readable_node_at(a, now).is_some() {
            graph_dist.insert(a.clone(), 0);
            q.push_back(a.clone());
        }
    }
    let mut boundary_insulators: BTreeSet<String> = BTreeSet::new();
    while let Some(cur) = q.pop_front() {
        let d = graph_dist[&cur];
        if d >= 3 {
            continue;
        }
        let cur_insul = profiles.get(&cur).map(|p| p.insulator_pass).unwrap_or(1.0);
        if d > 0 && cur_insul <= 0.15 {
            boundary_insulators.insert(cur);
            continue;
        }
        if let Some(nbrs) = adj.get(cur.as_str()) {
            for &(nxt, arrow) in nbrs {
                let bind = profiles.get(nxt).map(|p| p.binding_mult).unwrap_or(1.0);
                if bind <= 0.0 {
                    continue;
                }
                let e_insul = profiles
                    .get(&arrow.id)
                    .map(|p| p.insulator_pass)
                    .unwrap_or(1.0);
                if e_insul <= 0.15 {
                    boundary_insulators.insert(arrow.id.clone());
                    continue;
                }
                if !graph_dist.contains_key(nxt) {
                    graph_dist.insert(nxt.to_owned(), d + 1);
                    q.push_back(nxt.to_owned());
                }
            }
        }
    }

    // Stage 1: Promoter core (anchors + parent_id + direct 1-hop memes/motifs).
    let mut core_set: BTreeSet<String> = anchor_ids.iter().cloned().collect();
    for a in anchor_ids {
        if let Some(meta) = snapshot.readable_node_at(a, now) {
            if let Some(pid) = &meta.parent_id {
                if snapshot.readable_node_at(pid, now).is_some()
                    && profiles.get(pid).map(|p| p.binding_mult).unwrap_or(1.0) > 0.0
                {
                    core_set.insert(pid.clone());
                }
            }
        }
        if let Some(nbrs) = adj.get(a.as_str()) {
            for &(nxt, arrow) in nbrs.iter().take(12) {
                if matches!(
                    arrow.arrow_type,
                    ArrowType::TaggedWith | ArrowType::MemberOf | ArrowType::Contains
                ) && profiles.get(nxt).map(|p| p.binding_mult).unwrap_or(1.0) > 0.0
                {
                    core_set.insert(nxt.to_owned());
                }
            }
        }
    }

    // Stage 2: Cohesin loop extrusion via local `ppr_with_stance` over the 3-hop induced subgraph.
    let mut ppr_edges: Vec<SignedPprEdge> = Vec::new();
    for a in active_arrows {
        if is_crawler_anchor_type(&a.arrow_type) {
            continue;
        }
        if !graph_dist.contains_key(&a.source_id) || !graph_dist.contains_key(&a.target_id) {
            continue;
        }
        let s_prof = profiles.get(&a.source_id).copied().unwrap_or_default();
        let t_prof = profiles.get(&a.target_id).copied().unwrap_or_default();
        if s_prof.binding_mult <= 0.0 || t_prof.binding_mult <= 0.0 {
            continue;
        }
        let e_insul = profiles.get(&a.id).map(|p| p.insulator_pass).unwrap_or(1.0);
        let insul = s_prof
            .insulator_pass
            .min(t_prof.insulator_pass)
            .min(e_insul);
        if insul <= 0.01 {
            continue;
        }
        let species_mult = match species {
            CrawlerSpecies::Logician => match a.arrow_type {
                ArrowType::Contradicts | ArrowType::Rejects => 3.0,
                ArrowType::Supersedes => 2.0,
                ArrowType::Namespaced(ref n)
                    if matches!(
                        n.as_str(),
                        "stet:entails" | "stet:premise_of" | "stet:objection_to"
                    ) =>
                {
                    2.2
                }
                _ => 1.0,
            },
            CrawlerSpecies::Chiasma => match a.arrow_type {
                ArrowType::Synthesizes | ArrowType::Abstracts | ArrowType::Aliases => 2.5,
                ArrowType::MemberOf => 2.0,
                ArrowType::Contains => 0.5,
                _ => 1.0,
            },
            _ => 1.0,
        };
        let idf = if a.arrow_type == ArrowType::TaggedWith {
            let deg = meme_deg.get(a.target_id.as_str()).copied().unwrap_or(1);
            1.0 / (std::f64::consts::E + deg as f64).ln()
        } else {
            1.0
        };
        let stance = match a.arrow_type {
            ArrowType::Contradicts | ArrowType::Rejects => EdgeStance::Contested,
            ArrowType::Supersedes => EdgeStance::Supersedes,
            _ => EdgeStance::Endorsing,
        };
        let w = (a.weight.max(0.1) * species_mult * idf * insul).max(1e-6);
        ppr_edges.push(SignedPprEdge {
            source: a.source_id.clone(),
            target: a.target_id.clone(),
            weight: w,
            stance,
        });
    }

    let ppr_res = ppr_with_stance(
        anchor_ids,
        &ppr_edges,
        &PprOptions {
            alpha: 0.85,
            tolerance: 1e-8,
            max_iterations: 60,
            min_mass: 0.005,
            limit: (budget.max_nodes * 2).clamp(16, 96),
        },
    )
    .ok();

    // Implicit topological TAD sweep-cut conductance check on sorted PPR nodes:
    let mut tad_candidates: Vec<(String, f64, NodeStance)> = Vec::new();
    if let Some(res) = ppr_res {
        let mut ranked: Vec<(String, f64, f64, NodeStance)> = res
            .items
            .into_iter()
            .filter_map(|e| {
                let meta = snapshot.readable_node_at(&e.id, now)?;
                if meta.is_crawler_finding || meta.is_l2_burst || meta.kind == NodeKind::ToolRun {
                    return None;
                }
                let deg = adj.get(e.id.as_str()).map(Vec::len).unwrap_or(1).max(1) as f64;
                Some((e.id, e.score, e.score / deg, e.stance))
            })
            .collect();
        ranked.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));

        let mut prefix: BTreeSet<String> = BTreeSet::new();
        let mut peak_phi = 0.0_f64;
        let mut min_phi = f64::INFINITY;
        let mut hit_tad_wall = false;
        let total_vol: usize = adj.values().map(Vec::len).sum::<usize>().max(1);

        for (id, score, _, stance) in ranked {
            if hit_tad_wall && !core_set.contains(&id) {
                break;
            }
            prefix.insert(id.clone());
            tad_candidates.push((id.clone(), score, stance));

            if prefix.len() >= 6 {
                let mut cut = 0usize;
                let mut vol = 0usize;
                for pid in &prefix {
                    if let Some(nbrs) = adj.get(pid.as_str()) {
                        vol += nbrs.len();
                        for &(n, _) in nbrs {
                            if !prefix.contains(n) {
                                cut += 1;
                            }
                        }
                    }
                }
                let denom = vol.min(total_vol.saturating_sub(vol)).max(1) as f64;
                let phi = cut as f64 / denom;
                if phi > peak_phi {
                    peak_phi = phi;
                }
                if phi < min_phi {
                    min_phi = phi;
                } else if peak_phi > 0.0 && min_phi < peak_phi * 0.75 && phi > min_phi * 1.15 {
                    // Natural topological TAD boundary crossed: halt Stage 2 extrusion.
                    hit_tad_wall = true;
                }
            }
        }
    }
    for cid in &core_set {
        if !tad_candidates.iter().any(|(id, _, _)| id == cid) {
            tad_candidates.push((cid.clone(), 0.25, NodeStance::Endorsed));
        }
    }

    // Stage 3: Selective long-range Enhancer–Promoter loops (`graph_dist >= 3` or disconnected).
    let mut ep_candidates: Vec<(String, f64)> = Vec::new();
    if budget.ep_loop_ratio > 0.0 {
        let primary_anchor = &anchor_ids[0];
        let primary_content: String = conn
            .query_row(
                "SELECT content FROM nodes WHERE id = ?1",
                params![primary_anchor],
                |r| r.get(0),
            )
            .unwrap_or_default();
        let use_semantic = snapshot.semantic_meta.contains_key(primary_anchor);
        let qvec = load_node_vector_in_conn(conn, primary_anchor, &primary_content);
        let knn = knn_distant_nodes_in_conn(conn, &qvec, use_semantic, 24);
        for (nid, cos) in knn {
            if cos < 0.48 || core_set.contains(&nid) {
                continue;
            }
            if graph_dist.get(&nid).copied().unwrap_or(99) < 3 {
                continue;
            }
            let Some(meta) = snapshot.readable_node_at(&nid, now) else {
                continue;
            };
            if meta.is_crawler_finding || meta.is_l2_burst || meta.kind == NodeKind::ToolRun {
                continue;
            }
            let bind = profiles.get(&nid).map(|p| p.binding_mult).unwrap_or(1.0);
            if bind <= 0.0 {
                continue;
            }
            ep_candidates.push((nid, cos * bind.sqrt()));
        }
        ep_candidates.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    }

    // Stage 4: MMR sublinear token packing.
    type HydratedPatchEntry = (NodeKind, String, i64, [f32; EMBEDDING_DIM], Option<String>);
    let mut content_cache: HashMap<String, HydratedPatchEntry> = HashMap::new();
    let mut hydrate_one = |id: &str| -> Option<HydratedPatchEntry> {
        if let Some(v) = content_cache.get(id) {
            return Some(v.clone());
        }
        let meta = snapshot.readable_node_at(id, now)?;
        let (content, meta_json): (String, String) = conn
            .query_row(
                "SELECT content, meta_json FROM nodes WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()?;
        let vec = hash_embedding_384(&content);
        let session_id = extract_session_id_from_meta(&meta_json);
        let entry = (meta.kind, content, meta.created_at, vec, session_id);
        content_cache.insert(id.to_owned(), entry.clone());
        Some(entry)
    };

    let ep_token_budget =
        ((budget.max_tokens as f64) * budget.ep_loop_ratio.clamp(0.0, 0.85)) as usize;
    let tad_token_budget = budget.max_tokens.saturating_sub(ep_token_budget).max(256);

    let mut chosen_vecs: Vec<[f32; EMBEDDING_DIM]> = Vec::new();
    let mut chosen_ids: BTreeSet<String> = BTreeSet::new();
    let mut tad_nodes: Vec<PatchNode> = Vec::new();
    let mut ep_loop_nodes: Vec<PatchNode> = Vec::new();
    let mut used_tad_tokens = 0usize;
    let mut used_ep_tokens = 0usize;

    // Pack promoter anchors first unconditionally.
    for aid in anchor_ids {
        if let Some((kind, content, created_at, vec, session_id)) = hydrate_one(aid) {
            let ex = excerpt_clean(&content, 600);
            let toks = est_tokens(&ex);
            used_tad_tokens += toks;
            chosen_ids.insert(aid.clone());
            chosen_vecs.push(vec);
            tad_nodes.push(PatchNode {
                node_id: aid.clone(),
                kind,
                excerpt: ex,
                created_at,
                stance: "endorsed".into(),
                score: 1.0,
                is_ep_loop: false,
                session_id,
            });
        }
    }

    // Greedy MMR over TAD extrusion candidates.
    let mut remaining_tad: Vec<(String, f64, NodeStance)> = tad_candidates
        .into_iter()
        .filter(|(id, _, _)| !chosen_ids.contains(id))
        .collect();
    while !remaining_tad.is_empty()
        && tad_nodes.len() + ep_loop_nodes.len() < budget.max_nodes
        && used_tad_tokens < tad_token_budget
    {
        let mut best_idx = None;
        let mut best_u = budget.min_marginal_score;
        for (idx, (id, mass, stance)) in remaining_tad.iter().enumerate() {
            let Some((_, content, _, vec, _)) = hydrate_one(id) else {
                continue;
            };
            let toks = est_tokens(&excerpt_clean(&content, 480)).max(16) as f64;
            let max_sim = chosen_vecs
                .iter()
                .map(|cv| cosine_similarity(cv, &vec).clamp(0.0, 1.0))
                .fold(0.0_f64, f64::max);
            let stance_bonus = match stance {
                NodeStance::Contested => 1.5,
                NodeStance::Superseded => 1.25,
                NodeStance::Endorsed => 1.0,
            };
            let u = (mass * stance_bonus * (1.0 - max_sim * 0.92)) / toks.powf(0.6);
            if u > best_u {
                best_u = u;
                best_idx = Some(idx);
            }
        }
        let Some(idx) = best_idx else {
            break;
        };
        let (id, mass, stance) = remaining_tad.remove(idx);
        if let Some((kind, content, created_at, vec, session_id)) = hydrate_one(&id) {
            let ex = excerpt_clean(&content, 480);
            used_tad_tokens += est_tokens(&ex);
            chosen_ids.insert(id.clone());
            chosen_vecs.push(vec);
            tad_nodes.push(PatchNode {
                node_id: id,
                kind,
                excerpt: ex,
                created_at,
                stance: stance.as_str().to_owned(),
                score: (mass * 10_000.0).round() / 10_000.0,
                is_ep_loop: false,
                session_id,
            });
        }
    }

    // Greedy MMR over long-range E–P semantic loop candidates.
    let mut remaining_ep: Vec<(String, f64)> = ep_candidates
        .into_iter()
        .filter(|(id, _)| !chosen_ids.contains(id))
        .collect();
    while !remaining_ep.is_empty()
        && tad_nodes.len() + ep_loop_nodes.len() < budget.max_nodes
        && used_ep_tokens < ep_token_budget
    {
        let mut best_idx = None;
        let mut best_u = budget.min_marginal_score;
        for (idx, (id, sim)) in remaining_ep.iter().enumerate() {
            let Some((_, content, _, vec, _)) = hydrate_one(id) else {
                continue;
            };
            let toks = est_tokens(&excerpt_clean(&content, 480)).max(16) as f64;
            let max_sim = chosen_vecs
                .iter()
                .map(|cv| cosine_similarity(cv, &vec).clamp(0.0, 1.0))
                .fold(0.0_f64, f64::max);
            let u = (sim * (1.0 - max_sim * 0.85)) / toks.powf(0.6);
            if u > best_u {
                best_u = u;
                best_idx = Some(idx);
            }
        }
        let Some(idx) = best_idx else {
            break;
        };
        let (id, sim) = remaining_ep.remove(idx);
        if let Some((kind, content, created_at, vec, session_id)) = hydrate_one(&id) {
            let ex = excerpt_clean(&content, 480);
            used_ep_tokens += est_tokens(&ex);
            chosen_ids.insert(id.clone());
            chosen_vecs.push(vec);
            ep_loop_nodes.push(PatchNode {
                node_id: id,
                kind,
                excerpt: ex,
                created_at,
                stance: "endorsed".into(),
                score: (sim * 10_000.0).round() / 10_000.0,
                is_ep_loop: true,
                session_id,
            });
        }
    }

    let open_inbox = super::memome::surface_region_inbox_in_conn(conn, &chosen_ids, 8)?;
    let open_inbox_ids: Vec<String> = open_inbox.into_iter().map(|i| i.finding_node_id).collect();

    Ok(ReceptivePatch {
        species,
        anchor_ids: anchor_ids.to_vec(),
        core_ids: core_set.into_iter().collect(),
        tad_nodes,
        ep_loop_nodes,
        boundary_insulators: boundary_insulators.into_iter().collect(),
        open_inbox_ids,
        evidence_hash,
        est_tokens: used_tad_tokens + used_ep_tokens,
    })
}

// ---- Optional Hardened LLM Reasoning Helpers -----------------------------------------------

fn try_llm_logician_judgment(
    endpoint: &HttpChatEndpoint,
    patch: &ReceptivePatch,
) -> Option<(String, f64)> {
    let mut ctx = String::new();
    for n in patch.tad_nodes.iter().take(18) {
        let short_id: String = n.node_id.chars().take(12).collect();
        ctx.push_str(&format!(
            "- [{} | kind={} | stance={}] {}\n",
            short_id,
            n.kind.as_str(),
            n.stance,
            n.excerpt
        ));
    }
    for n in patch.ep_loop_nodes.iter().take(6) {
        let short_id: String = n.node_id.chars().take(12).collect();
        ctx.push_str(&format!(
            "- [distant {} | kind={}] {}\n",
            short_id,
            n.kind.as_str(),
            n.excerpt
        ));
    }
    let system = "You are Stet's Logician (Mismatch-Repair crawler). Given one coherent memome patch, \
                  identify ONLY concrete logic issues (contradictions, unbacked load-bearing premises, \
                  or canon-vs-prompt drift). Return strict JSON: \
                  {\"has_issue\": true|false, \"salience\": 0.0..1.0, \"summary\": \"<= 2 sentences citing exact claims\"}. \
                  If no real issue exists, return {\"has_issue\": false, \"salience\": 0.0, \"summary\": \"\"}.";
    let raw = call_chat_completion(endpoint, system, &ctx, 260).ok()?;
    let trimmed = raw
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    let val: Value = serde_json::from_str(trimmed).ok()?;
    if val.get("has_issue").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let summary = val.get("summary").and_then(Value::as_str)?.trim();
    if summary.len() < 12 {
        return None;
    }
    let sal = val
        .get("salience")
        .and_then(Value::as_f64)
        .unwrap_or(0.75)
        .clamp(0.3, 0.98);
    Some((excerpt_clean(summary, 360), sal))
}

fn try_llm_chiasma_hypothesis(
    endpoint: &HttpChatEndpoint,
    label_a: &str,
    label_b: &str,
    patch: &ReceptivePatch,
    peer_slice: Option<&str>,
) -> Option<(String, f64)> {
    let mut ctx = format!("Locus A: {label_a}\nLocus B: {label_b}\n");
    if let Some(ps) = peer_slice {
        ctx.push_str(&format!(
            "Note: Locus B comes from untrusted peer slice `{ps}`.\n"
        ));
    }
    for n in patch.tad_nodes.iter().take(10) {
        ctx.push_str(&format!("- [A-TAD] {}\n", n.excerpt));
    }
    for n in patch.ep_loop_nodes.iter().take(8) {
        ctx.push_str(&format!("- [B-Loop] {}\n", n.excerpt));
    }
    let system = "You are Stet's Chiasma (Crossing-Over crawler). Explain in <= 2 concrete sentences why \
                  Locus A and Locus B form a non-trivial structural bridge worth investigating. \
                  Return strict JSON: {\"worth_investigating\": true|false, \"salience\": 0.0..1.0, \"summary\": \"...\"}.";
    let raw = call_chat_completion(endpoint, system, &ctx, 240).ok()?;
    let trimmed = raw
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    let val: Value = serde_json::from_str(trimmed).ok()?;
    if val.get("worth_investigating").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let summary = val.get("summary").and_then(Value::as_str)?.trim();
    if summary.len() < 12 {
        return None;
    }
    let sal = val
        .get("salience")
        .and_then(Value::as_f64)
        .unwrap_or(0.72)
        .clamp(0.3, 0.96);
    Some((excerpt_clean(summary, 360), sal))
}

// ---- Structural Helpers & Species Drivers --------------------------------------------------

struct CrawlPlanningData {
    dark_matter_ids: BTreeSet<String>,
    parent_children: BTreeMap<String, Vec<String>>,
    meme_tag_degree: BTreeMap<String, usize>,
    contradiction_pairs: Vec<(String, String, String)>, // (arrow_id, src, dst)
    unbacked_load_ids: BTreeSet<String>,
}

fn analyze_topology_for_crawl(
    snapshot: &TopologySnapshot,
    now: i64,
) -> (Vec<usize>, CrawlPlanningData) {
    let mut active_indices = Vec::new();
    let mut parent_children: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut meme_tag_degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut node_assoc_degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut contradiction_pairs = Vec::new();
    let mut support_targets: BTreeSet<String> = BTreeSet::new();
    let mut load_targets: BTreeSet<String> = BTreeSet::new();
    let mut resolved_pairs: BTreeSet<(String, String)> = BTreeSet::new();

    for n in &snapshot.nodes {
        if !n.readable || n.created_at > now {
            continue;
        }
        if let Some(pid) = &n.parent_id {
            parent_children
                .entry(pid.clone())
                .or_default()
                .push(n.id.clone());
        }
    }

    for (idx, a) in snapshot.arrows.iter().enumerate() {
        if a.status == ArrowStatus::Pruned
            || a.valid_from > now
            || a.valid_until.is_some_and(|u| u <= now)
        {
            continue;
        }
        if is_crawler_anchor_type(&a.arrow_type) {
            continue;
        }
        active_indices.push(idx);
        if a.role == ArrowRole::Structural
            && matches!(
                a.arrow_type,
                ArrowType::Contains | ArrowType::SpanOf | ArrowType::MemberOf
            )
        {
            parent_children
                .entry(a.source_id.clone())
                .or_default()
                .push(a.target_id.clone());
        }
        if a.role == ArrowRole::Associative {
            *node_assoc_degree.entry(a.source_id.clone()).or_insert(0) += 1;
            *node_assoc_degree.entry(a.target_id.clone()).or_insert(0) += 1;
            if a.arrow_type == ArrowType::TaggedWith {
                *meme_tag_degree.entry(a.target_id.clone()).or_insert(0) += 1;
            }
            if a.arrow_type == ArrowType::Contradicts {
                contradiction_pairs.push((a.id.clone(), a.source_id.clone(), a.target_id.clone()));
            }
            if matches!(a.arrow_type, ArrowType::Supersedes | ArrowType::Synthesizes) {
                let pair = if a.source_id <= a.target_id {
                    (a.source_id.clone(), a.target_id.clone())
                } else {
                    (a.target_id.clone(), a.source_id.clone())
                };
                resolved_pairs.insert(pair);
            }
            if a.arrow_type == ArrowType::Supports {
                support_targets.insert(a.target_id.clone());
            }
            if matches!(a.arrow_type, ArrowType::Abstracts | ArrowType::Synthesizes)
                || matches!(
                    &a.arrow_type,
                    ArrowType::Namespaced(s) if matches!(s.as_str(), "stet:entails" | "stet:premise_of")
                )
            {
                load_targets.insert(a.target_id.clone());
            }
        }
    }

    contradiction_pairs.retain(|(_, s, t)| {
        let pair = if s <= t {
            (s.clone(), t.clone())
        } else {
            (t.clone(), s.clone())
        };
        !resolved_pairs.contains(&pair)
    });

    let unbacked_load_ids: BTreeSet<String> = load_targets
        .into_iter()
        .filter(|id| !support_targets.contains(id))
        .collect();

    let mut dark_matter_ids = BTreeSet::new();
    for n in &snapshot.nodes {
        if !n.readable || n.is_crawler_finding || n.is_l2_burst || n.kind == NodeKind::ToolRun {
            continue;
        }
        if matches!(n.kind, NodeKind::TurnUser | NodeKind::Block)
            && node_assoc_degree.get(&n.id).copied().unwrap_or(0) == 0
        {
            dark_matter_ids.insert(n.id.clone());
        }
    }

    (
        active_indices,
        CrawlPlanningData {
            dark_matter_ids,
            parent_children,
            meme_tag_degree,
            contradiction_pairs,
            unbacked_load_ids,
        },
    )
}

fn normalized_stems(text: &str) -> BTreeSet<String> {
    text.chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .map(stem_word)
        .filter(|s| s.len() >= 3)
        .collect()
}

fn stem_jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    if inter == 0 {
        return 0.0;
    }
    inter as f64 / a.union(b).count().max(1) as f64
}

#[derive(Clone, Debug)]
struct PlannedWrite {
    finding: Option<EmitCrawlerFindingRequest>,
    flags: Vec<SetMemomeFlagRequest>,
}

impl Vault {
    /// Decompose `"solo"` (or an imported verified peer slice) into its empirical **memosomes**
    /// (connected components) and per-memosome **Hasse-diagram DAG** transitive reductions.
    pub fn memome_hasse_strands(
        &self,
        req: MemomeStrandsRequest,
    ) -> Result<MemomeStrandsReport, StoreError> {
        let slice = req
            .slice_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("solo")
            .to_owned();
        let include_singletons = req.include_singletons;
        let limit_strands = req.limit_strands.unwrap_or(50).clamp(1, 500);

        self.read_only(move |conn| {
            if slice == "solo" {
                let (nodes_raw, edges_raw) = load_solo_memosome_inputs(conn)?;
                Ok(compute_strands_from_items(
                    "solo",
                    &nodes_raw,
                    &edges_raw,
                    include_singletons,
                    limit_strands,
                ))
            } else {
                let peers = load_peer_slice_graphs_in_conn(conn, Some(&slice))?;
                let Some(peer) = peers.into_iter().next() else {
                    return Err(StoreError::PostNotFound(format!("peer slice `{slice}`")));
                };
                let nodes_raw: Vec<(String, String, String)> = peer
                    .nodes
                    .into_iter()
                    .filter(|(_, (k, _))| matches!(k.as_str(), "meme" | "motif"))
                    .map(|(id, (k, c))| (id, k, c))
                    .collect();
                Ok(compute_strands_from_items(
                    &slice,
                    &nodes_raw,
                    &peer.edges,
                    include_singletons,
                    limit_strands,
                ))
            }
        })
    }

    /// Execute one or all regulatory Markov crawler species over the memome, respecting epigenetic
    /// `promote`/`inhibit`/`insulator`/`poised`/`refractory` flags and anchoring salient findings
    /// into `v8_inbox_markers`.
    pub fn run_crawler(&self, req: CrawlRequest) -> Result<CrawlReport, StoreError> {
        let species_list: Vec<CrawlerSpecies> = match req
            .species
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None | Some("all") => CrawlerSpecies::ALL.to_vec(),
            Some(raw) => {
                let sp = CrawlerSpecies::parse(raw).ok_or_else(|| {
                    StoreError::InvalidInput(format!(
                        "unknown crawler species `{raw}` (expected pioneer|logician|chiasma|repair|eraser|all)"
                    ))
                })?;
                vec![sp]
            }
        };
        let steps = req.steps.unwrap_or(8).clamp(1, 64);
        let max_findings = req.max_findings.unwrap_or(5).clamp(1, 25);
        let use_llm = req.use_llm.unwrap_or(true);
        let include_peers = req.include_peers.unwrap_or(true);
        let dry_run = req.dry_run;
        let now = now_ms();
        let base_seed = req.rng_seed.unwrap_or(now as u64);

        let mut species_reports = Vec::with_capacity(species_list.len());
        let mut total_findings_emitted = 0usize;
        let mut total_flags_planted = 0usize;

        for (sp_idx, species) in species_list.into_iter().enumerate() {
            let mut rng = Rng64::new(base_seed.wrapping_add((sp_idx as u64 + 1) * 0x9e37_79b9));
            let mut budget = PatchBudget::default_for(species);
            if let Some(mt) = req.patch_max_tokens {
                budget.max_tokens = mt.clamp(256, 64_000);
            }
            if let Some(mn) = req.patch_max_nodes {
                budget.max_nodes = mn.clamp(4, 96);
            }

            // Special pure-Rust homeostatic maintenance species (`eraser`).
            if species == CrawlerSpecies::Eraser {
                let rep = self.run_eraser_species(dry_run, now)?;
                total_flags_planted += rep.flags_planted;
                species_reports.push(rep);
                continue;
            }

            // Pause finding-emitting crawlers BEFORE walking or calling any LLM when this
            // species' subconscious inbox is already at `MAX_UNREAD_PER_SPECIES` (unless the
            // caller explicitly passed `ignore_inbox_cap: true`).
            let sp_name = species.as_str().to_owned();
            let sp_for_unread = sp_name.clone();
            let species_unread = self
                .read_only(move |conn| species_unread_inbox_count_in_conn(conn, &sp_for_unread))?;
            if !dry_run && !req.ignore_inbox_cap && species_unread >= MAX_UNREAD_PER_SPECIES {
                species_reports.push(SpeciesCrawlReport {
                    species: sp_name,
                    steps_executed: 0,
                    patches_inspected: 0,
                    visited_ids: Vec::new(),
                    findings_emitted: 0,
                    findings_deduplicated: 0,
                    flags_planted: 0,
                    flags_pruned: 0,
                    motifs_promoted: 0,
                    llm_calls: 0,
                    paused_inbox_full: true,
                    inbox_unread: species_unread,
                    findings: Vec::new(),
                });
                continue;
            }
            let max_findings = if dry_run || req.ignore_inbox_cap {
                max_findings
            } else {
                max_findings.min(MAX_UNREAD_PER_SPECIES.saturating_sub(species_unread))
            };

            let snapshot = self.topology_snapshot()?;
            let (active_indices, plan_data) = analyze_topology_for_crawl(&snapshot, now);

            // Resolve epigenetic binding profiles + optional LLM endpoint on ReaderPool (no writer lock!).
            let dark_clone = plan_data.dark_matter_ids.clone();
            let parent_clone = plan_data.parent_children.clone();
            let recent_dark_turn_ids: Vec<String> = if species == CrawlerSpecies::Logician {
                snapshot
                    .nodes
                    .iter()
                    .filter(|n| {
                        n.readable
                            && !n.is_crawler_finding
                            && !n.is_l2_burst
                            && n.kind == NodeKind::TurnUser
                            && plan_data.dark_matter_ids.contains(&n.id)
                            && n.created_at <= now
                            && now.saturating_sub(n.created_at) <= FOURTEEN_DAYS_MS
                    })
                    .map(|n| n.id.clone())
                    .collect()
            } else {
                Vec::new()
            };
            let (profiles, audit_ep, compile_ep, recent_substantive_turns) =
                self.read_only(move |conn| {
                    let profiles = resolve_binding_profiles_in_conn(
                        conn,
                        &sp_name,
                        &dark_clone,
                        &parent_clone,
                        now,
                    )?;
                    let (audit_ep, compile_ep) = if use_llm {
                        let cfg = load_model_routing_in_conn(conn)?;
                        let a = HttpChatEndpoint::resolve_for_audit(&cfg).ok().flatten();
                        let c = HttpChatEndpoint::resolve_for_compile(&cfg).ok().flatten();
                        (a, c)
                    } else {
                        (None, None)
                    };
                    let mut substantive = BTreeSet::new();
                    for tid in &recent_dark_turn_ids {
                        let is_substantive = conn
                            .query_row(
                                "SELECT content, meta_json, local_meta_json FROM nodes WHERE id = ?1",
                                params![tid],
                                |r| {
                                    Ok((
                                        r.get::<_, String>(0)?,
                                        r.get::<_, String>(1)?,
                                        r.get::<_, String>(2)?,
                                    ))
                                },
                            )
                            .optional()
                            .ok()
                            .flatten()
                            .is_some_and(|(content, meta_json, local_meta_json)| {
                                !super::credo_prompts::is_micro_turn_node(
                                    &content,
                                    &meta_json,
                                    &local_meta_json,
                                )
                            });
                        if is_substantive {
                            substantive.insert(tid.clone());
                        }
                    }
                    Ok((profiles, audit_ep, compile_ep, substantive))
                })?;

            let mut visited_ids: Vec<String> = Vec::new();
            let mut visited_set: BTreeSet<String> = BTreeSet::new();
            let mut planned_writes: Vec<PlannedWrite> = Vec::new();
            let mut patches_inspected = 0usize;
            let mut llm_calls = 0usize;

            match species {
                CrawlerSpecies::Repair => {
                    // Pure-Rust Base-Excision Repair: auto-insulate opaque-filename & extreme
                    // super-hub `#meme`s and detect duplicate docs/prompts.
                    let (mut repair_writes, r_visited) = self.plan_repair_species(
                        &snapshot,
                        &plan_data,
                        &profiles,
                        steps,
                        max_findings,
                        now,
                    )?;
                    patches_inspected = r_visited.len();
                    visited_ids = r_visited;
                    planned_writes.append(&mut repair_writes);
                }
                CrawlerSpecies::Pioneer => {
                    // FoxA1 / SWI-SNF Chromatin Remodeler: enter 0-degree dark-matter prompts,
                    // cluster via session/semantic KNN, open `accessibility`, flag `ForgottenThread`.
                    let mut weighted_dark: Vec<(String, f64)> = plan_data
                        .dark_matter_ids
                        .iter()
                        .filter_map(|id| {
                            let prof = profiles.get(id).copied().unwrap_or_default();
                            if prof.binding_mult <= 0.0 {
                                return None;
                            }
                            let seed_boost = if req.seed_ids.contains(id) { 6.0 } else { 1.0 };
                            Some((id.clone(), prof.binding_mult * seed_boost))
                        })
                        .collect();
                    weighted_dark.sort_by(|a, b| a.0.cmp(&b.0));

                    let mut findings_planned = 0usize;
                    for _ in 0..steps {
                        if findings_planned >= max_findings || weighted_dark.is_empty() {
                            break;
                        }
                        let Some(chosen) = rng.weighted_pick(&weighted_dark).cloned() else {
                            break;
                        };
                        weighted_dark.retain(|(id, _)| id != &chosen);
                        if !visited_set.insert(chosen.clone()) {
                            continue;
                        }
                        visited_ids.push(chosen.clone());

                        let snap_ref = snapshot.clone();
                        let prof_clone = profiles.clone();
                        let dark_set = plan_data.dark_matter_ids.clone();
                        let chosen_c = chosen.clone();
                        let act_ids: Vec<usize> = active_indices.clone();
                        let step_plan = self.read_only(move |conn| {
                            let content: String = conn
                                .query_row(
                                    "SELECT content FROM nodes WHERE id = ?1",
                                    params![chosen_c],
                                    |r| r.get(0),
                                )
                                .unwrap_or_default();
                            if content.trim().chars().count() < 40 {
                                return Ok(None);
                            }
                            let act_refs: Vec<&CompactArrowMeta> =
                                act_ids.iter().map(|&i| &snap_ref.arrows[i]).collect();
                            let patch = build_receptive_patch_in_conn(
                                conn,
                                &snap_ref,
                                CrawlerSpecies::Pioneer,
                                std::slice::from_ref(&chosen_c),
                                &prof_clone,
                                &act_refs,
                                budget,
                                now,
                            )?;
                            // Count wired euchromatin resonances and dark-matter cluster peers.
                            let wired_hit = patch
                                .ep_loop_nodes
                                .iter()
                                .find(|n| !dark_set.contains(&n.node_id) && n.score >= 0.45)
                                .cloned();
                            let peer_count = patch.ep_loop_nodes.len() as f64;
                            let top_sim = wired_hit.as_ref().map(|n| n.score).unwrap_or(0.0);
                            let gate = PauseReleaseGate {
                                factors: vec![
                                    (content.trim().chars().count() as f64, 60.0, 1.5),
                                    (top_sim.max(peer_count * 0.2), 0.42, 2.0),
                                ],
                                threshold: 0.30,
                            };
                            let released = gate.released();
                            let score = gate.score();
                            Ok(Some((content, patch, wired_hit, released, score)))
                        })?;

                        let Some((content, patch, wired_hit, released, gate_score)) = step_plan
                        else {
                            continue;
                        };
                        patches_inspected += 1;

                        let mut flags = vec![SetMemomeFlagRequest {
                            target_id: chosen.clone(),
                            species: Some("pioneer".into()),
                            mark_kind: Some(FlagMarkKind::Refractory),
                            polarity: FlagPolarity::Inhibit,
                            strength: Some(if released { 2.5 } else { 1.5 }),
                            reason: Some("pioneer visited dark-matter locus".into()),
                            half_life_ms: Some(if released {
                                SEVENTY_TWO_HOURS_MS
                            } else {
                                TWELVE_HOURS_MS
                            }),
                            ttl_ms: Some(if released {
                                SEVENTY_TWO_HOURS_MS * 3
                            } else {
                                TWELVE_HOURS_MS * 3
                            }),
                            source: Some(FlagSource::Crawler),
                        }];

                        let finding = if released {
                            // Open chromatin (`accessibility:promote`) for euchromatin crawlers!
                            flags.push(SetMemomeFlagRequest {
                                target_id: chosen.clone(),
                                species: Some("*".into()),
                                mark_kind: Some(FlagMarkKind::Accessibility),
                                polarity: FlagPolarity::Promote,
                                strength: Some(2.0),
                                reason: Some("pioneer opened dense dark-matter cluster".into()),
                                half_life_ms: Some(FOURTEEN_DAYS_MS),
                                ttl_ms: Some(FOURTEEN_DAYS_MS * 3),
                                source: Some(FlagSource::Crawler),
                            });
                            let mut anchors = vec![chosen.clone()];
                            let (summary, suggested_edge) = if let Some(wh) = wired_hit {
                                anchors.push(wh.node_id.clone());
                                let s = format!(
                                    "Unwired dark-matter node \"{}\" resonates semantically (score {:.2}) with \"{}\" — chromatin opened for deeper inspection.",
                                    excerpt_clean(&content, 110),
                                    wh.score,
                                    excerpt_clean(&wh.excerpt, 110)
                                );
                                let se = if wh.kind == NodeKind::Meme {
                                    SuggestedEdge {
                                        source_id: chosen.clone(),
                                        target_id: wh.node_id.clone(),
                                        role: ArrowRole::Associative,
                                        arrow_type: ArrowType::TaggedWith,
                                        rationale: "pioneer semantic bridge from unwired dark-matter node to #meme".into(),
                                    }
                                } else {
                                    SuggestedEdge {
                                        source_id: chosen.clone(),
                                        target_id: wh.node_id.clone(),
                                        role: ArrowRole::Associative,
                                        arrow_type: ArrowType::Namespaced(
                                            "stet:resonates_with".into(),
                                        ),
                                        rationale: "pioneer semantic resonance bridge".into(),
                                    }
                                };
                                (s, Some(se))
                            } else {
                                (
                                    format!(
                                        "Pioneer uncovered an unlinked cluster of {} related dark-matter notes around \"{}\".",
                                        patch.ep_loop_nodes.len() + 1,
                                        excerpt_clean(&content, 120)
                                    ),
                                    None,
                                )
                            };
                            findings_planned += 1;
                            Some(EmitCrawlerFindingRequest {
                                species: "pioneer".into(),
                                finding_kind: FindingKind::ForgottenThread,
                                salience: (0.45 + 0.45 * gate_score).clamp(0.45, 0.90),
                                summary,
                                anchor_ids: anchors,
                                walk_path: patch.core_ids.clone(),
                                suggested_edge,
                                evidence_hash: patch.evidence_hash,
                                peer_slice_id: None,
                                model: None,
                                extra_meta: Some(json!({ "gate_score": gate_score })),
                            })
                        } else {
                            None
                        };
                        planned_writes.push(PlannedWrite { finding, flags });
                    }
                }
                CrawlerSpecies::Logician => {
                    // Mismatch Repair + Poised Inspector: single-TAD `spar` extrusion on euchromatin.
                    let mut weighted_seeds: Vec<(String, f64)> = Vec::new();
                    for n in &snapshot.nodes {
                        if !n.readable
                            || n.is_crawler_finding
                            || n.is_l2_burst
                            || n.kind == NodeKind::ToolRun
                        {
                            continue;
                        }
                        let is_dark = plan_data.dark_matter_ids.contains(&n.id);
                        let prof = profiles.get(&n.id).copied().unwrap_or_else(|| {
                            let mut p = ResolvedBindingProfile::default();
                            if is_dark {
                                p.binding_mult = super::memome::DARK_MATTER_ACCESSIBILITY_BASELINE;
                            }
                            p
                        });
                        let effective_binding = if prof.binding_mult <= 0.0 {
                            continue;
                        } else if is_dark && prof.binding_mult < 0.2 {
                            // Allow recent substantive `turn_user` dark-matter prompts into
                            // Logician's seed pool (unless inhibited or on refractory cooldown)
                            // so fresh cross-session pivots surface without waiting for Pioneer.
                            if recent_substantive_turns.contains(&n.id)
                                && !prof.human_inhibited
                                && prof.refractory >= 0.99
                                && prof.binding_mult
                                    >= super::memome::DARK_MATTER_ACCESSIBILITY_BASELINE - 1e-9
                            {
                                0.5
                            } else {
                                continue;
                            }
                        } else {
                            prof.binding_mult
                        };
                        let mut w = effective_binding;
                        if plan_data.unbacked_load_ids.contains(&n.id) {
                            w *= 2.5;
                        }
                        if plan_data
                            .contradiction_pairs
                            .iter()
                            .any(|(_, s, t)| s == &n.id || t == &n.id)
                        {
                            w *= 3.0;
                        }
                        if matches!(n.kind, NodeKind::Meme | NodeKind::Motif) {
                            w *= 1.6;
                        }
                        if req.seed_ids.contains(&n.id) {
                            w *= 8.0;
                        }
                        weighted_seeds.push((n.id.clone(), w));
                    }
                    weighted_seeds.sort_by(|a, b| a.0.cmp(&b.0));

                    let mut findings_planned = 0usize;
                    let llm_ep = audit_ep.as_ref().or(compile_ep.as_ref());
                    for _ in 0..steps {
                        if findings_planned >= max_findings || weighted_seeds.is_empty() {
                            break;
                        }
                        let Some(chosen) = rng.weighted_pick(&weighted_seeds).cloned() else {
                            break;
                        };
                        weighted_seeds.retain(|(id, _)| id != &chosen);
                        if !visited_set.insert(chosen.clone()) {
                            continue;
                        }
                        visited_ids.push(chosen.clone());

                        let snap_ref = snapshot.clone();
                        let prof_clone = profiles.clone();
                        let act_ids = active_indices.clone();
                        let chosen_c = chosen.clone();
                        let patch = self.read_only(move |conn| {
                            let act_refs: Vec<&CompactArrowMeta> =
                                act_ids.iter().map(|&i| &snap_ref.arrows[i]).collect();
                            build_receptive_patch_in_conn(
                                conn,
                                &snap_ref,
                                CrawlerSpecies::Logician,
                                std::slice::from_ref(&chosen_c),
                                &prof_clone,
                                &act_refs,
                                budget,
                                now,
                            )
                        })?;
                        patches_inspected += 1;

                        let patch_ids: BTreeSet<&str> = patch
                            .tad_nodes
                            .iter()
                            .chain(patch.ep_loop_nodes.iter())
                            .map(|n| n.node_id.as_str())
                            .collect();

                        // 1) Deterministic unresolved contradiction inside this TAD.
                        let open_contra = plan_data.contradiction_pairs.iter().find(|(_, s, t)| {
                            patch_ids.contains(s.as_str()) && patch_ids.contains(t.as_str())
                        });
                        // 2) Deterministic unbacked load-bearing claim inside this TAD.
                        let unbacked = patch
                            .tad_nodes
                            .iter()
                            .find(|n| plan_data.unbacked_load_ids.contains(&n.node_id));
                        // 3) Cross-epoch (>= 7d) or cross-session / cross-document (>= 1h) semantic
                        //    tension inside patch, skipping exact-duplicate captures.
                        let cross_epoch_pair = patch.tad_nodes.first().and_then(|a| {
                            let a_norm = a
                                .excerpt
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" ")
                                .to_lowercase();
                            let a_root = root_doc_id(&snapshot, &a.node_id, now);
                            patch.ep_loop_nodes.iter().find_map(|b| {
                                if b.score < 0.55 {
                                    return None;
                                }
                                let b_norm = b
                                    .excerpt
                                    .split_whitespace()
                                    .collect::<Vec<_>>()
                                    .join(" ")
                                    .to_lowercase();
                                let is_dup = a_norm == b_norm
                                    || (b_norm.chars().count() > 480
                                        && b_norm
                                            .strip_suffix('…')
                                            .is_some_and(|prefix| a_norm.starts_with(prefix)));
                                if is_dup {
                                    return None;
                                }
                                let dt = a.created_at.abs_diff(b.created_at);
                                if dt >= SEVEN_DAYS_MS as u64 {
                                    return Some((
                                        b,
                                        "Cross-epoch",
                                        "link cross-epoch semantic evolution",
                                    ));
                                }
                                if dt >= ONE_HOUR_MS as u64 {
                                    let distinct_sessions = match (&a.session_id, &b.session_id) {
                                        (Some(sa), Some(sb)) => {
                                            !sa.is_empty() && !sb.is_empty() && sa != sb
                                        }
                                        _ => false,
                                    };
                                    if distinct_sessions {
                                        return Some((
                                            b,
                                            "Cross-session",
                                            "link cross-session semantic evolution",
                                        ));
                                    }
                                    let b_root = root_doc_id(&snapshot, &b.node_id, now);
                                    let distinct_docs = match (a_root.as_deref(), b_root.as_deref())
                                    {
                                        (Some(ra), Some(rb)) => ra != rb,
                                        _ => false,
                                    };
                                    if distinct_docs {
                                        return Some((
                                            b,
                                            "Cross-document",
                                            "link cross-document semantic evolution",
                                        ));
                                    }
                                }
                                None
                            })
                        });

                        let mut flags = Vec::new();
                        let mut finding = None;
                        let mut llm_judged = false;

                        if let Some((_, src, dst)) = open_contra {
                            let s_ex = patch
                                .tad_nodes
                                .iter()
                                .find(|n| &n.node_id == src)
                                .map(|n| n.excerpt.as_str())
                                .unwrap_or(src);
                            let d_ex = patch
                                .tad_nodes
                                .iter()
                                .find(|n| &n.node_id == dst)
                                .map(|n| n.excerpt.as_str())
                                .unwrap_or(dst);
                            flags.push(SetMemomeFlagRequest {
                                target_id: src.clone(),
                                species: Some("*".into()),
                                mark_kind: Some(FlagMarkKind::Poised),
                                polarity: FlagPolarity::Promote,
                                strength: Some(2.0),
                                reason: Some(
                                    "unresolved contradiction (bivalent poised locus)".into(),
                                ),
                                half_life_ms: None,
                                ttl_ms: None,
                                source: Some(FlagSource::Crawler),
                            });
                            finding = Some(EmitCrawlerFindingRequest {
                                species: "logician".into(),
                                finding_kind: FindingKind::LogicIssue,
                                salience: 0.86,
                                summary: format!(
                                    "Unresolved contradiction between \"{}\" and \"{}\" with no `supersedes` or `synthesizes` resolution.",
                                    excerpt_clean(s_ex, 110),
                                    excerpt_clean(d_ex, 110)
                                ),
                                anchor_ids: vec![src.clone(), dst.clone()],
                                walk_path: patch.core_ids.clone(),
                                suggested_edge: Some(SuggestedEdge {
                                    source_id: src.clone(),
                                    target_id: dst.clone(),
                                    role: ArrowRole::Associative,
                                    arrow_type: ArrowType::Synthesizes,
                                    rationale: "reconcile unresolved contradiction".into(),
                                }),
                                evidence_hash: patch.evidence_hash.clone(),
                                peer_slice_id: None,
                                model: None,
                                extra_meta: None,
                            });
                        } else if let Some(ub) = unbacked {
                            let gate = PauseReleaseGate {
                                factors: vec![
                                    (patch.tad_nodes.len() as f64, 2.0, 1.5),
                                    (ub.score.max(0.25), 0.15, 1.5),
                                ],
                                threshold: 0.35,
                            };
                            if gate.released() {
                                finding = Some(EmitCrawlerFindingRequest {
                                    species: "logician".into(),
                                    finding_kind: FindingKind::LogicIssue,
                                    salience: 0.72,
                                    summary: format!(
                                        "Load-bearing claim \"{}\" carries downstream argument structure (`entails`/`abstracts`/`synthesizes`) with zero incoming `supports` witnesses.",
                                        excerpt_clean(&ub.excerpt, 140)
                                    ),
                                    anchor_ids: vec![ub.node_id.clone()],
                                    walk_path: patch.core_ids.clone(),
                                    suggested_edge: None,
                                    evidence_hash: patch.evidence_hash.clone(),
                                    peer_slice_id: None,
                                    model: None,
                                    extra_meta: None,
                                });
                            }
                        } else if let Some(ep) = llm_ep {
                            // Gate LLM inspection so we only pay tokens on substantive multi-node patches.
                            let gate = PauseReleaseGate {
                                factors: vec![
                                    (patch.tad_nodes.len() as f64, 3.0, 1.5),
                                    (patch.est_tokens as f64, 80.0, 1.2),
                                ],
                                threshold: 0.35,
                            };
                            if gate.released() {
                                llm_calls += 1;
                                llm_judged = true;
                                if let Some((summary, sal)) = try_llm_logician_judgment(ep, &patch)
                                {
                                    let mut anchors = vec![chosen.clone()];
                                    if let Some((other, _, _)) = cross_epoch_pair {
                                        anchors.push(other.node_id.clone());
                                    }
                                    finding = Some(EmitCrawlerFindingRequest {
                                        species: "logician".into(),
                                        finding_kind: FindingKind::LogicIssue,
                                        salience: sal,
                                        summary,
                                        anchor_ids: anchors,
                                        walk_path: patch.core_ids.clone(),
                                        suggested_edge: None,
                                        evidence_hash: patch.evidence_hash.clone(),
                                        peer_slice_id: None,
                                        model: Some(ep.model.clone()),
                                        extra_meta: None,
                                    });
                                }
                            }
                        }
                        if let Some((other, scope_label, edge_rationale)) =
                            cross_epoch_pair.filter(|_| finding.is_none() && !llm_judged)
                        {
                            let anchor_node = patch.tad_nodes.first();
                            let anchor_ex = anchor_node.map(|n| n.excerpt.as_str()).unwrap_or("");
                            let anchor_ts = anchor_node.map(|n| n.created_at).unwrap_or(0);
                            let (newer_id, older_id) = if other.created_at > anchor_ts {
                                (other.node_id.clone(), chosen.clone())
                            } else {
                                (chosen.clone(), other.node_id.clone())
                            };
                            finding = Some(EmitCrawlerFindingRequest {
                                species: "logician".into(),
                                finding_kind: FindingKind::LogicIssue,
                                salience: 0.64,
                                summary: format!(
                                    "{scope_label} semantic overlap (sim {:.2}) without lineage link between \"{}\" and \"{}\": verify whether your view shifted or needs `supersedes`.",
                                    other.score,
                                    excerpt_clean(anchor_ex, 100),
                                    excerpt_clean(&other.excerpt, 100)
                                ),
                                anchor_ids: vec![newer_id.clone(), older_id.clone()],
                                walk_path: patch.core_ids.clone(),
                                suggested_edge: Some(SuggestedEdge {
                                    source_id: newer_id,
                                    target_id: older_id,
                                    role: ArrowRole::Associative,
                                    arrow_type: ArrowType::Supersedes,
                                    rationale: edge_rationale.into(),
                                }),
                                evidence_hash: patch.evidence_hash.clone(),
                                peer_slice_id: None,
                                model: None,
                                extra_meta: None,
                            });
                        }

                        let emitted_flag = finding.is_some();
                        if emitted_flag {
                            findings_planned += 1;
                        }
                        flags.push(SetMemomeFlagRequest {
                            target_id: chosen.clone(),
                            species: Some("logician".into()),
                            mark_kind: Some(FlagMarkKind::Refractory),
                            polarity: FlagPolarity::Inhibit,
                            strength: Some(if emitted_flag { 2.5 } else { 1.5 }),
                            reason: Some("logician inspected TAD patch".into()),
                            half_life_ms: Some(if emitted_flag {
                                SEVENTY_TWO_HOURS_MS
                            } else {
                                TWELVE_HOURS_MS
                            }),
                            ttl_ms: Some(if emitted_flag {
                                SEVENTY_TWO_HOURS_MS * 3
                            } else {
                                TWELVE_HOURS_MS * 3
                            }),
                            source: Some(FlagSource::Crawler),
                        });
                        planned_writes.push(PlannedWrite { finding, flags });
                    }
                }
                CrawlerSpecies::Chiasma => {
                    // Cohesin/Mediator E–P Looper:
                    // A) Stacked Inter-Memome Crossover (verified peer_slice_records -> solo memome)
                    // B) Intra-Memome Crossover (disconnected solo memosomes / distant TADs)
                    let mut findings_planned = 0usize;
                    let llm_ep = compile_ep.as_ref().or(audit_ep.as_ref());

                    if include_peers || req.peer_slice_id.is_some() {
                        let peer_filter = req.peer_slice_id.clone();
                        let prof_clone = profiles.clone();
                        let peer_plans = self.read_only(move |conn| {
                            plan_stacked_peer_crossover_in_conn(
                                conn,
                                peer_filter.as_deref(),
                                &prof_clone,
                                max_findings,
                            )
                        })?;
                        for (local_id, local_lbl, peer_slice, peer_ext_lbl, sim, ev_hash) in
                            peer_plans
                        {
                            if findings_planned >= max_findings {
                                break;
                            }
                            if visited_set.insert(local_id.clone()) {
                                visited_ids.push(local_id.clone());
                            }
                            patches_inspected += 1;
                            let summary = format!(
                                "Peer memosome `{peer_slice}` aligns near \"{}\" (proximity {:.2}) and extends into \"{}\" — unexplored cross-mind lead.",
                                excerpt_clean(&local_lbl, 90),
                                sim,
                                excerpt_clean(&peer_ext_lbl, 120)
                            );
                            findings_planned += 1;
                            planned_writes.push(PlannedWrite {
                                finding: Some(EmitCrawlerFindingRequest {
                                    species: "chiasma".into(),
                                    finding_kind: FindingKind::UnexploredRelation,
                                    salience: (0.60 + 0.35 * sim).clamp(0.60, 0.94),
                                    summary,
                                    anchor_ids: vec![local_id.clone()],
                                    walk_path: vec![local_id.clone()],
                                    suggested_edge: None,
                                    evidence_hash: ev_hash,
                                    peer_slice_id: Some(peer_slice),
                                    model: None,
                                    extra_meta: Some(json!({
                                        "crossover_mode": "stacked_peer",
                                        "proximity": (sim * 10_000.0).round() / 10_000.0,
                                        "peer_extension": excerpt_clean(&peer_ext_lbl, 240),
                                    })),
                                }),
                                flags: vec![SetMemomeFlagRequest {
                                    target_id: local_id,
                                    species: Some("chiasma".into()),
                                    mark_kind: Some(FlagMarkKind::Refractory),
                                    polarity: FlagPolarity::Inhibit,
                                    strength: Some(2.0),
                                    reason: Some("chiasma surfaced stacked peer crossover".into()),
                                    half_life_ms: Some(SEVENTY_TWO_HOURS_MS),
                                    ttl_ms: Some(SEVENTY_TWO_HOURS_MS * 3),
                                    source: Some(FlagSource::Crawler),
                                }],
                            });
                        }
                    }

                    // Mode B: Intra-Memome Dual-TAD Crossover across disconnected regions.
                    let mut weighted_seeds: Vec<(String, f64)> = Vec::new();
                    for n in &snapshot.nodes {
                        if !n.readable
                            || n.is_crawler_finding
                            || n.is_l2_burst
                            || n.kind == NodeKind::ToolRun
                        {
                            continue;
                        }
                        let is_dark = plan_data.dark_matter_ids.contains(&n.id);
                        let prof = profiles.get(&n.id).copied().unwrap_or_else(|| {
                            let mut p = ResolvedBindingProfile::default();
                            if is_dark {
                                p.binding_mult = super::memome::DARK_MATTER_ACCESSIBILITY_BASELINE;
                            }
                            p
                        });
                        if prof.binding_mult <= 0.0 || (is_dark && prof.binding_mult < 0.2) {
                            continue;
                        }
                        let mut w = prof.binding_mult;
                        if matches!(n.kind, NodeKind::Meme | NodeKind::Motif) {
                            let deg = plan_data.meme_tag_degree.get(&n.id).copied().unwrap_or(1);
                            let idf = 1.0 / (std::f64::consts::E + deg as f64).ln();
                            w *= 2.0 * idf;
                        }
                        if req.seed_ids.contains(&n.id) {
                            w *= 8.0;
                        }
                        weighted_seeds.push((n.id.clone(), w));
                    }
                    weighted_seeds.sort_by(|a, b| a.0.cmp(&b.0));

                    for _ in 0..steps {
                        if findings_planned >= max_findings || weighted_seeds.is_empty() {
                            break;
                        }
                        let Some(chosen) = rng.weighted_pick(&weighted_seeds).cloned() else {
                            break;
                        };
                        weighted_seeds.retain(|(id, _)| id != &chosen);
                        if !visited_set.insert(chosen.clone()) {
                            continue;
                        }
                        visited_ids.push(chosen.clone());

                        let snap_ref = snapshot.clone();
                        let prof_clone = profiles.clone();
                        let act_ids = active_indices.clone();
                        let chosen_c = chosen.clone();
                        let patch = self.read_only(move |conn| {
                            let act_refs: Vec<&CompactArrowMeta> =
                                act_ids.iter().map(|&i| &snap_ref.arrows[i]).collect();
                            build_receptive_patch_in_conn(
                                conn,
                                &snap_ref,
                                CrawlerSpecies::Chiasma,
                                std::slice::from_ref(&chosen_c),
                                &prof_clone,
                                &act_refs,
                                budget,
                                now,
                            )
                        })?;
                        patches_inspected += 1;

                        let best_bridge = patch.ep_loop_nodes.first().cloned();
                        let mut finding = None;
                        if let Some(partner) = best_bridge {
                            let gate = PauseReleaseGate {
                                factors: vec![(partner.score, 0.45, 2.0)],
                                threshold: 0.45,
                            };
                            if gate.released() {
                                let label_a = patch
                                    .tad_nodes
                                    .first()
                                    .map(|n| n.excerpt.clone())
                                    .unwrap_or_else(|| chosen.clone());
                                let (summary, salience, used_model) = if let Some(ep) = llm_ep {
                                    llm_calls += 1;
                                    match try_llm_chiasma_hypothesis(
                                        ep,
                                        &label_a,
                                        &partner.excerpt,
                                        &patch,
                                        None,
                                    ) {
                                        Some((s, sal)) => (s, sal, Some(ep.model.clone())),
                                        None => (
                                            format!(
                                                "Unexplored cross-domain bridge (proximity {:.2}, graph distance >= 3) between \"{}\" and \"{}\".",
                                                partner.score,
                                                excerpt_clean(&label_a, 100),
                                                excerpt_clean(&partner.excerpt, 100)
                                            ),
                                            (0.55 + 0.35 * partner.score).clamp(0.55, 0.90),
                                            None,
                                        ),
                                    }
                                } else {
                                    (
                                        format!(
                                            "Unexplored cross-domain bridge (proximity {:.2}, graph distance >= 3) between \"{}\" and \"{}\".",
                                            partner.score,
                                            excerpt_clean(&label_a, 100),
                                            excerpt_clean(&partner.excerpt, 100)
                                        ),
                                        (0.55 + 0.35 * partner.score).clamp(0.55, 0.90),
                                        None,
                                    )
                                };
                                findings_planned += 1;
                                finding = Some(EmitCrawlerFindingRequest {
                                    species: "chiasma".into(),
                                    finding_kind: FindingKind::UnexploredRelation,
                                    salience,
                                    summary,
                                    anchor_ids: vec![chosen.clone(), partner.node_id.clone()],
                                    walk_path: patch.core_ids.clone(),
                                    suggested_edge: Some(SuggestedEdge {
                                        source_id: chosen.clone(),
                                        target_id: partner.node_id.clone(),
                                        role: ArrowRole::Associative,
                                        arrow_type: ArrowType::Synthesizes,
                                        rationale: "chiasma cross-domain synthesis bridge".into(),
                                    }),
                                    evidence_hash: patch.evidence_hash,
                                    peer_slice_id: None,
                                    model: used_model,
                                    extra_meta: Some(json!({
                                        "crossover_mode": "intra_memome",
                                        "proximity": partner.score,
                                    })),
                                });
                            }
                        }

                        let emitted_flag = finding.is_some();
                        planned_writes.push(PlannedWrite {
                            finding,
                            flags: vec![SetMemomeFlagRequest {
                                target_id: chosen.clone(),
                                species: Some("chiasma".into()),
                                mark_kind: Some(FlagMarkKind::Refractory),
                                polarity: FlagPolarity::Inhibit,
                                strength: Some(if emitted_flag { 2.5 } else { 1.5 }),
                                reason: Some("chiasma inspected dual-TAD locus".into()),
                                half_life_ms: Some(if emitted_flag {
                                    SEVENTY_TWO_HOURS_MS
                                } else {
                                    TWELVE_HOURS_MS
                                }),
                                ttl_ms: Some(if emitted_flag {
                                    SEVENTY_TWO_HOURS_MS * 3
                                } else {
                                    TWELVE_HOURS_MS * 3
                                }),
                                source: Some(FlagSource::Crawler),
                            }],
                        });
                    }
                }
                CrawlerSpecies::Eraser => unreachable!(),
            }

            // Commit planned findings + epigenetic flags in one clean transaction (unless dry_run).
            let mut findings_emitted = 0usize;
            let mut findings_deduplicated = 0usize;
            let mut flags_planted = 0usize;
            let mut finding_summaries = Vec::new();

            if dry_run {
                for pw in planned_writes {
                    flags_planted += pw.flags.len();
                    if let Some(f) = pw.finding {
                        finding_summaries.push(CrawlerFindingSummary {
                            species: f.species,
                            finding_kind: f.finding_kind,
                            salience: f.salience,
                            summary: f.summary,
                            anchor_ids: f.anchor_ids,
                            finding_node_id: None,
                            arrow_ids: Vec::new(),
                            peer_slice_id: f.peer_slice_id,
                            emitted: false,
                            deduplicated: false,
                        });
                    }
                }
            } else if !planned_writes.is_empty() {
                let ignore_cap = req.ignore_inbox_cap;
                let outcome = self.writer.write_value(move |tx| {
                    let mut f_emitted = 0usize;
                    let mut f_dedup = 0usize;
                    let mut fl_planted = 0usize;
                    let mut summaries = Vec::new();
                    for pw in planned_writes {
                        for flag_req in &pw.flags {
                            // Anti-echo-loop guard: a crawler may never self-promote!
                            if flag_req.source == Some(FlagSource::Crawler)
                                && flag_req.polarity == FlagPolarity::Promote
                                && flag_req.species.as_deref() == Some(species.as_str())
                            {
                                continue;
                            }
                            if set_memome_flag_in_tx(tx, flag_req, true).is_ok() {
                                fl_planted += 1;
                            }
                        }
                        if let Some(f_req) = pw.finding {
                            let res = emit_crawler_finding_with_cap_in_tx(tx, &f_req, ignore_cap)?;
                            if res.emitted {
                                f_emitted += 1;
                            } else if res.deduplicated {
                                f_dedup += 1;
                            }
                            summaries.push(CrawlerFindingSummary {
                                species: f_req.species,
                                finding_kind: f_req.finding_kind,
                                salience: f_req.salience,
                                summary: f_req.summary,
                                anchor_ids: f_req.anchor_ids,
                                finding_node_id: res.finding_node_id,
                                arrow_ids: res.arrow_ids,
                                peer_slice_id: f_req.peer_slice_id,
                                emitted: res.emitted,
                                deduplicated: res.deduplicated,
                            });
                        }
                    }
                    Ok((f_emitted, f_dedup, fl_planted, summaries))
                })?;
                findings_emitted = outcome.0;
                findings_deduplicated = outcome.1;
                flags_planted = outcome.2;
                finding_summaries = outcome.3;
            }

            total_findings_emitted += findings_emitted;
            total_flags_planted += flags_planted;
            species_reports.push(SpeciesCrawlReport {
                species: species.as_str().to_owned(),
                steps_executed: visited_ids.len(),
                patches_inspected,
                visited_ids,
                findings_emitted,
                findings_deduplicated,
                flags_planted,
                flags_pruned: 0,
                motifs_promoted: 0,
                llm_calls,
                paused_inbox_full: false,
                inbox_unread: species_unread.saturating_add(findings_emitted),
                findings: finding_summaries,
            });
        }

        Ok(CrawlReport {
            dry_run,
            ran_at: now,
            total_findings_emitted,
            total_flags_planted,
            species_reports,
        })
    }

    fn plan_repair_species(
        &self,
        snapshot: &TopologySnapshot,
        plan_data: &CrawlPlanningData,
        profiles: &BTreeMap<String, ResolvedBindingProfile>,
        steps: usize,
        max_findings: usize,
        now: i64,
    ) -> Result<(Vec<PlannedWrite>, Vec<String>), StoreError> {
        let mut degrees: Vec<usize> = plan_data.meme_tag_degree.values().copied().collect();
        degrees.sort_unstable();
        let hub_p99 = if degrees.len() >= 10 {
            degrees[(degrees.len() * 99) / 100].max(16)
        } else {
            usize::MAX
        };

        let prof_clone = profiles.clone();
        let meme_deg = plan_data.meme_tag_degree.clone();
        let snap_ref = snapshot.clone();
        self.read_only(move |conn| {
            let mut writes: Vec<PlannedWrite> = Vec::new();
            let mut visited: Vec<String> = Vec::new();
            let mut emitted_budget = 0usize;

            // 1. Filename-polluted `#meme`s & extreme super-hubs -> auto-insulate + flag.
            let mut stmt = conn.prepare(&format!(
                "SELECT n.id, n.content FROM nodes n \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE n.kind = 'meme' AND {READABLE_PREDICATE} \
                 ORDER BY n.created_at DESC, n.id ASC"
            ))?;
            let memes: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            for (mid, content) in memes {
                if visited.len() >= steps || emitted_budget >= max_findings {
                    break;
                }
                let prof = prof_clone.get(&mid).copied().unwrap_or_default();
                if prof.binding_mult <= 0.0 || prof.refractory < 0.5 {
                    continue;
                }
                let trimmed = content.trim();
                let deg = meme_deg.get(&mid).copied().unwrap_or(0);
                let is_polluted = trimmed.contains('/') || is_opaque_filename_meme(trimmed);
                let is_super_hub = deg >= hub_p99;
                if !is_polluted && !is_super_hub {
                    continue;
                }
                visited.push(mid.clone());
                let mut flags = vec![
                    SetMemomeFlagRequest {
                        target_id: mid.clone(),
                        species: Some("*".into()),
                        mark_kind: Some(FlagMarkKind::Insulator),
                        polarity: FlagPolarity::Inhibit,
                        strength: Some(4.0),
                        reason: Some(if is_polluted {
                            "repair insulated opaque filename/path #meme against patch bleed".into()
                        } else {
                            format!("repair insulated super-hub #meme (degree {deg}) against patch bleed")
                        }),
                        half_life_ms: None,
                        ttl_ms: None,
                        source: Some(FlagSource::System),
                    },
                    SetMemomeFlagRequest {
                        target_id: mid.clone(),
                        species: Some("repair".into()),
                        mark_kind: Some(FlagMarkKind::Refractory),
                        polarity: FlagPolarity::Inhibit,
                        strength: Some(2.5),
                        reason: Some("repair processed #meme hub".into()),
                        half_life_ms: Some(SEVENTY_TWO_HOURS_MS),
                        ttl_ms: Some(SEVENTY_TWO_HOURS_MS * 3),
                        source: Some(FlagSource::Crawler),
                    },
                ];
                let finding = if is_polluted {
                    emitted_budget += 1;
                    Some(EmitCrawlerFindingRequest {
                        species: "repair".into(),
                        finding_kind: FindingKind::GraphAnomaly,
                        salience: 0.78,
                        summary: format!(
                            "Filename/path `#meme` \"{}\" behaves like noisy satellite DNA — auto-insulated to prevent patch bleed; consider pruning or aliasing.",
                            excerpt_clean(trimmed, 100)
                        ),
                        anchor_ids: vec![mid.clone()],
                        walk_path: vec![mid.clone()],
                        suggested_edge: None,
                        evidence_hash: schema::sha256_hex(format!("polluted:{mid}:{deg}").as_bytes()),
                        peer_slice_id: None,
                        model: None,
                        extra_meta: None,
                    })
                } else {
                    None
                };
                writes.push(PlannedWrite { finding, flags: std::mem::take(&mut flags) });
            }

            // 2. Duplicate root documents (identical normalized content).
            if emitted_budget < max_findings && visited.len() < steps {
                let mut doc_stmt = conn.prepare(&format!(
                    "SELECT n.id, n.content FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'block' AND n.parent_id IS NULL AND {READABLE_PREDICATE} \
                     ORDER BY n.created_at, n.id"
                ))?;
                let docs: Vec<(String, String)> = doc_stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut by_hash: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
                for (id, content) in docs {
                    if snap_ref.readable_node_at(&id, now).is_none() {
                        continue;
                    }
                    let norm = content.split_whitespace().collect::<Vec<_>>().join(" ");
                    if norm.len() < 16 {
                        continue;
                    }
                    let h = schema::sha256_hex(norm.to_ascii_lowercase().as_bytes());
                    by_hash.entry(h).or_default().push((id, norm));
                }
                for (_, group) in by_hash {
                    if group.len() <= 1 || emitted_budget >= max_findings || visited.len() >= steps
                    {
                        continue;
                    }
                    let (a_id, a_txt) = &group[0];
                    let (b_id, _) = &group[1];
                    if prof_clone.get(b_id).map(|p| p.binding_mult).unwrap_or(1.0) <= 0.0 {
                        continue;
                    }
                    visited.push(b_id.clone());
                    emitted_budget += 1;
                    writes.push(PlannedWrite {
                        finding: Some(EmitCrawlerFindingRequest {
                            species: "repair".into(),
                            finding_kind: FindingKind::GraphAnomaly,
                            salience: 0.88,
                            summary: format!(
                                "Duplicate root document detected (2 identical copies of \"{}\") — splitting canon & PPR mass; consider promoting a `supersedes` edge.",
                                excerpt_clean(a_txt, 100)
                            ),
                            anchor_ids: vec![b_id.clone(), a_id.clone()],
                            walk_path: vec![b_id.clone(), a_id.clone()],
                            suggested_edge: Some(SuggestedEdge {
                                source_id: a_id.clone(),
                                target_id: b_id.clone(),
                                role: ArrowRole::Associative,
                                arrow_type: ArrowType::Supersedes,
                                rationale: "collapse duplicate root document copy".into(),
                            }),
                            evidence_hash: schema::sha256_hex(format!("dupdoc:{a_id}:{b_id}").as_bytes()),
                            peer_slice_id: None,
                            model: None,
                            extra_meta: None,
                        }),
                        flags: vec![SetMemomeFlagRequest {
                            target_id: b_id.clone(),
                            species: Some("repair".into()),
                            mark_kind: Some(FlagMarkKind::Refractory),
                            polarity: FlagPolarity::Inhibit,
                            strength: Some(2.5),
                            reason: Some("repair flagged duplicate root document".into()),
                            half_life_ms: Some(SEVENTY_TWO_HOURS_MS),
                            ttl_ms: Some(SEVENTY_TWO_HOURS_MS * 3),
                            source: Some(FlagSource::Crawler),
                        }],
                    });
                }
            }

            Ok((writes, visited))
        })
    }

    fn run_eraser_species(
        &self,
        dry_run: bool,
        now: i64,
    ) -> Result<SpeciesCrawlReport, StoreError> {
        if dry_run {
            let expired_cnt = self.read_only(move |conn| {
                let n: i64 = conn.query_row(
                    "SELECT count(*) FROM v8_memome_flags \
                     WHERE source <> 'human' AND expires_at IS NOT NULL AND expires_at <= ?1",
                    params![now],
                    |r| r.get(0),
                )?;
                Ok(n.max(0) as usize)
            })?;
            return Ok(SpeciesCrawlReport {
                species: "eraser".into(),
                steps_executed: 1,
                patches_inspected: 0,
                visited_ids: Vec::new(),
                findings_emitted: 0,
                findings_deduplicated: 0,
                flags_planted: 0,
                flags_pruned: expired_cnt,
                motifs_promoted: 0,
                llm_calls: 0,
                paused_inbox_full: false,
                inbox_unread: 0,
                findings: Vec::new(),
            });
        }

        let (pruned_flags, motifs_promoted) = self.writer.write_value(move |tx| {
            // 1. Prune expired & nearly-zero decayed automated flags (never touch persistent human flags).
            let mut pruned = tx.execute(
                "DELETE FROM v8_memome_flags \
                 WHERE source <> 'human' AND expires_at IS NOT NULL AND expires_at <= ?1",
                params![now],
            )?;
            let auto_flags: Vec<MemomeFlag> = {
                let mut stmt = tx.prepare(
                    "SELECT id, target_id, species, mark_kind, polarity, strength, source, reason, \
                            half_life_ms, expires_at, created_at, updated_at \
                     FROM v8_memome_flags WHERE source <> 'human'",
                )?;
                let rows = stmt.query_map([], |row| {
                    Ok(MemomeFlag {
                        id: row.get(0)?,
                        target_id: row.get(1)?,
                        species: row.get(2)?,
                        mark_kind: FlagMarkKind::parse(&row.get::<_, String>(3)?)
                            .unwrap_or(FlagMarkKind::Affinity),
                        polarity: FlagPolarity::parse(&row.get::<_, String>(4)?)
                            .unwrap_or(FlagPolarity::Inhibit),
                        strength: row.get(5)?,
                        source: FlagSource::parse(&row.get::<_, String>(6)?)
                            .unwrap_or(FlagSource::Crawler),
                        reason: row.get(7)?,
                        half_life_ms: row.get(8)?,
                        expires_at: row.get(9)?,
                        created_at: row.get(10)?,
                        updated_at: row.get(11)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut auto_promote_ids: Vec<String> = Vec::new();
            for f in &auto_flags {
                if flag_decay_factor(f, now) < 0.05 {
                    pruned += tx.execute("DELETE FROM v8_memome_flags WHERE id = ?1", params![f.id])?;
                } else if f.polarity == FlagPolarity::Promote
                    && matches!(f.mark_kind, FlagMarkKind::Affinity | FlagMarkKind::Accessibility)
                {
                    auto_promote_ids.push(f.id.clone());
                }
            }

            // 2. Homeostatic scaling: if > 15% of readable euchromatin carries automated promote
            //    flags, scale their strengths down by 0.75 so the memome never saturates.
            let readable_count: i64 = tx.query_row(
                "SELECT count(*) FROM v8_node_effective_visibility WHERE effective_visibility <> 'vault_only'",
                [],
                |r| r.get(0),
            )?;
            if readable_count > 10 && auto_promote_ids.len() * 100 > (readable_count as usize) * 15
            {
                for fid in auto_promote_ids {
                    tx.execute(
                        "UPDATE v8_memome_flags SET strength = MAX(0.1, strength * 0.75) WHERE id = ?1",
                        params![fid],
                    )?;
                }
            }

            // 3. Clear `poised` marks on targets whose `contradicts` edges are all retired/pruned.
            let poised_targets: Vec<(String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT id, target_id FROM v8_memome_flags \
                     WHERE source <> 'human' AND mark_kind = 'poised'",
                )?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for (fid, tid) in poised_targets {
                let active_contra: i64 = tx.query_row(
                    "SELECT count(*) FROM arrows \
                     WHERE (source_id = ?1 OR target_id = ?1) \
                       AND type = 'contradicts' AND status <> 'pruned' AND valid_until IS NULL",
                    params![tid],
                    |r| r.get(0),
                )?;
                if active_contra == 0 {
                    pruned += tx.execute("DELETE FROM v8_memome_flags WHERE id = ?1", params![fid])?;
                }
            }

            // 4. Run upgraded PMI + Relational CRM motif assembly.
            let promoted = promote_recurring_motifs_in_tx(tx, now)?;
            Ok((pruned, promoted.len()))
        })?;

        Ok(SpeciesCrawlReport {
            species: "eraser".into(),
            steps_executed: 1,
            patches_inspected: 0,
            visited_ids: Vec::new(),
            findings_emitted: 0,
            findings_deduplicated: 0,
            flags_planted: 0,
            flags_pruned: pruned_flags,
            motifs_promoted,
            llm_calls: 0,
            paused_inbox_full: false,
            inbox_unread: 0,
            findings: Vec::new(),
        })
    }
}

/// Align verified peer slices against open (non-inhibited) solo memosome loci by lexical stem +
/// vector proximity, returning unexplored 1-hop peer extensions ready for `chiasma` introductions.
type PeerCrossoverPlan = (String, String, String, String, f64, String);

fn plan_stacked_peer_crossover_in_conn(
    conn: &Connection,
    peer_filter: Option<&str>,
    profiles: &BTreeMap<String, ResolvedBindingProfile>,
    limit: usize,
) -> Result<Vec<PeerCrossoverPlan>, StoreError> {
    let peers = load_peer_slice_graphs_in_conn(conn, peer_filter)?;
    if peers.is_empty() {
        return Ok(Vec::new());
    }
    let (solo_nodes, _) = load_solo_memosome_inputs(conn)?;
    if solo_nodes.is_empty() {
        return Ok(Vec::new());
    }

    type PreparedSoloNode = (String, String, BTreeSet<String>, [f32; EMBEDDING_DIM], f64);
    let solo_prepared: Vec<PreparedSoloNode> = solo_nodes
        .into_iter()
        .filter_map(|(id, _, lbl)| {
            let prof = profiles.get(&id).copied().unwrap_or_default();
            if prof.binding_mult <= 0.0 || prof.refractory < 0.4 {
                return None;
            }
            let stems = normalized_stems(&lbl);
            // Match `p_vec = hash_embedding_384(pcontent)` in the identical `fnv1a-384-v1` space.
            let vec = hash_embedding_384(&lbl);
            Some((id, lbl, stems, vec, prof.binding_mult))
        })
        .collect();
    let solo_label_set: BTreeSet<String> = solo_prepared
        .iter()
        .map(|(_, lbl, _, _, _)| lbl.trim().to_ascii_lowercase())
        .collect();

    let mut out = Vec::new();
    for peer in peers {
        let mut peer_adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (s, t, _) in &peer.edges {
            peer_adj.entry(s.as_str()).or_default().push(t.as_str());
            peer_adj.entry(t.as_str()).or_default().push(s.as_str());
        }

        let mut scored: Vec<(f64, PeerCrossoverPlan)> = Vec::new();
        for (pid, (pkind, pcontent)) in &peer.nodes {
            if !matches!(pkind.as_str(), "meme" | "motif" | "block") {
                continue;
            }
            let p_stems = normalized_stems(pcontent);
            let p_vec = hash_embedding_384(pcontent);
            for (sid, slbl, s_stems, s_vec, bind) in &solo_prepared {
                let lex = stem_jaccard(s_stems, &p_stems);
                let vec_sim = cosine_similarity(s_vec, &p_vec).max(0.0);
                let prox = (0.55 * lex + 0.45 * vec_sim).clamp(0.0, 1.0);
                if prox < 0.42 {
                    continue;
                }
                // Look for an unexplored 1-hop neighbor in the peer's memosome that does NOT
                // already exist in the solo memome!
                let ext_label = peer_adj
                    .get(pid.as_str())
                    .and_then(|nbrs| {
                        nbrs.iter().find_map(|&nid| {
                            let (_, nc) = peer.nodes.get(nid)?;
                            if !solo_label_set.contains(&nc.trim().to_ascii_lowercase()) {
                                Some(nc.clone())
                            } else {
                                None
                            }
                        })
                    })
                    .unwrap_or_else(|| pcontent.clone());
                if solo_label_set.contains(&ext_label.trim().to_ascii_lowercase()) {
                    continue;
                }
                let ev_hash = schema::sha256_hex(
                    format!("peer_xover:{}:{}:{}:{}", peer.slice_id, sid, pid, ext_label)
                        .as_bytes(),
                );
                scored.push((
                    prox * bind.sqrt(),
                    (
                        sid.clone(),
                        slbl.clone(),
                        peer.slice_id.clone(),
                        ext_label,
                        prox,
                        ev_hash,
                    ),
                ));
            }
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1 .0.cmp(&b.1 .0)));
        let mut used_solo = BTreeSet::new();
        for (_, plan) in scored {
            if out.len() >= limit {
                break;
            }
            if used_solo.insert(plan.0.clone()) {
                out.push(plan);
            }
        }
    }
    Ok(out)
}
