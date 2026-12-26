//! Non-Destructive Epistemic Briefs (`get_topic_brief`, `SPEC.md` §5.3 & §10.2 Tool #12, `WP-U4`).
//!
//! Folds a topic neighborhood in one read-only `ReaderPool` pass into a witness-cited structured
//! brief (`live_canon`, `open_tensions`, `peer_fault_lines`, `negative_space_signals`,
//! `pivot_trail`, `voice_and_posture`, plus a `subgraph_watermark`-gated `compilation.distills`
//! cache)—providing O(1) agent context efficiency with zero destructive overwrites of human canon.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::StoreError;

use super::mcp_tools::{McpToolError, SuperpositionRequest};
use super::model::{ArrowRole, ArrowStatus, ArrowType, AuthorRole, Node, NodeKind};
use super::posture::{normalize_optional_model_id, ModelAiPosture};
use super::retrieval::{SearchFieldRequest, TopologyLens, TopologySnapshot, WalkArrowsRequest};
use super::signing::canonicalize_jcs;
use super::{now_ms, row_to_node, Vault, NODE_COLUMNS};

/// Input to `get_topic_brief` (`SPEC.md` §5.3, §10.2 Tool #12).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TopicBriefRequest {
    pub query: String,
    #[serde(default)]
    pub slice_id: Option<String>,
    #[serde(default)]
    pub peer_slice_id: Option<String>,
    #[serde(default)]
    pub lens: Option<TopologyLens>,
    #[serde(default)]
    pub as_of: Option<i64>,
    #[serde(default)]
    pub max_canon: Option<usize>,
    #[serde(default)]
    pub model: Option<String>,
}

/// Optional watermark-validated `compilation.distills` summary node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedDistillation {
    pub node_id: String,
    pub author_role: AuthorRole,
    pub content: String,
    pub subgraph_watermark: String,
    pub created_at: i64,
}

/// One concise hydrated ancestor entry in [`BriefCanonItem::superseded_lineage`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefSupersededItem {
    pub node_id: String,
    pub content: String,
    pub created_at: i64,
}

/// One active canon claim in [`TopicBrief::live_canon`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BriefCanonItem {
    pub node_id: String,
    pub kind: NodeKind,
    pub author_role: AuthorRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_label: Option<String>,
    #[serde(default)]
    pub traced: bool,
    pub parent_id: Option<String>,
    pub content: String,
    pub score: f64,
    pub superseded_ancestors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub superseded_lineage: Vec<BriefSupersededItem>,
    pub created_at: i64,
}

/// One typed argumentative or diachronic relation incident on a [`BriefMemeItem`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefMemeRelation {
    pub direction: String,
    pub relation: String,
    pub peer_meme_id: String,
    pub peer_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

/// One unresolved `associative.contradicts` pair in [`TopicBrief::open_tensions`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefTensionItem {
    pub arrow_id: String,
    pub source_id: String,
    pub target_id: String,
    pub source_excerpt: String,
    pub target_excerpt: String,
    pub status: ArrowStatus,
    pub rationale: Option<String>,
}

/// One active `#meme` or `motif` hub (with optional structural `formula`, plain-English
/// `definition`, verbatim `quote_glosses`, and linked `equivalent_memes`) in
/// [`TopicBrief::active_memes`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefMemeItem {
    pub meme_id: String,
    pub kind: NodeKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formula: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    #[serde(default)]
    pub grounding: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quote_glosses: Vec<super::protocol::MemeQuoteGloss>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub equivalent_memes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub argument_relations: Vec<BriefMemeRelation>,
    pub canon_hits: i64,
    pub ghost_hits: i64,
}

/// One high-`ghost_hits` `#meme` or `motif` anchor in [`BriefNegativeSpace`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefGhostMeme {
    pub meme_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formula: Option<String>,
    pub ghost_hits: i64,
    pub canon_hits: i64,
}

/// One harvested preference contrast in [`BriefNegativeSpace`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BriefDpoContrast {
    pub pair_id: String,
    pub subject_id: String,
    pub signal_source: String,
    pub preferred_text: String,
    pub rejected_text: String,
    pub weight: f64,
}

/// Negative-space signals intersecting the topic neighborhood.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BriefNegativeSpace {
    pub ghost_memes: Vec<BriefGhostMeme>,
    pub dpo_contrasts: Vec<BriefDpoContrast>,
}

/// One `associative.supersedes` pivot step in [`TopicBrief::pivot_trail`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefPivotItem {
    pub arrow_id: String,
    pub newer_node_id: String,
    pub superseded_node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_excerpt: Option<String>,
    pub valid_from: i64,
    pub gloss_summary: Option<String>,
}

/// Pinned voice rules and per-model posture constraints for the calling agent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BriefVoiceAndPosture {
    pub taste_watermark: Option<String>,
    pub pinned_rules: Vec<String>,
    pub model_posture: Option<ModelAiPosture>,
}

/// Structured, witness-cited epistemic brief (`SPEC.md` §5.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TopicBrief {
    pub query: String,
    pub abstained: bool,
    pub slice_id: String,
    pub peer_slice_id: Option<String>,
    pub lens: String,
    pub as_of: i64,
    pub subgraph_watermark: String,
    pub cached_distillation: Option<CachedDistillation>,
    pub live_canon: Vec<BriefCanonItem>,
    #[serde(default)]
    pub active_memes: Vec<BriefMemeItem>,
    pub open_tensions: Vec<BriefTensionItem>,
    pub peer_fault_lines: Vec<Value>,
    pub unbacked_claims: Vec<String>,
    pub negative_space_signals: BriefNegativeSpace,
    pub pivot_trail: Vec<BriefPivotItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chronology_findings: Vec<super::routing::ChronologyFinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompt_quotes: Vec<super::credo_prompts::PromptQuoteHit>,
    /// Unread/surfaced salient crawler findings anchored to nodes/memes in this topic region.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subconscious_inbox: Vec<super::memome::RegionInboxItem>,
    pub voice_and_posture: BriefVoiceAndPosture,
}

fn excerpt(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let head: String = trimmed.chars().take(max_chars).collect();
    format!("{head}…")
}

/// Walk active `supersedes` pointers (`old -> newer`) deterministically without looping on cycles.
fn resolve_terminal_successor(
    start_id: &str,
    replaced_by: &BTreeMap<String, String>,
) -> (String, Vec<String>) {
    let mut cur = start_id.to_owned();
    let mut ancestors = Vec::new();
    let mut visited = BTreeSet::new();
    visited.insert(cur.clone());
    while let Some(newer) = replaced_by.get(&cur) {
        if !visited.insert(newer.clone()) {
            break;
        }
        ancestors.push(cur);
        cur = newer.clone();
    }
    (cur, ancestors)
}

const MAX_SUPERSEDES_WALK_DEPTH: usize = 16;

type SupersedesTargetEntry = (String, i64, String);
type PivotEdgeTuple = (i64, String, String, String);

/// Walk `supersedes` pointers backward from `terminal_id` (`newer -> older`) via cycle-safe
/// depth-bounded BFS so direct hits on terminal node `C` in `A <- B <- C` collect ALL transitive
/// readable ancestors `[B, A]` and pivots `C -> B`, `B -> A`.
fn collect_superseded_ancestors_bfs(
    terminal_id: &str,
    supersedes_targets: &BTreeMap<String, Vec<SupersedesTargetEntry>>,
) -> (Vec<String>, Vec<PivotEdgeTuple>) {
    let mut ancestors: Vec<String> = Vec::new();
    let mut pivots: Vec<PivotEdgeTuple> = Vec::new();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    visited.insert(terminal_id.to_owned());
    queue.push_back((terminal_id.to_owned(), 0));
    while let Some((cur, depth)) = queue.pop_front() {
        if depth >= MAX_SUPERSEDES_WALK_DEPTH {
            continue;
        }
        if let Some(children) = supersedes_targets.get(&cur) {
            for (old_id, vf, aid) in children {
                pivots.push((*vf, aid.clone(), cur.clone(), old_id.clone()));
                if visited.insert(old_id.clone()) {
                    ancestors.push(old_id.clone());
                    queue.push_back((old_id.clone(), depth + 1));
                }
            }
        }
    }
    (ancestors, pivots)
}

fn load_voice_and_posture_in_conn(
    conn: &Connection,
    model: Option<&str>,
) -> Result<BriefVoiceAndPosture, StoreError> {
    let has_rules: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'taste_rules'",
        [],
        |r| r.get(0),
    )?;
    let pinned_rules = if has_rules > 0 {
        let mut stmt = conn.prepare(
            "SELECT polarity, instruction FROM taste_rules \
             WHERE active = 1 AND scope = 'global' ORDER BY created_at, rule_id LIMIT 24",
        )?;
        let rows = stmt.query_map([], |r| {
            let pol: String = r.get(0)?;
            let instr: String = r.get(1)?;
            Ok(format!("[{pol}] {instr}"))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };

    let has_snaps: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'taste_snapshots'",
        [],
        |r| r.get(0),
    )?;
    let taste_watermark = if has_snaps > 0 {
        conn.query_row(
            "SELECT corpus_watermark FROM taste_snapshots \
             WHERE scope = 'global' ORDER BY created_at DESC LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    } else {
        None
    };

    let model_posture = if let Some(m) = model {
        let eff = super::posture::resolve_effective_model_policy_in(
            conn,
            crate::lineage::ActiveProfile::Revising,
            m,
        )?;
        eff.empirical_posture
    } else {
        None
    };

    Ok(BriefVoiceAndPosture {
        taste_watermark,
        pinned_rules,
        model_posture,
    })
}

fn hydrate_nodes_map(
    conn: &Connection,
    ids: &BTreeSet<String>,
) -> Result<BTreeMap<String, Node>, StoreError> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let placeholders = (1..=ids.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("SELECT {NODE_COLUMNS} FROM nodes WHERE id IN ({placeholders})");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(ids.iter()), row_to_node)?;
    let mut out = BTreeMap::new();
    for row in rows {
        let node = row?;
        out.insert(node.id.clone(), node);
    }
    Ok(out)
}

fn compute_subgraph_watermark(
    node_ids: &BTreeSet<String>,
    arrow_ids: &BTreeSet<String>,
    taste_watermark: Option<&str>,
) -> String {
    let payload = json!({
        "nodes": node_ids.iter().collect::<Vec<_>>(),
        "arrows": arrow_ids.iter().collect::<Vec<_>>(),
        "taste_watermark": taste_watermark.unwrap_or(""),
    });
    let canonical = canonicalize_jcs(&payload);
    format!("sha256:{}", super::schema::sha256_hex(canonical.as_bytes()))
}

fn find_valid_cached_distillation(
    conn: &Connection,
    anchor_ids: &BTreeSet<String>,
    expected_watermark: &str,
    as_of: i64,
    snapshot: &TopologySnapshot,
) -> Result<Option<CachedDistillation>, StoreError> {
    if anchor_ids.is_empty() {
        return Ok(None);
    }
    let mut candidate_distill_ids: Vec<(String, i64)> = Vec::new();
    for arrow in &snapshot.arrows {
        if arrow.role == ArrowRole::Compilation
            && arrow.arrow_type == ArrowType::Distills
            && arrow.status != ArrowStatus::Pruned
            && arrow.valid_from <= as_of
            && arrow.valid_until.is_none_or(|u| u > as_of)
            && anchor_ids.contains(&arrow.target_id)
        {
            if let Some(src_meta) = snapshot.readable_node_at(&arrow.source_id, as_of) {
                candidate_distill_ids.push((src_meta.id.clone(), arrow.created_at));
            }
        }
    }
    candidate_distill_ids.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    for (nid, _) in candidate_distill_ids {
        let row: Option<(String, String, String, i64)> = conn
            .query_row(
                "SELECT author_role, content, meta_json, created_at FROM nodes WHERE id = ?1",
                params![nid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        if let Some((role_raw, content, meta_json, created_at)) = row {
            if let Ok(meta) = serde_json::from_str::<Value>(&meta_json) {
                if meta.get("subgraph_watermark").and_then(Value::as_str)
                    == Some(expected_watermark)
                {
                    let author_role =
                        AuthorRole::from_stored(&role_raw).map_err(super::stored_err)?;
                    return Ok(Some(CachedDistillation {
                        node_id: nid,
                        author_role,
                        content,
                        subgraph_watermark: expected_watermark.to_owned(),
                        created_at,
                    }));
                }
            }
        }
    }
    Ok(None)
}

impl Vault {
    /// Fold a topic neighborhood in one read-only pass into a witness-cited [`TopicBrief`] (`WP-U4`).
    pub fn get_topic_brief(&self, request: TopicBriefRequest) -> Result<TopicBrief, McpToolError> {
        let query = request.query.trim().to_owned();
        if query.is_empty() || query.chars().count() > 4096 {
            return Err(StoreError::InvalidInput(
                "query must be 1..=4096 non-whitespace characters".into(),
            )
            .into());
        }
        let slice_id = request
            .slice_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("solo")
            .to_owned();
        if slice_id != "solo" {
            return Err(McpToolError::SliceUnavailable);
        }
        let peer_slice_id = request
            .peer_slice_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let max_canon = request.max_canon.unwrap_or(5).clamp(1, 20);
        let lens = request.lens.unwrap_or_default();
        let as_of = request.as_of.unwrap_or_else(now_ms);
        let clean_model = normalize_optional_model_id(request.model.as_deref())?;

        // Validate optional `peer_slice_id` up-front if specified.
        let mut peer_fault_lines: Vec<Value> = Vec::new();
        if let Some(ref peer_slice) = peer_slice_id {
            let sup = self.compute_superposition(SuperpositionRequest {
                slice_a: "solo".into(),
                slice_b: Some(peer_slice.clone()),
                seed_meme: None,
                time_window: None,
            })?;
            if let Ok(sup_val) = serde_json::to_value(&sup) {
                if let Some(fl) = sup_val
                    .get("cross_slice_diff")
                    .and_then(|d| d.get("fault_lines"))
                    .or_else(|| sup_val.get("fault_lines"))
                    .and_then(Value::as_array)
                {
                    peer_fault_lines = fl.iter().take(8).cloned().collect();
                }
            }
        }

        let search = self.search_field(SearchFieldRequest {
            query: query.clone(),
            kinds: None,
            as_of: Some(as_of),
            min_score: Some(0.05),
            limit: Some(16),
            query_embedding: None,
        })?;

        if search.items.is_empty() {
            let m_clone = clean_model.clone();
            let voice = self
                .read_only(move |conn| load_voice_and_posture_in_conn(conn, m_clone.as_deref()))?;
            let wm = compute_subgraph_watermark(
                &BTreeSet::new(),
                &BTreeSet::new(),
                voice.taste_watermark.as_deref(),
            );
            return Ok(TopicBrief {
                query,
                abstained: true,
                slice_id,
                peer_slice_id,
                lens: lens.as_str().to_owned(),
                as_of,
                subgraph_watermark: wm,
                cached_distillation: None,
                live_canon: Vec::new(),
                active_memes: Vec::new(),
                open_tensions: Vec::new(),
                peer_fault_lines,
                unbacked_claims: Vec::new(),
                negative_space_signals: BriefNegativeSpace::default(),
                pivot_trail: Vec::new(),
                chronology_findings: Vec::new(),
                prompt_quotes: Vec::new(),
                subconscious_inbox: Vec::new(),
                voice_and_posture: voice,
            });
        }

        let seed_ids: Vec<String> = search
            .items
            .iter()
            .take(12)
            .map(|h| h.node.id.clone())
            .collect();
        let search_scores: BTreeMap<String, f64> = search
            .items
            .iter()
            .map(|h| (h.node.id.clone(), h.score))
            .collect();

        let walk = self.walk_arrows(WalkArrowsRequest {
            seed_ids: seed_ids.clone(),
            roles: Some(vec![
                ArrowRole::Causal,
                ArrowRole::Structural,
                ArrowRole::Associative,
                ArrowRole::Preference,
            ]),
            types: None,
            lens: Some(lens),
            as_of: Some(as_of),
            min_score: Some(0.005),
            limit: Some(48),
        })?;

        let snapshot = self.topology_snapshot()?;
        let mut neighborhood_ids: BTreeSet<String> =
            walk.nodes.iter().map(|w| w.node.id.clone()).collect();
        neighborhood_ids.extend(seed_ids.iter().cloned());

        // Map canon `supersedes` arrows (`newer -> old` means `old` is replaced by `newer`).
        // Proposed supersedes arrows must never retire or substitute human canon until canonized.
        // Note: when `C` supersedes `B`, Stet retires `B`'s outgoing arrows (`valid_until = C.valid_from`),
        // including `B -> A`. Historical canon `supersedes` facts (`valid_from <= as_of`) remain
        // transitive so `A -> B -> C` collapses all the way to terminal `C`.
        let mut replaced_by: BTreeMap<String, (String, i64, String)> = BTreeMap::new();
        for arrow in &snapshot.arrows {
            if arrow.role == ArrowRole::Associative
                && arrow.arrow_type == ArrowType::Supersedes
                && arrow.status == ArrowStatus::Canon
                && arrow.valid_from <= as_of
                && snapshot.readable_node_at(&arrow.source_id, as_of).is_some()
                && snapshot.readable_node_at(&arrow.target_id, as_of).is_some()
            {
                let take = match replaced_by.get(&arrow.target_id) {
                    None => true,
                    Some((_, prev_ts, _)) => arrow.valid_from >= *prev_ts,
                };
                if take {
                    replaced_by.insert(
                        arrow.target_id.clone(),
                        (arrow.source_id.clone(), arrow.valid_from, arrow.id.clone()),
                    );
                }
            }
        }
        let simple_replaced_by: BTreeMap<String, String> = replaced_by
            .iter()
            .map(|(old, (newer, _, _))| (old.clone(), newer.clone()))
            .collect();
        let mut supersedes_targets: BTreeMap<String, Vec<(String, i64, String)>> = BTreeMap::new();
        for (old_id, (new_id, vf, aid)) in &replaced_by {
            supersedes_targets.entry(new_id.clone()).or_default().push((
                old_id.clone(),
                *vf,
                aid.clone(),
            ));
        }
        for targets in supersedes_targets.values_mut() {
            targets.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        }

        // Collect allDistills source node IDs so cached `compilation.distills` nodes never enter
        // `live_canon` or mutate `subgraph_watermark` when attached/refreshed!
        let distill_source_ids: BTreeSet<String> = snapshot
            .arrows
            .iter()
            .filter(|a| {
                a.role == ArrowRole::Compilation
                    && a.arrow_type == ArrowType::Distills
                    && a.status != ArrowStatus::Pruned
            })
            .map(|a| a.source_id.clone())
            .collect();

        // Collect all neighborhood + terminal successor + superseded ancestor IDs + meme hubs.
        let mut relevant_memes: BTreeSet<String> = BTreeSet::new();
        for nid in &neighborhood_ids {
            if let Some(meta) = snapshot.readable_node_at(nid, as_of) {
                if matches!(meta.kind, NodeKind::Meme | NodeKind::Motif) {
                    relevant_memes.insert(nid.clone());
                }
            }
        }

        let mut active_subgraph_arrows: BTreeSet<String> = BTreeSet::new();
        let mut raw_tension_arrows: Vec<(String, String, String, ArrowStatus)> = Vec::new();
        let mut meme_hit_totals: BTreeMap<String, (i64, i64)> = BTreeMap::new();
        let mut meme_vault_degree: BTreeMap<String, usize> = BTreeMap::new();

        // Precompute vault-wide `#meme` `tagged_with` degrees so `live_canon` and `open_tensions`
        // scoping can distinguish specific topic memes from generic super-hubs (`#scar`, `#note`,
        // `#draft`). Any `#meme` with degree > `SPECIFIC_MEME_MAX_DEGREE` that was NOT directly
        // matched as a query seed is treated as a generic super-hub and blocked from bridging
        // unrelated nodes into `live_canon` or `open_tensions`.
        const SPECIFIC_MEME_MAX_DEGREE: usize = 12;
        for arrow in &snapshot.arrows {
            if arrow.status == ArrowStatus::Pruned
                || arrow.valid_from > as_of
                || arrow.valid_until.is_some_and(|u| u <= as_of)
            {
                continue;
            }
            if arrow.role == ArrowRole::Associative
                && arrow.arrow_type == ArrowType::TaggedWith
                && snapshot.readable_node_at(&arrow.source_id, as_of).is_some()
                && snapshot.readable_node_at(&arrow.target_id, as_of).is_some()
            {
                *meme_vault_degree
                    .entry(arrow.target_id.clone())
                    .or_insert(0) += 1;
            }
        }
        let seed_set: BTreeSet<String> = seed_ids.iter().cloned().collect();
        let super_hub_memes: BTreeSet<String> = meme_vault_degree
            .iter()
            .filter(|(mid, &deg)| deg > SPECIFIC_MEME_MAX_DEGREE && !seed_set.contains(*mid))
            .map(|(mid, _)| mid.clone())
            .collect();

        // Compute `topic_core_ids`: nodes in `neighborhood_ids` reachable from `seed_set` without
        // bridging through generic `super_hub_memes` or chaining across `contradicts`/`rejects`.
        let mut core_adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for arrow in &snapshot.arrows {
            if arrow.status == ArrowStatus::Pruned
                || arrow.valid_from > as_of
                || arrow.valid_until.is_some_and(|u| u <= as_of)
            {
                continue;
            }
            if arrow.role == ArrowRole::Compilation && arrow.arrow_type == ArrowType::Distills {
                continue;
            }
            if distill_source_ids.contains(&arrow.source_id)
                || distill_source_ids.contains(&arrow.target_id)
            {
                continue;
            }
            if matches!(
                arrow.arrow_type,
                ArrowType::Contradicts | ArrowType::Rejects
            ) {
                continue;
            }
            if arrow.role == ArrowRole::Associative
                && arrow.arrow_type == ArrowType::TaggedWith
                && super_hub_memes.contains(&arrow.target_id)
            {
                continue;
            }
            if !neighborhood_ids.contains(&arrow.source_id)
                || !neighborhood_ids.contains(&arrow.target_id)
            {
                continue;
            }
            if snapshot.readable_node_at(&arrow.source_id, as_of).is_none()
                || snapshot.readable_node_at(&arrow.target_id, as_of).is_none()
            {
                continue;
            }
            core_adj
                .entry(arrow.source_id.clone())
                .or_default()
                .push(arrow.target_id.clone());
            core_adj
                .entry(arrow.target_id.clone())
                .or_default()
                .push(arrow.source_id.clone());
        }
        let mut topic_core_ids: BTreeSet<String> = seed_set.clone();
        let mut bfs: VecDeque<String> = seed_set.iter().cloned().collect();
        while let Some(cur) = bfs.pop_front() {
            if let Some(neighbors) = core_adj.get(&cur) {
                for next in neighbors {
                    if topic_core_ids.insert(next.clone()) {
                        bfs.push_back(next.clone());
                    }
                }
            }
        }

        let mut counted_tag_arrows: BTreeSet<String> = BTreeSet::new();
        for arrow in &snapshot.arrows {
            if arrow.status == ArrowStatus::Pruned
                || arrow.valid_from > as_of
                || arrow.valid_until.is_some_and(|u| u <= as_of)
            {
                continue;
            }
            if arrow.role == ArrowRole::Compilation && arrow.arrow_type == ArrowType::Distills {
                continue;
            }
            if distill_source_ids.contains(&arrow.source_id)
                || distill_source_ids.contains(&arrow.target_id)
            {
                continue;
            }
            let touches = neighborhood_ids.contains(&arrow.source_id)
                || neighborhood_ids.contains(&arrow.target_id);
            if !touches {
                continue;
            }
            if snapshot.readable_node_at(&arrow.source_id, as_of).is_none()
                || snapshot.readable_node_at(&arrow.target_id, as_of).is_none()
            {
                continue;
            }
            active_subgraph_arrows.insert(arrow.id.clone());

            if arrow.role == ArrowRole::Associative && arrow.arrow_type == ArrowType::TaggedWith {
                if let Some(m) = snapshot.readable_node_at(&arrow.target_id, as_of) {
                    if matches!(m.kind, NodeKind::Meme | NodeKind::Motif) {
                        relevant_memes.insert(m.id.clone());
                        if counted_tag_arrows.insert(arrow.id.clone()) {
                            let entry = meme_hit_totals.entry(m.id.clone()).or_insert((0, 0));
                            entry.0 += arrow.canon_hits;
                            entry.1 += arrow.ghost_hits;
                        }
                    }
                }
            }
            if arrow.role == ArrowRole::Associative && arrow.arrow_type == ArrowType::Contradicts {
                raw_tension_arrows.push((
                    arrow.id.clone(),
                    arrow.source_id.clone(),
                    arrow.target_id.clone(),
                    arrow.status,
                ));
            }
        }

        // Also tally total `canon_hits`/`ghost_hits` across the vault for each `relevant_meme`
        // so ghost ruts and vault-wide recurrences on a matched `#meme` sum accurately across all
        // distinct active arrows, even when a tagged node itself isn't in `walk`.
        for arrow in &snapshot.arrows {
            if arrow.status == ArrowStatus::Pruned
                || arrow.valid_from > as_of
                || arrow.valid_until.is_some_and(|u| u <= as_of)
            {
                continue;
            }
            if arrow.role == ArrowRole::Associative
                && arrow.arrow_type == ArrowType::TaggedWith
                && relevant_memes.contains(&arrow.target_id)
                && snapshot.readable_node_at(&arrow.source_id, as_of).is_some()
                && counted_tag_arrows.insert(arrow.id.clone())
            {
                let entry = meme_hit_totals
                    .entry(arrow.target_id.clone())
                    .or_insert((0, 0));
                entry.0 += arrow.canon_hits;
                entry.1 += arrow.ghost_hits;
            }
        }

        // Rank candidate `live_canon` nodes (walking forward through `supersedes` chains!).
        let mut ranked_candidates: Vec<(String, f64, Vec<String>)> = Vec::new();
        let mut seen_terminals: BTreeSet<String> = BTreeSet::new();
        let mut pivot_pairs: BTreeSet<(i64, String, String, String)> = BTreeSet::new();

        let mut raw_ranked: Vec<(String, f64)> = walk
            .nodes
            .iter()
            .filter(|w| w.stance != "contested")
            .map(|w| {
                let boost = search_scores.get(&w.node.id).copied().unwrap_or(0.0);
                (w.node.id.clone(), w.score + 0.5 * boost)
            })
            .collect();
        for hit in &search.items {
            if !raw_ranked.iter().any(|(id, _)| id == &hit.node.id) {
                raw_ranked.push((hit.node.id.clone(), 0.5 * hit.score));
            }
        }
        raw_ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let candidate_pool_limit = (max_canon * 4).max(32);

        for (cand_id, score) in raw_ranked {
            // Never promote nodes reached *only* by bleeding through a generic super-hub `#meme`.
            if !topic_core_ids.contains(&cand_id) {
                continue;
            }
            let (terminal_id, chain_ancestors) =
                resolve_terminal_successor(&cand_id, &simple_replaced_by);
            let Some(meta) = snapshot.readable_node_at(&terminal_id, as_of) else {
                continue;
            };
            if distill_source_ids.contains(&terminal_id) {
                continue;
            }
            if !matches!(
                meta.kind,
                NodeKind::Block | NodeKind::TurnUser | NodeKind::TurnAssistant | NodeKind::Span
            ) {
                continue;
            }
            if !matches!(
                meta.author_role,
                AuthorRole::Human | AuthorRole::HumanAcceptedAi
            ) {
                continue;
            }
            let (bfs_ancestors, bfs_pivots) =
                collect_superseded_ancestors_bfs(&terminal_id, &supersedes_targets);
            // Record any `supersedes` edges traversed along the forward chain AND all transitive
            // readable backward hops from an eligible `terminal_id` (`C -> B -> A`).
            let mut full_chain = chain_ancestors.clone();
            full_chain.push(terminal_id.clone());
            for win in full_chain.windows(2) {
                let old_id = &win[0];
                let new_id = &win[1];
                if let Some((_, vf, aid)) = replaced_by.get(old_id) {
                    pivot_pairs.insert((*vf, aid.clone(), new_id.clone(), old_id.clone()));
                    active_subgraph_arrows.insert(aid.clone());
                }
            }
            for (vf, aid, new_id, old_id) in bfs_pivots {
                pivot_pairs.insert((vf, aid.clone(), new_id, old_id));
                active_subgraph_arrows.insert(aid);
            }
            if seen_terminals.insert(terminal_id.clone()) {
                let mut prior_ids: Vec<String> = bfs_ancestors;
                for anc in chain_ancestors {
                    if !prior_ids.contains(&anc) {
                        prior_ids.push(anc);
                    }
                }
                ranked_candidates.push((terminal_id, score, prior_ids));
                if ranked_candidates.len() >= candidate_pool_limit {
                    break;
                }
            }
        }

        // Scope `open_tensions`: at least one endpoint must be a query seed, a `live_canon` node
        // (or its superseded ancestor), or share a specific (non-super-hub) `#meme` with the
        // query seeds. Prevents generic super-hubs from leaking unrelated contradictions.
        let mut seed_specific_memes: BTreeSet<String> = BTreeSet::new();
        for sid in &seed_ids {
            if let Some(meta) = snapshot.readable_node_at(sid, as_of) {
                if matches!(meta.kind, NodeKind::Meme | NodeKind::Motif)
                    && meme_vault_degree.get(sid).copied().unwrap_or(0) <= SPECIFIC_MEME_MAX_DEGREE
                {
                    seed_specific_memes.insert(sid.clone());
                }
            }
        }
        for arrow in &snapshot.arrows {
            if arrow.status == ArrowStatus::Pruned
                || arrow.valid_from > as_of
                || arrow.valid_until.is_some_and(|u| u <= as_of)
            {
                continue;
            }
            if arrow.role == ArrowRole::Associative
                && arrow.arrow_type == ArrowType::TaggedWith
                && seed_set.contains(&arrow.source_id)
                && meme_vault_degree
                    .get(&arrow.target_id)
                    .copied()
                    .unwrap_or(0)
                    <= SPECIFIC_MEME_MAX_DEGREE
            {
                seed_specific_memes.insert(arrow.target_id.clone());
            }
        }

        let mut scoped_tension_anchors: BTreeSet<String> = seed_set;
        scoped_tension_anchors.extend(seed_specific_memes.iter().cloned());
        for (tid, _, anc) in &ranked_candidates {
            scoped_tension_anchors.insert(tid.clone());
            scoped_tension_anchors.extend(anc.iter().cloned());
        }
        if !seed_specific_memes.is_empty() {
            for arrow in &snapshot.arrows {
                if arrow.status == ArrowStatus::Pruned
                    || arrow.valid_from > as_of
                    || arrow.valid_until.is_some_and(|u| u <= as_of)
                {
                    continue;
                }
                if arrow.role == ArrowRole::Associative
                    && arrow.arrow_type == ArrowType::TaggedWith
                    && seed_specific_memes.contains(&arrow.target_id)
                    && snapshot.readable_node_at(&arrow.source_id, as_of).is_some()
                {
                    scoped_tension_anchors.insert(arrow.source_id.clone());
                }
            }
        }

        let tension_arrows: Vec<(String, String, String, ArrowStatus)> = raw_tension_arrows
            .into_iter()
            .filter(|(_, src, dst, _)| {
                scoped_tension_anchors.contains(src) || scoped_tension_anchors.contains(dst)
            })
            .collect();

        let mut ids_to_hydrate: BTreeSet<String> = neighborhood_ids.clone();
        ids_to_hydrate.extend(relevant_memes.iter().cloned());
        for (tid, _, anc) in &ranked_candidates {
            ids_to_hydrate.insert(tid.clone());
            ids_to_hydrate.extend(anc.iter().cloned());
        }
        for (_, src, dst, _) in &tension_arrows {
            ids_to_hydrate.insert(src.clone());
            ids_to_hydrate.insert(dst.clone());
        }
        for (_, _, new_id, old_id) in &pivot_pairs {
            ids_to_hydrate.insert(new_id.clone());
            ids_to_hydrate.insert(old_id.clone());
        }

        let unbacked_claims = walk.unbacked_claims;

        self.read_only(move |conn| {
            let voice = load_voice_and_posture_in_conn(conn, clean_model.as_deref())?;
            let hydrated = hydrate_nodes_map(conn, &ids_to_hydrate)?;

            let mut live_canon: Vec<BriefCanonItem> = Vec::with_capacity(max_canon);
            for (nid, score, ancestors) in ranked_candidates {
                let Some(node) = hydrated.get(&nid) else {
                    continue;
                };
                let Some(meta) = snapshot.readable_node_at(&nid, as_of) else {
                    continue;
                };
                let prov = super::routing::resolve_block_provenance_in_conn(conn, node, None);
                // Exclude unverified historical imports, external citations, and bot/proxy prose
                // from verified `human` / `human_accepted_ai` `live_canon`.
                if matches!(
                    prov.author_role.as_str(),
                    "unverified" | "external" | "bot" | "proxy_sim"
                ) {
                    continue;
                }
                let superseded_lineage: Vec<BriefSupersededItem> = ancestors
                    .iter()
                    .filter_map(|anc_id| {
                        snapshot.readable_node_at(anc_id, as_of)?;
                        let anc_node = hydrated.get(anc_id)?;
                        Some(BriefSupersededItem {
                            node_id: anc_node.id.clone(),
                            content: excerpt(&anc_node.content, 240),
                            created_at: anc_node.created_at,
                        })
                    })
                    .collect();
                live_canon.push(BriefCanonItem {
                    node_id: node.id.clone(),
                    kind: meta.kind,
                    author_role: meta.author_role,
                    provenance_role: Some(prov.author_role),
                    provenance_label: Some(prov.author_label),
                    traced: prov.traced,
                    parent_id: meta.parent_id.clone(),
                    content: node.content.clone(),
                    score,
                    superseded_ancestors: ancestors,
                    superseded_lineage,
                    created_at: meta.created_at,
                });
                if live_canon.len() >= max_canon {
                    break;
                }
            }

            let mut watermark_nodes: BTreeSet<String> = BTreeSet::new();
            for item in &live_canon {
                watermark_nodes.insert(item.node_id.clone());
            }
            watermark_nodes.extend(relevant_memes.iter().cloned());
            for (_, src, dst, _) in &tension_arrows {
                watermark_nodes.insert(src.clone());
                watermark_nodes.insert(dst.clone());
            }
            let subgraph_watermark = compute_subgraph_watermark(
                &watermark_nodes,
                &active_subgraph_arrows,
                voice.taste_watermark.as_deref(),
            );

            let mut anchor_ids = relevant_memes.clone();
            for item in &live_canon {
                anchor_ids.insert(item.node_id.clone());
            }
            let cached_distillation = find_valid_cached_distillation(
                conn,
                &anchor_ids,
                &subgraph_watermark,
                as_of,
                &snapshot,
            )?;

            let mut open_tensions = Vec::new();
            for (aid, src, dst, status) in tension_arrows.into_iter().take(12) {
                let Some(s_node) = hydrated.get(&src) else {
                    continue;
                };
                let Some(t_node) = hydrated.get(&dst) else {
                    continue;
                };
                let rationale: Option<String> = conn
                    .query_row(
                        "SELECT json_extract(meta_json, '$.rationale') FROM arrows WHERE id = ?1",
                        params![aid],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                open_tensions.push(BriefTensionItem {
                    arrow_id: aid,
                    source_id: src,
                    target_id: dst,
                    source_excerpt: excerpt(&s_node.content, 180),
                    target_excerpt: excerpt(&t_node.content, 180),
                    status,
                    rationale,
                });
            }

            // Collect non-pruned `associative.aliases` peer `#meme` IDs AND typed argumentative /
            // diachronic relations (`stet:*`, `supports`, `contradicts`, `supersedes`, etc.).
            let mut equiv_peer_ids: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            let mut meme_arg_edges: BTreeMap<String, Vec<(String, String, String, String)>> =
                BTreeMap::new();
            let mut extra_peer_ids: BTreeSet<String> = BTreeSet::new();
            let is_argument_rel = |at: &ArrowType| -> bool {
                matches!(
                    at,
                    ArrowType::Supports
                        | ArrowType::Contradicts
                        | ArrowType::Supersedes
                        | ArrowType::Synthesizes
                        | ArrowType::Abstracts
                ) || at.as_str().starts_with("stet:")
            };
            for arrow in &snapshot.arrows {
                if arrow.role != ArrowRole::Associative
                    || arrow.status == ArrowStatus::Pruned
                    || arrow.valid_from > as_of
                    || arrow.valid_until.is_some_and(|u| u <= as_of)
                {
                    continue;
                }
                if arrow.arrow_type == ArrowType::Aliases {
                    if relevant_memes.contains(&arrow.source_id)
                        && snapshot.readable_node_at(&arrow.target_id, as_of).is_some()
                    {
                        equiv_peer_ids
                            .entry(arrow.source_id.clone())
                            .or_default()
                            .insert(arrow.target_id.clone());
                        if !hydrated.contains_key(&arrow.target_id) {
                            extra_peer_ids.insert(arrow.target_id.clone());
                        }
                    }
                    if relevant_memes.contains(&arrow.target_id)
                        && snapshot.readable_node_at(&arrow.source_id, as_of).is_some()
                    {
                        equiv_peer_ids
                            .entry(arrow.target_id.clone())
                            .or_default()
                            .insert(arrow.source_id.clone());
                        if !hydrated.contains_key(&arrow.source_id) {
                            extra_peer_ids.insert(arrow.source_id.clone());
                        }
                    }
                } else if is_argument_rel(&arrow.arrow_type) {
                    let rel_str = arrow.arrow_type.as_str().to_owned();
                    if relevant_memes.contains(&arrow.source_id)
                        && snapshot.readable_node_at(&arrow.target_id, as_of).is_some()
                    {
                        meme_arg_edges
                            .entry(arrow.source_id.clone())
                            .or_default()
                            .push((
                                "outgoing".to_owned(),
                                rel_str.clone(),
                                arrow.target_id.clone(),
                                arrow.id.clone(),
                            ));
                        if !hydrated.contains_key(&arrow.target_id) {
                            extra_peer_ids.insert(arrow.target_id.clone());
                        }
                    }
                    if relevant_memes.contains(&arrow.target_id)
                        && snapshot.readable_node_at(&arrow.source_id, as_of).is_some()
                    {
                        meme_arg_edges
                            .entry(arrow.target_id.clone())
                            .or_default()
                            .push((
                                "incoming".to_owned(),
                                rel_str,
                                arrow.source_id.clone(),
                                arrow.id.clone(),
                            ));
                        if !hydrated.contains_key(&arrow.source_id) {
                            extra_peer_ids.insert(arrow.source_id.clone());
                        }
                    }
                }
            }
            let extra_equiv_nodes = hydrate_nodes_map(conn, &extra_peer_ids)?;

            let mut active_memes: Vec<BriefMemeItem> = relevant_memes
                .iter()
                .filter_map(|mid| {
                    let m_node = hydrated.get(mid)?;
                    let (ch, gh) = meme_hit_totals.get(mid).copied().unwrap_or((0, 0));
                    let synth = super::protocol::extract_meme_synthesis(m_node);
                    let mut quote_glosses = Vec::new();
                    for mut g in synth.quote_glosses {
                        if snapshot.readable_node_at(&g.block_id, as_of).is_none() {
                            continue;
                        }
                        if let Ok(Some(bnode)) = super::node_in_tx(conn, &g.block_id) {
                            let qprov =
                                super::routing::resolve_block_provenance_in_conn(conn, &bnode, None);
                            g.author_role = Some(qprov.author_role);
                            g.author_label = Some(qprov.author_label);
                            g.traced = Some(qprov.traced);
                            g.provenance_source = Some(qprov.provenance_source);
                        }
                        quote_glosses.push(g);
                    }
                    let (grounding, authors, _, _) =
                        super::routing::classify_meme_grounding(&quote_glosses);
                    quote_glosses.truncate(4);
                    let mut equivalent_memes: Vec<String> = equiv_peer_ids
                        .get(mid)
                        .into_iter()
                        .flatten()
                        .filter_map(|pid| {
                            hydrated
                                .get(pid)
                                .or_else(|| extra_equiv_nodes.get(pid))
                                .filter(|n| matches!(n.kind, NodeKind::Meme | NodeKind::Motif))
                                .map(|n| n.content.clone())
                        })
                        .collect();
                    equivalent_memes.sort();
                    equivalent_memes.dedup();
                    equivalent_memes.truncate(6);
                    let mut argument_relations: Vec<BriefMemeRelation> = Vec::new();
                    if let Some(edges) = meme_arg_edges.get(mid) {
                        for (dir, rel, peer_id, aid) in edges.iter().take(8) {
                            let Some(peer_node) =
                                hydrated.get(peer_id).or_else(|| extra_equiv_nodes.get(peer_id))
                            else {
                                continue;
                            };
                            let rat: Option<String> = conn
                                .query_row(
                                    "SELECT json_extract(meta_json, '$.rationale') FROM arrows WHERE id = ?1",
                                    params![aid],
                                    |r| r.get(0),
                                )
                                .optional()
                                .ok()
                                .flatten()
                                .flatten();
                            argument_relations.push(BriefMemeRelation {
                                direction: dir.clone(),
                                relation: rel.clone(),
                                peer_meme_id: peer_id.clone(),
                                peer_label: excerpt(&peer_node.content, 120),
                                rationale: rat.map(|r| excerpt(&r, 180)),
                            });
                        }
                    }
                    Some(BriefMemeItem {
                        meme_id: mid.clone(),
                        kind: m_node.kind,
                        label: m_node.content.clone(),
                        formula: synth.formula,
                        definition: synth.definition,
                        grounding,
                        authors,
                        quote_glosses,
                        equivalent_memes,
                        argument_relations,
                        canon_hits: ch,
                        ghost_hits: gh,
                    })
                })
                .collect();
            active_memes.sort_by(|a, b| {
                b.formula
                    .is_some()
                    .cmp(&a.formula.is_some())
                    .then_with(|| (b.canon_hits + b.ghost_hits).cmp(&(a.canon_hits + a.ghost_hits)))
                    .then_with(|| a.label.cmp(&b.label))
            });
            active_memes.truncate(12);

            let mut ghost_memes: Vec<BriefGhostMeme> = relevant_memes
                .iter()
                .filter_map(|mid| {
                    let &(ch, gh) = meme_hit_totals.get(mid)?;
                    if gh <= 0 {
                        return None;
                    }
                    let m_node = hydrated.get(mid)?;
                    Some(BriefGhostMeme {
                        meme_id: mid.clone(),
                        label: m_node.content.clone(),
                        formula: super::protocol::extract_meme_formula(m_node),
                        ghost_hits: gh,
                        canon_hits: ch,
                    })
                })
                .collect();
            ghost_memes.sort_by(|a, b| {
                b.ghost_hits
                    .cmp(&a.ghost_hits)
                    .then_with(|| a.label.cmp(&b.label))
            });
            ghost_memes.truncate(8);

            // Match up to 3 visible `dpo_pairs` contrasts tied to relevant memes or neighborhood nodes.
            let mut dpo_subjects: Vec<String> = relevant_memes.iter().cloned().collect();
            for item in &live_canon {
                dpo_subjects.push(item.node_id.clone());
                if let Some(pid) = &item.parent_id {
                    if snapshot.readable_node_at(pid, as_of).is_some() {
                        dpo_subjects.push(pid.clone());
                    }
                }
            }
            dpo_subjects.sort();
            dpo_subjects.dedup();
            let mut dpo_contrasts = Vec::new();
            if !dpo_subjects.is_empty() {
                let placeholders = (1..=dpo_subjects.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let as_of_param = dpo_subjects.len() + 1;
                let sql = format!(
                    "SELECT d.id, d.meme_or_node_id, d.signal_source, d.preferred_text, \
                            d.rejected_text, d.weight \
                     FROM dpo_pairs d \
                     LEFT JOIN node_effective_visibility ev ON ev.node_id = d.meme_or_node_id \
                     WHERE d.meme_or_node_id IN ({placeholders}) \
                       AND d.created_at <= ?{as_of_param} \
                       AND COALESCE(ev.effective_visibility, 'public') <> 'vault_only' \
                     ORDER BY d.weight DESC, d.created_at DESC, d.id ASC LIMIT 3"
                );
                let mut stmt = conn.prepare(&sql)?;
                let mut bound_vals: Vec<rusqlite::types::Value> = dpo_subjects
                    .iter()
                    .map(|s| rusqlite::types::Value::Text(s.clone()))
                    .collect();
                bound_vals.push(rusqlite::types::Value::Integer(as_of));
                let rows = stmt.query_map(params_from_iter(bound_vals.iter()), |r| {
                    Ok(BriefDpoContrast {
                        pair_id: r.get(0)?,
                        subject_id: r.get(1)?,
                        signal_source: r.get(2)?,
                        preferred_text: excerpt(&r.get::<_, String>(3)?, 200),
                        rejected_text: excerpt(&r.get::<_, String>(4)?, 200),
                        weight: r.get(5)?,
                    })
                })?;
                dpo_contrasts = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            }

            let mut pivot_trail = Vec::new();
            for (vf, aid, new_id, old_id) in pivot_pairs {
                let gloss_sql = format!(
                    "SELECT n.content FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'trace_gloss' \
                       AND (n.parent_id = ?1 OR n.parent_id = ?2) \
                       AND n.created_at <= ?3 \
                       AND {} \
                     ORDER BY n.created_at DESC LIMIT 1",
                    super::retrieval::READABLE_PREDICATE
                );
                let gloss: Option<String> = conn
                    .query_row(&gloss_sql, params![new_id, old_id, as_of], |r| r.get(0))
                    .optional()?;
                let newer_excerpt = snapshot
                    .readable_node_at(&new_id, as_of)
                    .and_then(|_| hydrated.get(&new_id))
                    .map(|n| excerpt(&n.content, 180));
                let superseded_excerpt = snapshot
                    .readable_node_at(&old_id, as_of)
                    .and_then(|_| hydrated.get(&old_id))
                    .map(|n| excerpt(&n.content, 180));
                pivot_trail.push(BriefPivotItem {
                    arrow_id: aid,
                    newer_node_id: new_id,
                    superseded_node_id: old_id,
                    newer_excerpt,
                    superseded_excerpt,
                    valid_from: vf,
                    gloss_summary: gloss.map(|g| excerpt(&g, 160)),
                });
            }

            // Collect stored chronological audit findings touching any active `#meme` in this brief,
            // strictly filtering out findings referencing `vault_only`, `off_the_record`, or pruned
            // essays, memes, or arrows.
            let mut chronology_findings: Vec<super::routing::ChronologyFinding> = Vec::new();
            if !relevant_memes.is_empty() {
                let mut readable_essay_titles: BTreeSet<String> = BTreeSet::new();
                let mut audit_local_metas: Vec<String> = Vec::new();
                {
                    let mut ca_stmt = conn.prepare(&format!(
                        "SELECT n.id, n.content, n.local_meta_json FROM nodes n \
                         JOIN node_effective_visibility ev ON ev.node_id = n.id \
                         WHERE n.kind = 'block' AND n.parent_id IS NULL \
                           AND {}",
                        super::retrieval::READABLE_PREDICATE
                    ))?;
                    let ca_rows = ca_stmt.query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })?;
                    for row in ca_rows {
                        let (nid, content, local_meta_json) = row?;
                        if snapshot.readable_node_at(&nid, as_of).is_none()
                            || super::privacy::is_off_the_record_local_meta(&local_meta_json)
                        {
                            continue;
                        }
                        let parsed_lm = serde_json::from_str::<Value>(&local_meta_json).ok();
                        let title = parsed_lm
                            .as_ref()
                            .and_then(|v| {
                                v.get("title")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ToOwned::to_owned)
                            })
                            .unwrap_or_else(|| {
                                content
                                    .lines()
                                    .next()
                                    .unwrap_or("Untitled Essay")
                                    .trim_start_matches('#')
                                    .trim()
                                    .to_owned()
                            });
                        readable_essay_titles.insert(title);
                        if parsed_lm
                            .as_ref()
                            .and_then(|v| v.get("chronology_audit"))
                            .is_some_and(|v| !v.is_null())
                        {
                            audit_local_metas.push(local_meta_json);
                        }
                    }
                }

                let non_pruned_arrows: BTreeSet<&str> = snapshot
                    .arrows
                    .iter()
                    .filter(|a| {
                        a.status != ArrowStatus::Pruned
                            && a.valid_from <= as_of
                            && a.valid_until.is_none_or(|u| u > as_of)
                    })
                    .map(|a| a.id.as_str())
                    .collect();

                let mut f_seen: BTreeSet<(String, String, String)> = BTreeSet::new();
                for raw in audit_local_metas {
                    let Some(audit) = serde_json::from_str::<Value>(&raw)
                        .ok()
                        .and_then(|v| v.get("chronology_audit").cloned())
                        .and_then(|a| {
                            serde_json::from_value::<super::routing::ChronologyAuditReport>(a).ok()
                        })
                    else {
                        continue;
                    };
                    for f in audit
                        .contradictions
                        .into_iter()
                        .chain(audit.supersessions)
                        .chain(audit.refinements)
                    {
                        let arrow_ok = f
                            .arrow_id
                            .as_deref()
                            .is_none_or(|aid| non_pruned_arrows.contains(aid));
                        if !readable_essay_titles.contains(&f.older_essay)
                            || snapshot.readable_node_at(&f.newer_meme_id, as_of).is_none()
                            || snapshot.readable_node_at(&f.older_meme_id, as_of).is_none()
                            || !arrow_ok
                        {
                            continue;
                        }
                        if (relevant_memes.contains(&f.newer_meme_id)
                            || relevant_memes.contains(&f.older_meme_id))
                            && f_seen.insert((
                                f.newer_meme_id.clone(),
                                f.older_meme_id.clone(),
                                f.relation.clone(),
                            ))
                        {
                            chronology_findings.push(f);
                        }
                    }
                }
                chronology_findings.truncate(10);
            }

            let mut prompt_quotes = super::credo_prompts::query_matching_prompt_quotes_in_conn(
                conn,
                Some(&query),
                12,
            )?;
            prompt_quotes.retain(|p| p.created_at <= as_of);
            prompt_quotes.truncate(6);

            let mut inbox_region_ids: BTreeSet<String> = relevant_memes.clone();
            for item in &live_canon {
                inbox_region_ids.insert(item.node_id.clone());
                if let Some(pid) = &item.parent_id {
                    inbox_region_ids.insert(pid.clone());
                }
            }
            for item in &active_memes {
                inbox_region_ids.insert(item.meme_id.clone());
            }
            let mut subconscious_inbox =
                super::memome::surface_region_inbox_in_conn(conn, &inbox_region_ids, 16)?;
            subconscious_inbox.retain(|item| item.created_at <= as_of);
            subconscious_inbox.truncate(8);

            Ok(TopicBrief {
                query,
                abstained: live_canon.is_empty()
                    && open_tensions.is_empty()
                    && active_memes.is_empty()
                    && prompt_quotes.is_empty(),
                slice_id,
                peer_slice_id,
                lens: lens.as_str().to_owned(),
                as_of,
                subgraph_watermark,
                cached_distillation,
                live_canon,
                active_memes,
                open_tensions,
                peer_fault_lines,
                unbacked_claims,
                negative_space_signals: BriefNegativeSpace {
                    ghost_memes,
                    dpo_contrasts,
                },
                pivot_trail,
                chronology_findings,
                prompt_quotes,
                subconscious_inbox,
                voice_and_posture: voice,
            })
        })
        .map_err(McpToolError::from)
    }
}
