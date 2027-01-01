//! Deterministic full-graph health audit (`stet doctor`) and safe non-destructive repair pass.
//!
//! Unlike stochastic Markov crawlers, `doctor_audit` sweeps every row in `nodes`, `arrows`,
//! `arrow_witnesses`, `v8_node_effective_visibility`, `nodes_fts`, `nodes_vec`,
//! `nodes_semantic_vec`, and `v8_embedding_meta` to catch structural, cryptographic, privacy,
//! index, deduplication, and taxonomy invariants that SQLite `CHECK`/FK constraints cannot enforce.
//!
//! `fix = true` NEVER deletes or mutates immutable `nodes` content — it only repairs mutable
//! `arrows`, `arrow_witnesses`, materialized visibility, and derived FTS/vector indexes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::store::StoreError;

use super::densify::{is_noise_content_node, is_synthetic_archive_session};
use super::model::{Arrow, ArrowRole, ArrowStatus, NodeKind};
use super::retrieval::{
    extract_node_session_id, index_node_vector, is_vector_indexable_meta, nodes_missing_vectors,
    ACTIVE_HUMAN_PREFERENCE_TARGET_EXISTS, READABLE_PREDICATE,
};
use super::routing::is_opaque_filename_meme;
use super::schema::{
    purge_vault_only_semantic_vectors_in_conn, rank_to_visibility,
    recompute_all_effective_visibility_in_tx, visibility_rank,
};
use super::{
    delete_arrow_in_tx, now_ms, row_to_arrow, row_to_node, signing, DeleteArrowRequest, Vault,
    ARROW_COLUMNS, NODE_COLUMNS,
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DoctorRequest {
    /// Also verify BIP-340 Schnorr signatures across non-legacy signed nodes & arrows.
    #[serde(default)]
    pub verify_signatures: bool,
    /// Apply safe, non-destructive repairs (visibility/FTS/vector sync, dangling arrow cleanup,
    /// exact duplicate active arrow folding, and `supersedes` retirement). Never touches `nodes`
    /// content.
    #[serde(default)]
    pub fix: bool,
    /// Max sample IDs returned per issue (default 10, max 50).
    #[serde(default)]
    pub sample_limit: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorSeverity {
    Error,
    Warning,
    Info,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorIssue {
    pub code: String,
    pub severity: DoctorSeverity,
    pub count: usize,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sample_ids: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorFixSummary {
    pub visibility_recomputed: bool,
    pub purged_vault_only_vectors: usize,
    pub rebuilt_fts_rows: usize,
    pub rebuilt_vec_rows: usize,
    pub purged_ineligible_vec_rows: usize,
    pub deleted_dangling_arrows: usize,
    pub deduplicated_arrows: usize,
    pub retired_superseded_outgoing: usize,
    #[serde(default)]
    pub pruned_duplicate_assistants: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorStats {
    pub total_nodes: usize,
    pub readable_nodes: usize,
    pub vault_only_nodes: usize,
    pub total_arrows: usize,
    pub active_arrows: usize,
    pub canon_arrows: usize,
    pub proposed_arrows: usize,
    pub pruned_arrows: usize,
    pub crawler_inbox_arrows: usize,
    pub active_memome_flags: usize,
    /// Raw non-`vault_only` `Block` / `TurnUser` / `TurnAssistant` nodes with zero active
    /// `role = 'associative'` arrows (preserved for backward compatibility; includes quarantined
    /// `context_only` assistants, pruned/OTR nodes, micro/short noise, and spine-connected nodes).
    pub dark_matter_nodes: usize,
    /// Readable, non-quarantined, non-noise substantive content nodes eligible for associative
    /// linking (same eligibility floor as `v8::densify`).
    #[serde(default)]
    pub substantive_nodes: usize,
    /// Substantive nodes with zero active associative arrows whose containing document (`Block`)
    /// or non-archive session (`TurnUser` / stance-anchored `TurnAssistant`) also has zero active
    /// associative arrows.
    #[serde(default)]
    pub actionable_dark_matter_nodes: usize,
    /// Substantive nodes with zero direct associative arrows that inherit connectivity from an
    /// already-linked parent document or conversation session spine.
    #[serde(default)]
    pub spine_connected_dark_matter_nodes: usize,
    /// Raw `dark_matter_nodes` intentionally excluded from semantic linking (quarantined
    /// `context_only` / unanchored `TurnAssistant`s, pruned/OTR/shredded/tombstoned rows, and
    /// micro/short/wrapper/heading/code-log noise).
    #[serde(default)]
    pub intentionally_dark_nodes: usize,
    pub nodes_by_kind: BTreeMap<String, usize>,
    pub arrows_by_type: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_embedding_space: Option<String>,
    pub semantic_embedded_nodes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taste_snapshot_words: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    /// True when zero `Error`-severity issues remain.
    pub ok: bool,
    pub checked_at: i64,
    pub stats: DoctorStats,
    pub issues: Vec<DoctorIssue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixes: Option<DoctorFixSummary>,
}

fn push_issue(
    issues: &mut Vec<DoctorIssue>,
    code: &str,
    severity: DoctorSeverity,
    ids: Vec<String>,
    summary: String,
    sample_limit: usize,
) {
    if ids.is_empty() {
        return;
    }
    let count = ids.len();
    let sample_ids = ids.into_iter().take(sample_limit).collect();
    issues.push(DoctorIssue {
        code: code.to_owned(),
        severity,
        count,
        summary,
        sample_ids,
    });
}

fn compute_reference_visibility(
    node_rows: &[(String, Option<String>, String)],
    arrows: &[Arrow],
) -> BTreeMap<String, String> {
    let num_nodes = node_rows.len();
    let mut id_to_idx: HashMap<String, usize> = HashMap::with_capacity(num_nodes);
    let mut ranks: Vec<u8> = Vec::with_capacity(num_nodes);
    let mut raw_parents: Vec<(usize, String)> = Vec::new();
    for (idx, (id, parent_id, vis)) in node_rows.iter().enumerate() {
        id_to_idx.insert(id.clone(), idx);
        ranks.push(visibility_rank(vis));
        if let Some(pid) = parent_id {
            raw_parents.push((idx, pid.clone()));
        }
    }
    let mut adj_canon: Vec<Vec<usize>> = vec![Vec::new(); num_nodes];
    let mut adj_non_canon: Vec<Vec<usize>> = vec![Vec::new(); num_nodes];
    for (child_idx, pid) in raw_parents {
        if let Some(&parent_idx) = id_to_idx.get(&pid) {
            adj_canon[parent_idx].push(child_idx);
        }
    }
    for a in arrows {
        if !matches!(a.role, ArrowRole::Causal | ArrowRole::Structural) {
            continue;
        }
        let src_idx = *id_to_idx.entry(a.source_id.clone()).or_insert_with(|| {
            let i = ranks.len();
            ranks.push(1);
            adj_canon.push(Vec::new());
            adj_non_canon.push(Vec::new());
            i
        });
        let dst_idx = *id_to_idx.entry(a.target_id.clone()).or_insert_with(|| {
            let i = ranks.len();
            ranks.push(1);
            adj_canon.push(Vec::new());
            adj_non_canon.push(Vec::new());
            i
        });
        if a.status == ArrowStatus::Canon {
            adj_canon[src_idx].push(dst_idx);
            adj_canon[dst_idx].push(src_idx);
        } else {
            adj_non_canon[src_idx].push(dst_idx);
            adj_non_canon[dst_idx].push(src_idx);
        }
    }
    let mut queue = VecDeque::new();
    for target_rank in [4u8, 3u8, 2u8] {
        queue.clear();
        for (idx, &r) in ranks.iter().enumerate() {
            if r == target_rank {
                queue.push_back(idx);
            }
        }
        while let Some(u) = queue.pop_front() {
            for &v in &adj_canon[u] {
                if ranks[v] < target_rank {
                    ranks[v] = target_rank;
                    queue.push_back(v);
                }
            }
            if target_rank == 4 {
                for &v in &adj_non_canon[u] {
                    if ranks[v] < 4 {
                        ranks[v] = 4;
                        queue.push_back(v);
                    }
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    for (idx, (id, _, _)) in node_rows.iter().enumerate() {
        out.insert(id.clone(), rank_to_visibility(ranks[idx]).to_owned());
    }
    out
}

fn find_acyclic_role_cycles(arrows: &[Arrow]) -> Vec<String> {
    // 3-color DFS (0 = unvisited, 1 = on stack, 2 = done) over non-pruned causal/structural/compilation edges.
    let mut adj: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    let mut nodes: BTreeSet<&str> = BTreeSet::new();
    for a in arrows {
        if a.status == ArrowStatus::Pruned
            || !matches!(
                a.role,
                ArrowRole::Causal | ArrowRole::Structural | ArrowRole::Compilation
            )
        {
            continue;
        }
        nodes.insert(a.source_id.as_str());
        nodes.insert(a.target_id.as_str());
        adj.entry(a.source_id.as_str())
            .or_default()
            .push((a.target_id.as_str(), a.id.as_str()));
    }

    let mut color: HashMap<&str, u8> = HashMap::new();
    let mut back_edges: BTreeSet<String> = BTreeSet::new();

    for &start in &nodes {
        if color.get(start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack: Vec<(&str, usize)> = vec![(start, 0)];
        color.insert(start, 1);
        while let Some((u, idx)) = stack.last_mut() {
            let nbrs = adj.get(*u).map(Vec::as_slice).unwrap_or(&[]);
            if *idx >= nbrs.len() {
                color.insert(*u, 2);
                stack.pop();
                continue;
            }
            let (v, aid) = nbrs[*idx];
            *idx += 1;
            match color.get(v).copied().unwrap_or(0) {
                0 => {
                    color.insert(v, 1);
                    stack.push((v, 0));
                }
                1 => {
                    back_edges.insert(aid.to_owned());
                }
                _ => {}
            }
        }
    }
    back_edges.into_iter().collect()
}

fn find_meta_arrow_cycles(arrows: &[Arrow]) -> Vec<String> {
    let by_id: HashMap<&str, (&str, &str)> = arrows
        .iter()
        .map(|a| (a.id.as_str(), (a.source_id.as_str(), a.target_id.as_str())))
        .collect();
    let mut cyclic = BTreeSet::new();
    for a in arrows {
        let mut stack = vec![a.source_id.as_str(), a.target_id.as_str()];
        let mut seen = BTreeSet::new();
        while let Some(cur) = stack.pop() {
            if cur == a.id.as_str() {
                cyclic.insert(a.id.clone());
                break;
            }
            if !seen.insert(cur) {
                continue;
            }
            if let Some(&(s, t)) = by_id.get(cur) {
                stack.push(s);
                stack.push(t);
            }
        }
    }
    cyclic.into_iter().collect()
}

fn audit_in_conn(conn: &Connection, req: &DoctorRequest) -> Result<DoctorReport, StoreError> {
    let now = now_ms();
    let sample_limit = req.sample_limit.unwrap_or(10).clamp(1, 50);
    let mut issues: Vec<DoctorIssue> = Vec::new();

    // 1. Foreign key check & trigger state.
    let fk_violations: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
        let rows = stmt.query_map([], |r| {
            let tbl: String = r.get(0)?;
            let rowid: Option<i64> = r.get(1)?;
            let parent: String = r.get(2)?;
            Ok(format!("{tbl}:{}:{parent}", rowid.unwrap_or(-1)))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    push_issue(
        &mut issues,
        "foreign_key_violations",
        DoctorSeverity::Error,
        fk_violations,
        "SQLite PRAGMA foreign_key_check reported broken foreign keys".into(),
        sample_limit,
    );

    let trigger_names: BTreeSet<String> = {
        let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'trigger'")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
    };
    let missing_node_triggers: Vec<String> = ["nodes_content_immutable", "nodes_no_delete"]
        .into_iter()
        .filter(|t| !trigger_names.contains(*t))
        .map(ToOwned::to_owned)
        .collect();
    push_issue(
        &mut issues,
        "missing_node_immutability_triggers",
        DoctorSeverity::Error,
        missing_node_triggers,
        "Required node immutability triggers are missing".into(),
        sample_limit,
    );
    let legacy_arrow_triggers: Vec<String> = ["arrows_identity_immutable", "arrows_no_delete"]
        .into_iter()
        .filter(|t| trigger_names.contains(*t))
        .map(ToOwned::to_owned)
        .collect();
    push_issue(
        &mut issues,
        "legacy_arrow_immutability_triggers",
        DoctorSeverity::Warning,
        legacy_arrow_triggers,
        "Legacy arrow lock triggers are still present; reopen or run `stet doctor --fix` to enable mutable edges".into(),
        sample_limit,
    );

    // 2. Load core nodes, arrows, actors, visibility.
    type DoctorNodeRow = (
        String,
        String,
        String,
        String,
        Option<String>,
        String,
        String,
        String,
        String,
        i64,
    );
    let node_rows: Vec<DoctorNodeRow> = {
        let mut stmt = conn.prepare(
            "SELECT id, kind, author_pubkey, author_role, parent_id, visibility, \
                    content, meta_json, local_meta_json, created_at \
             FROM nodes ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let node_id_set: BTreeSet<String> = node_rows.iter().map(|r| r.0.clone()).collect();

    let actor_roles: HashMap<String, String> = {
        let mut stmt = conn.prepare("SELECT pubkey, author_role FROM actors")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<rusqlite::Result<HashMap<_, _>>>()?
    };

    // Latest human-authored attestation standing per target_id so human-accepted bot arrows
    // (`attest_arrow` / `align_memes` / human `update_arrow`) are not falsely flagged as errors.
    let human_attested_standing: HashMap<String, String> = {
        let mut stmt = conn.prepare(
            "SELECT a.target_id, a.standing \
             FROM attestations a \
             JOIN actors act ON act.pubkey = a.author_pubkey \
             WHERE act.author_role = 'human' \
             ORDER BY a.created_at ASC, a.id ASC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<rusqlite::Result<HashMap<_, _>>>()?
    };

    let arrows: Vec<Arrow> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT {ARROW_COLUMNS} FROM arrows ORDER BY created_at, id"
        ))?;
        let rows = stmt.query_map([], row_to_arrow)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let arrow_id_set: BTreeSet<String> = arrows.iter().map(|a| a.id.clone()).collect();

    // 3. Dangling arrow endpoints & meta-arrow cycles & acyclic-role cycles.
    let mut dangling_arrows = Vec::new();
    let mut bot_canon_arrows = Vec::new();
    let mut active_edge_groups: BTreeMap<(String, String, String, String), Vec<String>> =
        BTreeMap::new();
    let mut canon_supersedes: Vec<(&str, i64)> = Vec::new();
    let mut nodes_with_associative: BTreeSet<String> = BTreeSet::new();
    let mut arrows_by_type: BTreeMap<String, usize> = BTreeMap::new();
    let mut canon_arrows = 0usize;
    let mut proposed_arrows = 0usize;
    let mut pruned_arrows = 0usize;
    let mut active_arrows = 0usize;

    for a in &arrows {
        *arrows_by_type
            .entry(a.arrow_type.as_str().to_owned())
            .or_insert(0) += 1;
        match a.status {
            ArrowStatus::Canon => canon_arrows += 1,
            ArrowStatus::Proposed => proposed_arrows += 1,
            ArrowStatus::Pruned => pruned_arrows += 1,
        }
        if a.status != ArrowStatus::Pruned && a.valid_until.is_none() {
            active_arrows += 1;
            active_edge_groups
                .entry((
                    a.source_id.clone(),
                    a.target_id.clone(),
                    a.role.as_str().to_owned(),
                    a.arrow_type.as_str().to_owned(),
                ))
                .or_default()
                .push(a.id.clone());
            if a.role == ArrowRole::Associative {
                nodes_with_associative.insert(a.source_id.clone());
                nodes_with_associative.insert(a.target_id.clone());
            }
        }
        let src_ok = node_id_set.contains(&a.source_id) || arrow_id_set.contains(&a.source_id);
        let dst_ok = node_id_set.contains(&a.target_id) || arrow_id_set.contains(&a.target_id);
        if !src_ok || !dst_ok || a.source_id == a.target_id {
            dangling_arrows.push(a.id.clone());
        }
        if a.status == ArrowStatus::Canon
            && !(a.role == ArrowRole::Causal && a.arrow_type.as_str() == "replies_to")
            && matches!(
                actor_roles.get(&a.author_pubkey).map(String::as_str),
                Some("bot" | "proxy_sim")
            )
            && human_attested_standing.get(&a.id).map(String::as_str) != Some("canon")
        {
            bot_canon_arrows.push(a.id.clone());
        }
        if a.status == ArrowStatus::Canon && a.arrow_type.as_str() == "supersedes" {
            canon_supersedes.push((a.target_id.as_str(), a.valid_from));
        }
    }

    push_issue(
        &mut issues,
        "dangling_arrow_endpoints",
        DoctorSeverity::Error,
        dangling_arrows,
        "Arrows whose source_id or target_id points to a missing node/arrow or self-loop".into(),
        sample_limit,
    );
    push_issue(
        &mut issues,
        "meta_arrow_cycles",
        DoctorSeverity::Error,
        find_meta_arrow_cycles(&arrows),
        "Arrow-to-arrow endpoint reference cycles detected".into(),
        sample_limit,
    );
    push_issue(
        &mut issues,
        "acyclic_role_cycles",
        DoctorSeverity::Error,
        find_acyclic_role_cycles(&arrows),
        "Cycles detected in strictly acyclic arrow roles (causal, structural, compilation)".into(),
        sample_limit,
    );
    push_issue(
        &mut issues,
        "bot_canon_arrows",
        DoctorSeverity::Error,
        bot_canon_arrows,
        "Bot or proxy_sim actors hold status='canon' arrows (violates authorship boundary)".into(),
        sample_limit,
    );

    let duplicate_active_arrows: Vec<String> = active_edge_groups
        .into_values()
        .filter(|ids| ids.len() > 1)
        .flat_map(|ids| ids.into_iter().skip(1))
        .collect();
    push_issue(
        &mut issues,
        "duplicate_active_arrows",
        DoctorSeverity::Warning,
        duplicate_active_arrows,
        "Duplicate active arrows with identical (source_id, target_id, role, type)".into(),
        sample_limit,
    );

    // Unretired outgoing arrows on targets of canon `supersedes`.
    let mut unretired_superseded = Vec::new();
    for (target_id, sup_valid_from) in &canon_supersedes {
        for a in &arrows {
            if a.source_id == *target_id
                && a.status != ArrowStatus::Pruned
                && a.valid_from < *sup_valid_from
                && a.valid_until.is_none_or(|u| u > *sup_valid_from)
            {
                unretired_superseded.push(a.id.clone());
            }
        }
    }
    unretired_superseded.sort();
    unretired_superseded.dedup();
    push_issue(
        &mut issues,
        "unretired_superseded_outgoing",
        DoctorSeverity::Warning,
        unretired_superseded,
        "Targets of canon `supersedes` arrows still have active unretired outgoing arrows".into(),
        sample_limit,
    );

    // 4. Materialized effective visibility parity & vault_only semantic vector leaks.
    let vis_input: Vec<(String, Option<String>, String)> = node_rows
        .iter()
        .map(|r| (r.0.clone(), r.4.clone(), r.5.clone()))
        .collect();
    let expected_vis = compute_reference_visibility(&vis_input, &arrows);
    let stored_vis: BTreeMap<String, String> = {
        let mut stmt =
            conn.prepare("SELECT node_id, effective_visibility FROM v8_node_effective_visibility")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<rusqlite::Result<BTreeMap<_, _>>>()?
    };
    let mut vis_drift = Vec::new();
    for (nid, exp) in &expected_vis {
        if stored_vis.get(nid) != Some(exp) {
            vis_drift.push(nid.clone());
        }
    }
    for nid in stored_vis.keys() {
        if !expected_vis.contains_key(nid) {
            vis_drift.push(nid.clone());
        }
    }
    push_issue(
        &mut issues,
        "visibility_table_drift",
        DoctorSeverity::Error,
        vis_drift,
        "Materialized v8_node_effective_visibility differs from reference privacy-inheritance graph".into(),
        sample_limit,
    );

    let vault_only_sem_leaks: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT em.node_id FROM v8_embedding_meta em \
             JOIN v8_node_effective_visibility ev ON ev.node_id = em.node_id \
             WHERE ev.effective_visibility = 'vault_only' \
             ORDER BY em.node_id",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    push_issue(
        &mut issues,
        "vault_only_semantic_vector_leak",
        DoctorSeverity::Error,
        vault_only_sem_leaks,
        "vault_only nodes still have rows in v8_embedding_meta / nodes_semantic_vec".into(),
        sample_limit,
    );

    // 5. FTS5 & vector index parity.
    let fts_ids: BTreeSet<String> = {
        let mut stmt = conn.prepare("SELECT id FROM nodes_fts")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
    };
    let missing_fts: Vec<String> = node_id_set.difference(&fts_ids).cloned().collect();
    push_issue(
        &mut issues,
        "missing_fts_rows",
        DoctorSeverity::Warning,
        missing_fts,
        "Nodes missing from nodes_fts full-text index".into(),
        sample_limit,
    );

    let vec_ids: BTreeSet<String> = {
        let mut stmt = conn.prepare("SELECT node_id FROM nodes_vec")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
    };
    let mut ineligible_vec_rows = Vec::new();
    let mut author_role_mismatches = Vec::new();
    let mut nodes_by_kind: BTreeMap<String, usize> = BTreeMap::new();
    let mut readable_nodes = 0usize;
    let mut vault_only_nodes = 0usize;
    let mut dark_matter_nodes = 0usize;
    let mut substantive_nodes = 0usize;
    let mut actionable_dark_matter_nodes = 0usize;
    let mut spine_connected_dark_matter_nodes = 0usize;

    // Load exact readable predicate IDs & stance-anchored assistant targets so dark-matter
    // diagnostics separate actionable unlinked ideas from quarantined/pruned/noise rows and
    // spine-connected nodes.
    let readable_predicate_ids: HashSet<String> = {
        let sql = format!(
            "SELECT n.id FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE {READABLE_PREDICATE}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<HashSet<_>>>()?
    };
    let active_pref_target_ids: HashSet<String> = {
        let sql = format!(
            "SELECT n.id FROM nodes n \
             WHERE n.kind = 'turn_assistant' AND {ACTIVE_HUMAN_PREFERENCE_TARGET_EXISTS}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<HashSet<_>>>()?
    };
    let mut parent_by_id: HashMap<&str, &str> = HashMap::with_capacity(node_rows.len());
    for row in &node_rows {
        if let Some(ref pid) = row.4 {
            parent_by_id.insert(row.0.as_str(), pid.as_str());
        }
    }
    let mut contains_parent: HashMap<&str, &str> = HashMap::new();
    for a in &arrows {
        if a.status != ArrowStatus::Pruned
            && a.valid_until.is_none()
            && a.role == ArrowRole::Structural
            && a.arrow_type.as_str() == "contains"
        {
            contains_parent
                .entry(a.target_id.as_str())
                .or_insert(a.source_id.as_str());
        }
    }
    let resolve_root_doc = |start: &str| -> String {
        let mut cur = start;
        let mut seen: HashSet<&str> = HashSet::new();
        while seen.insert(cur) {
            if let Some(&pid) = parent_by_id.get(cur) {
                if node_id_set.contains(pid) {
                    cur = pid;
                    continue;
                }
            }
            if let Some(&pid) = contains_parent.get(cur) {
                if node_id_set.contains(pid) {
                    cur = pid;
                    continue;
                }
            }
            break;
        }
        cur.to_owned()
    };

    // Precompute connected document spines and connected non-archive session spines.
    let mut connected_root_docs: HashSet<String> = HashSet::new();
    let mut connected_sessions: HashSet<String> = HashSet::new();
    for row in &node_rows {
        let id = &row.0;
        if !nodes_with_associative.contains(id) {
            continue;
        }
        if expected_vis.get(id).map(String::as_str) == Some("vault_only")
            || !readable_predicate_ids.contains(id)
        {
            continue;
        }
        let kind = NodeKind::from_stored(&row.1).unwrap_or(NodeKind::Block);
        if kind == NodeKind::TurnAssistant && !active_pref_target_ids.contains(id) {
            continue;
        }
        if kind == NodeKind::Block {
            connected_root_docs.insert(resolve_root_doc(id));
        } else if matches!(kind, NodeKind::TurnUser | NodeKind::TurnAssistant) {
            if let Ok(meta) = serde_json::from_str::<Value>(&row.7) {
                let host = meta.get("host").and_then(Value::as_str).or_else(|| {
                    meta.get("dsh")
                        .and_then(|d| d.get("host"))
                        .and_then(Value::as_str)
                });
                if let Some(sid) = extract_node_session_id(Some(&meta)) {
                    if !is_synthetic_archive_session(host, Some(sid.as_str())) {
                        connected_sessions.insert(sid);
                    }
                }
            }
        }
    }

    // Duplicate & taxonomy hygiene trackers.
    type AsstTsGroupKey = (String, String, i64);
    type AsstTsGroupEntry = (Option<i64>, String, String);
    let mut root_doc_groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut prompt_groups: BTreeMap<(String, String), Vec<(i64, String)>> = BTreeMap::new();
    let mut asst_ts_groups: BTreeMap<AsstTsGroupKey, Vec<AsstTsGroupEntry>> = BTreeMap::new();
    let mut polluted_memes: Vec<String> = Vec::new();

    for (
        id,
        kind_str,
        author_pk,
        author_role,
        parent_id,
        _vis,
        content,
        meta_json,
        local_meta,
        created_at,
    ) in &node_rows
    {
        *nodes_by_kind.entry(kind_str.clone()).or_insert(0) += 1;
        let eff = expected_vis.get(id).map(String::as_str).unwrap_or("staged");
        if eff == "vault_only" {
            vault_only_nodes += 1;
        } else {
            readable_nodes += 1;
        }
        if actor_roles.get(author_pk) != Some(author_role) {
            author_role_mismatches.push(id.clone());
        }
        let kind = NodeKind::from_stored(kind_str).unwrap_or(NodeKind::Block);
        let vec_eligible = is_vector_indexable_meta(kind, meta_json);
        if !vec_eligible && vec_ids.contains(id) {
            ineligible_vec_rows.push(id.clone());
        }
        let is_raw_dark = eff != "vault_only"
            && matches!(
                kind,
                NodeKind::Block | NodeKind::TurnUser | NodeKind::TurnAssistant
            )
            && !nodes_with_associative.contains(id);
        if is_raw_dark {
            dark_matter_nodes += 1;
        }

        // Substantive eligibility + spine/actionable dark-matter decomposition.
        if eff != "vault_only"
            && readable_predicate_ids.contains(id)
            && (matches!(kind, NodeKind::Block | NodeKind::TurnUser)
                || (kind == NodeKind::TurnAssistant && active_pref_target_ids.contains(id)))
        {
            let parsed_meta = serde_json::from_str::<Value>(meta_json).ok();
            let parsed_local = serde_json::from_str::<Value>(local_meta).ok();
            if !is_noise_content_node(
                kind,
                content,
                meta_json,
                local_meta,
                parsed_meta.as_ref(),
                parsed_local.as_ref(),
            ) {
                substantive_nodes += 1;
                if !nodes_with_associative.contains(id) {
                    let on_connected_spine = if kind == NodeKind::Block {
                        connected_root_docs.contains(&resolve_root_doc(id))
                    } else {
                        let host = parsed_meta.as_ref().and_then(|m| {
                            m.get("host").and_then(Value::as_str).or_else(|| {
                                m.get("dsh")
                                    .and_then(|d| d.get("host"))
                                    .and_then(Value::as_str)
                            })
                        });
                        extract_node_session_id(parsed_meta.as_ref()).is_some_and(|sid| {
                            !is_synthetic_archive_session(host, Some(sid.as_str()))
                                && connected_sessions.contains(&sid)
                        })
                    };
                    if on_connected_spine {
                        spine_connected_dark_matter_nodes += 1;
                    } else {
                        actionable_dark_matter_nodes += 1;
                    }
                }
            }
        }

        // Duplicate root documents (same normalized title + content length bucket or identical content).
        if eff != "vault_only" && kind == NodeKind::Block && parent_id.is_none() {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                let norm_sig = super::schema::sha256_hex(
                    trimmed
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_ascii_lowercase()
                        .as_bytes(),
                );
                root_doc_groups
                    .entry(norm_sig)
                    .or_default()
                    .push(id.clone());
            }
        }

        // Duplicate prompt captures (identical normalized text in same session or within 5s).
        if eff != "vault_only" && kind == NodeKind::TurnUser {
            let norm = content.split_whitespace().collect::<Vec<_>>().join(" ");
            if norm.len() >= 8 {
                let sess = serde_json::from_str::<Value>(meta_json)
                    .ok()
                    .and_then(|v| {
                        v.get("session_id")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned)
                    })
                    .unwrap_or_default();
                let key_hash = super::schema::sha256_hex(norm.to_ascii_lowercase().as_bytes());
                prompt_groups
                    .entry((sess, key_hash))
                    .or_default()
                    .push((*created_at, id.clone()));
            }
        }

        // Duplicate assistant turns (same session, modality, and exact timestamp > 0 with matching
        // turn_index or content prefix, e.g., pre/post model attribution or prose-fence compaction).
        if eff != "vault_only"
            && kind == NodeKind::TurnAssistant
            && readable_predicate_ids.contains(id)
            && *created_at > 0
        {
            if let Ok(meta) = serde_json::from_str::<Value>(meta_json) {
                if let Some(sess) = extract_node_session_id(Some(&meta)) {
                    let modality = meta
                        .get("modality")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .unwrap_or_default();
                    let ti = meta.get("turn_index").and_then(Value::as_i64);
                    let norm_prefix: String = content
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase()
                        .chars()
                        .take(64)
                        .collect();
                    asst_ts_groups
                        .entry((sess, modality, *created_at))
                        .or_default()
                        .push((ti, norm_prefix, id.clone()));
                }
            }
        }

        // Filename / opaque / zero-substance `#meme` hubs.
        if eff != "vault_only" && kind == NodeKind::Meme {
            let trimmed = content.trim();
            let looks_path = trimmed.contains('/') || is_opaque_filename_meme(trimmed);
            let is_pruned = local_meta.contains("\"pruned\"") || meta_json.contains("\"pruned\"");
            if !is_pruned && looks_path {
                polluted_memes.push(id.clone());
            }
        }
    }

    push_issue(
        &mut issues,
        "author_role_mismatch",
        DoctorSeverity::Error,
        author_role_mismatches,
        "Nodes whose stored author_role differs from their actor row in `actors`".into(),
        sample_limit,
    );
    push_issue(
        &mut issues,
        "ineligible_vector_rows",
        DoctorSeverity::Warning,
        ineligible_vec_rows,
        "Ineligible l2_burst snapshot or tool_run rows still present in nodes_vec".into(),
        sample_limit,
    );

    let sem_models: Vec<String> = {
        let mut stmt =
            conn.prepare("SELECT DISTINCT model FROM v8_embedding_meta ORDER BY model")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    if sem_models.len() > 1 {
        push_issue(
            &mut issues,
            "mixed_embedding_models",
            DoctorSeverity::Error,
            sem_models.clone(),
            "Multiple distinct neural models are mixed inside v8_embedding_meta / nodes_semantic_vec".into(),
            sample_limit,
        );
    }

    let duplicate_root_docs: Vec<String> = root_doc_groups
        .into_values()
        .filter(|ids| ids.len() > 1)
        .flat_map(|ids| ids.into_iter().skip(1))
        .collect();
    push_issue(
        &mut issues,
        "duplicate_root_documents",
        DoctorSeverity::Warning,
        duplicate_root_docs,
        "Duplicate readable root documents with identical normalized content".into(),
        sample_limit,
    );

    let mut duplicate_prompts = Vec::new();
    for (_, mut entries) in prompt_groups {
        if entries.len() <= 1 {
            continue;
        }
        entries.sort_by_key(|(ts, _)| *ts);
        let mut prev_ts = entries[0].0;
        for (ts, id) in entries.into_iter().skip(1) {
            if (ts - prev_ts).abs() <= 5_000 {
                duplicate_prompts.push(id);
            }
            prev_ts = ts;
        }
    }
    push_issue(
        &mut issues,
        "duplicate_prompt_captures",
        DoctorSeverity::Warning,
        duplicate_prompts,
        "Duplicate turn_user captures with identical content within 5 seconds (e.g. hook vs backfill)".into(),
        sample_limit,
    );

    let mut duplicate_assistants = Vec::new();
    for (_, entries) in asst_ts_groups {
        if entries.len() <= 1 {
            continue;
        }
        let mut seen_keys: Vec<(Option<i64>, String)> = Vec::new();
        for (ti, prefix, id) in entries {
            let is_dup = seen_keys.iter().any(|(prev_ti, prev_pref)| {
                (ti.is_some() && *prev_ti == ti)
                    || (!prefix.is_empty()
                        && !prev_pref.is_empty()
                        && (prefix == *prev_pref
                            || (prefix.chars().count().min(prev_pref.chars().count()) >= 32
                                && (prefix.starts_with(prev_pref.as_str())
                                    || prev_pref.starts_with(prefix.as_str())))))
            });
            if is_dup {
                duplicate_assistants.push(id);
            } else {
                seen_keys.push((ti, prefix));
            }
        }
    }
    push_issue(
        &mut issues,
        "duplicate_assistant_turns",
        DoctorSeverity::Warning,
        duplicate_assistants,
        "Duplicate readable turn_assistant nodes at identical (session_id, modality, created_at) (e.g. pre/post model attribution or compaction)".into(),
        sample_limit,
    );

    push_issue(
        &mut issues,
        "polluted_meme_hubs",
        DoctorSeverity::Warning,
        polluted_memes,
        "Readable #meme hubs with path-like or opaque filename/date labels".into(),
        sample_limit,
    );

    // 6. Optional full cryptographic signature check.
    if req.verify_signatures {
        let mut bad_node_sigs = Vec::new();
        {
            let mut stmt = conn.prepare(&format!(
                "SELECT {NODE_COLUMNS} FROM nodes WHERE author_sig IS NOT NULL"
            ))?;
            let rows = stmt.query_map([], row_to_node)?;
            for row in rows {
                let n = row?;
                if !signing::verify_node_signature(&n) {
                    bad_node_sigs.push(n.id);
                }
            }
        }
        push_issue(
            &mut issues,
            "invalid_node_signatures",
            DoctorSeverity::Error,
            bad_node_sigs,
            "Signed nodes whose BIP-340 author_sig fails verification against immutable fields"
                .into(),
            sample_limit,
        );

        let mut bad_arrow_sigs = Vec::new();
        for a in &arrows {
            if a.author_sig.is_some() && !signing::verify_arrow_signature(a) {
                bad_arrow_sigs.push(a.id.clone());
            }
        }
        push_issue(
            &mut issues,
            "invalid_arrow_signatures",
            DoctorSeverity::Warning,
            bad_arrow_sigs,
            "Signed arrows whose BIP-340 author_sig does not match their current fields".into(),
            sample_limit,
        );
    }

    // 7. Derived stats & taste snapshot staleness.
    let crawler_inbox_arrows: i64 = conn
        .query_row(
            "SELECT count(*) FROM v8_inbox_markers WHERE inbox_state IN ('unread','surfaced')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let active_memome_flags: i64 = conn
        .query_row(
            "SELECT count(*) FROM v8_memome_flags WHERE expires_at IS NULL OR expires_at > ?1",
            params![now],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let semantic_embedded_nodes: i64 = conn
        .query_row("SELECT count(*) FROM v8_embedding_meta", [], |r| r.get(0))
        .unwrap_or(0);
    let active_embedding_space: Option<String> = conn
        .query_row(
            "SELECT value FROM vault_meta WHERE key = ?1",
            params![super::embedding::ACTIVE_EMBEDDING_SPACE_KEY],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|v| serde_json::from_str::<String>(&v).ok());

    let taste_snapshot_words: Option<i64> = conn
        .query_row(
            "SELECT CAST(json_extract(profile_json, '$.corpus.word_count') AS INTEGER) \
             FROM taste_snapshots WHERE scope = 'global' \
             ORDER BY created_at DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    if taste_snapshot_words == Some(0) && readable_nodes > 10 {
        issues.push(DoctorIssue {
            code: "stale_empty_taste_snapshot".into(),
            severity: DoctorSeverity::Info,
            count: 1,
            summary: format!(
                "Latest global taste_snapshot reports 0 words despite {readable_nodes} readable nodes; run reanalyze_taste"
            ),
            sample_ids: Vec::new(),
        });
    }
    let intentionally_dark_nodes = dark_matter_nodes
        .saturating_sub(actionable_dark_matter_nodes + spine_connected_dark_matter_nodes);
    if actionable_dark_matter_nodes > 0
        && substantive_nodes > 0
        && actionable_dark_matter_nodes * 2 > substantive_nodes
    {
        issues.push(DoctorIssue {
            code: "dark_matter_sparsity".into(),
            severity: DoctorSeverity::Info,
            count: actionable_dark_matter_nodes,
            summary: format!(
                "{actionable_dark_matter_nodes} of {substantive_nodes} substantive nodes have zero associative arrows in their doc/session ({spine_connected_dark_matter_nodes} more inherit a connected spine; {dark_matter_nodes} raw unlinked including {intentionally_dark_nodes} quarantined/noise)"
            ),
            sample_ids: Vec::new(),
        });
    }

    let ok = !issues.iter().any(|i| i.severity == DoctorSeverity::Error);
    Ok(DoctorReport {
        ok,
        checked_at: now,
        stats: DoctorStats {
            total_nodes: node_rows.len(),
            readable_nodes,
            vault_only_nodes,
            total_arrows: arrows.len(),
            active_arrows,
            canon_arrows,
            proposed_arrows,
            pruned_arrows,
            crawler_inbox_arrows: crawler_inbox_arrows.max(0) as usize,
            active_memome_flags: active_memome_flags.max(0) as usize,
            dark_matter_nodes,
            substantive_nodes,
            actionable_dark_matter_nodes,
            spine_connected_dark_matter_nodes,
            intentionally_dark_nodes,
            nodes_by_kind,
            arrows_by_type,
            active_embedding_space,
            semantic_embedded_nodes: semantic_embedded_nodes.max(0) as usize,
            taste_snapshot_words,
        },
        issues,
        fixes: None,
    })
}

impl Vault {
    /// Run a deterministic full-graph invariant audit (`stet doctor`), optionally applying safe
    /// non-destructive repairs to mutable edges, visibility, and derived indexes.
    pub fn doctor_audit(&self, req: DoctorRequest) -> Result<DoctorReport, StoreError> {
        if !req.fix {
            return self.read_only(move |conn| audit_in_conn(conn, &req));
        }

        let fixes = self.writer.write_value(move |tx| {
            let mut summary = DoctorFixSummary::default();

            // 1. Drop legacy arrow lock triggers if present.
            tx.execute_batch(
                "DROP TRIGGER IF EXISTS arrows_identity_immutable;
                 DROP TRIGGER IF EXISTS arrows_no_delete;",
            )?;

            // 2. Delete dangling arrows and meta-arrow cycles via safe `delete_arrow_in_tx`.
            let node_ids: BTreeSet<String> = {
                let mut stmt = tx.prepare("SELECT id FROM nodes")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
            };
            let arrows: Vec<Arrow> = {
                let mut stmt = tx.prepare(&format!(
                    "SELECT {ARROW_COLUMNS} FROM arrows ORDER BY created_at, id"
                ))?;
                let rows = stmt.query_map([], row_to_arrow)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let arrow_ids: BTreeSet<String> = arrows.iter().map(|a| a.id.clone()).collect();

            let mut bad_ids: BTreeSet<String> = BTreeSet::new();
            for a in &arrows {
                let src_ok = node_ids.contains(&a.source_id) || arrow_ids.contains(&a.source_id);
                let dst_ok = node_ids.contains(&a.target_id) || arrow_ids.contains(&a.target_id);
                if !src_ok || !dst_ok || a.source_id == a.target_id {
                    bad_ids.insert(a.id.clone());
                }
            }
            for cid in find_meta_arrow_cycles(&arrows) {
                bad_ids.insert(cid);
            }
            for bid in bad_ids {
                if super::arrow_in_tx(tx, &bid)?.is_some() {
                    let res = delete_arrow_in_tx(
                        tx,
                        &DeleteArrowRequest {
                            arrow_id: bid,
                            actor_pubkey: None,
                            cascade_meta_arrows: Some(true),
                        },
                    )?;
                    summary.deleted_dangling_arrows += res.deleted_arrow_ids.len();
                }
            }

            // 3. Fold exact duplicate active `(source_id, target_id, role, type)` arrows, pooling
            //    witnesses and max weight/hits onto the highest-standing earliest survivor.
            let remaining_arrows: Vec<Arrow> = {
                let mut stmt = tx.prepare(&format!(
                    "SELECT {ARROW_COLUMNS} FROM arrows \
                     WHERE status <> 'pruned' AND valid_until IS NULL \
                     ORDER BY created_at, id"
                ))?;
                let rows = stmt.query_map([], row_to_arrow)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut groups: BTreeMap<(String, String, String, String), Vec<Arrow>> =
                BTreeMap::new();
            for a in remaining_arrows {
                groups
                    .entry((
                        a.source_id.clone(),
                        a.target_id.clone(),
                        a.role.as_str().to_owned(),
                        a.arrow_type.as_str().to_owned(),
                    ))
                    .or_default()
                    .push(a);
            }
            for (_, mut group) in groups {
                if group.len() <= 1 {
                    continue;
                }
                group.sort_by(|a, b| {
                    let rank = |s: ArrowStatus| match s {
                        ArrowStatus::Canon => 0,
                        ArrowStatus::Proposed => 1,
                        ArrowStatus::Pruned => 2,
                    };
                    rank(a.status)
                        .cmp(&rank(b.status))
                        .then_with(|| a.created_at.cmp(&b.created_at))
                        .then_with(|| a.id.cmp(&b.id))
                });
                let mut survivor_opt: Option<Arrow> = None;
                let mut rest_dups: Vec<Arrow> = Vec::new();
                for cand in group {
                    if super::arrow_in_tx(tx, &cand.id)?.is_none() {
                        continue;
                    }
                    if survivor_opt.is_none() {
                        survivor_opt = Some(cand);
                    } else {
                        rest_dups.push(cand);
                    }
                }
                let Some(survivor) = survivor_opt else {
                    continue;
                };
                if rest_dups.is_empty() {
                    continue;
                }
                let mut max_w = survivor.weight;
                let mut max_ch = survivor.canon_hits;
                let mut max_gh = survivor.ghost_hits;
                for dup in rest_dups {
                    if super::arrow_in_tx(tx, &dup.id)?.is_none() {
                        continue;
                    }
                    max_w = max_w.max(dup.weight);
                    max_ch = max_ch.max(dup.canon_hits);
                    max_gh = max_gh.max(dup.ghost_hits);
                    // Pool witnesses onto survivor before deleting duplicate.
                    let witnesses: Vec<(String, i64, String, i64)> = {
                        let mut stmt = tx.prepare(
                            "SELECT content_node_id, survived, session_day, created_at \
                             FROM arrow_witnesses WHERE arrow_id = ?1",
                        )?;
                        let rows = stmt.query_map(params![dup.id], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                        })?;
                        rows.collect::<rusqlite::Result<Vec<_>>>()?
                    };
                    for (cnid, surv, sday, wts) in witnesses {
                        tx.execute(
                            "INSERT INTO arrow_witnesses(content_node_id, arrow_id, survived, session_day, created_at) \
                             VALUES (?1, ?2, ?3, ?4, ?5) \
                             ON CONFLICT(content_node_id, arrow_id) DO UPDATE SET \
                               survived = MAX(arrow_witnesses.survived, excluded.survived)",
                            params![cnid, survivor.id, surv, sday, wts],
                        )?;
                    }
                    let _ = delete_arrow_in_tx(
                        tx,
                        &DeleteArrowRequest {
                            arrow_id: dup.id,
                            actor_pubkey: None,
                            cascade_meta_arrows: Some(true),
                        },
                    )?;
                    summary.deduplicated_arrows += 1;
                }
                if super::arrow_in_tx(tx, &survivor.id)?.is_some() {
                    tx.execute(
                        "UPDATE arrows SET weight = ?1, canon_hits = ?2, ghost_hits = ?3 WHERE id = ?4",
                        params![max_w, max_ch, max_gh, survivor.id],
                    )?;
                }
            }

            // 4. Retire unretired outgoing assertions on targets of canon `supersedes` arrows.
            let sup_targets: Vec<(String, i64, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT target_id, valid_from, id FROM arrows \
                     WHERE status = 'canon' AND type = 'supersedes'",
                )?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for (tid, vf, sid) in sup_targets {
                summary.retired_superseded_outgoing += tx.execute(
                    "UPDATE arrows SET valid_until = ?1 \
                     WHERE source_id = ?2 AND id <> ?3 AND status <> 'pruned' \
                       AND valid_from < ?1 AND (valid_until IS NULL OR valid_until > ?1)",
                    params![vf, tid, sid],
                )?;
            }

            // 4b. Soft-prune redundant duplicate readable `turn_assistant` copies sharing identical
            //     `(session_id, modality, visibility, created_at > 0)` and matching `turn_index` or
            //     content prefix, keeping the richest copy (human-canon stance > model > longer text).
            //     Never touches immutable signed node content or human-canon stance arrows.
            {
                let mut stmt = tx.prepare(&format!(
                    "SELECT n.id, n.created_at, n.content, n.meta_json, n.local_meta_json, \
                            ev.effective_visibility, \
                            CASE WHEN {ACTIVE_HUMAN_PREFERENCE_TARGET_EXISTS} THEN 1 ELSE 0 END \
                     FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'turn_assistant' \
                       AND n.created_at > 0 \
                       AND {READABLE_PREDICATE} \
                     ORDER BY n.created_at ASC, n.id ASC"
                ))?;
                #[allow(clippy::type_complexity)]
                let rows: Vec<(String, i64, String, String, String, String, bool)> = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get::<_, i64>(6)? != 0,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);

                #[allow(clippy::type_complexity)]
                let mut by_slot: BTreeMap<
                    (String, String, String, i64),
                    Vec<(String, Option<i64>, String, Option<String>, usize, bool, String)>,
                > = BTreeMap::new();
                for (id, ts, content, meta_json, local_meta_json, eff_vis, has_canon_stance) in rows
                {
                    let Ok(meta) = serde_json::from_str::<Value>(&meta_json) else {
                        continue;
                    };
                    let Some(sess) = extract_node_session_id(Some(&meta)) else {
                        continue;
                    };
                    let modality = meta
                        .get("modality")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .unwrap_or_default();
                    let ti = meta.get("turn_index").and_then(Value::as_i64);
                    let model = meta
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .or_else(|| {
                            serde_json::from_str::<Value>(&local_meta_json)
                                .ok()
                                .and_then(|v| {
                                    v.get("resolved_model")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(ToOwned::to_owned)
                                })
                        });
                    let norm_prefix: String = content
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase()
                        .chars()
                        .take(64)
                        .collect();
                    let char_len = content.chars().count();
                    by_slot
                        .entry((sess, modality, eff_vis, ts))
                        .or_default()
                        .push((
                            id,
                            ti,
                            norm_prefix,
                            model,
                            char_len,
                            has_canon_stance,
                            local_meta_json,
                        ));
                }

                for (_, mut group) in by_slot {
                    if group.len() <= 1 {
                        continue;
                    }
                    // Best survivor first: human-canon stance > longer content > has model > id.
                    group.sort_by(|a, b| {
                        b.5.cmp(&a.5)
                            .then_with(|| b.4.cmp(&a.4))
                            .then_with(|| b.3.is_some().cmp(&a.3.is_some()))
                            .then_with(|| a.0.cmp(&b.0))
                    });
                    #[allow(clippy::type_complexity)]
                    let mut survivors: Vec<(String, Option<i64>, String, Option<String>, String)> =
                        Vec::new();
                    for (id, ti, prefix, model, _len, has_canon_stance, local_meta_json) in group {
                        let matched_survivor_idx = survivors.iter().position(|(_, sti, spref, _, _)| {
                            (ti.is_some() && *sti == ti)
                                || (!prefix.is_empty()
                                    && !spref.is_empty()
                                    && (prefix == *spref
                                        || (prefix.chars().count().min(spref.chars().count()) >= 32
                                            && (prefix.starts_with(spref.as_str())
                                                || spref.starts_with(prefix.as_str())))))
                        });
                        if let Some(sidx) = matched_survivor_idx {
                            // Never soft-prune a node that itself carries a human-canon stance.
                            if has_canon_stance {
                                survivors.push((id, ti, prefix, model, local_meta_json));
                                continue;
                            }
                            // Propagate resolved_model onto survivor if survivor lacked one.
                            if let Some(ref dup_model) = model {
                                if survivors[sidx].3.is_none() {
                                    let mut slm = serde_json::from_str::<Value>(&survivors[sidx].4)
                                        .ok()
                                        .and_then(|v| v.as_object().cloned())
                                        .unwrap_or_default();
                                    slm.insert("resolved_model".to_owned(), serde_json::json!(dup_model));
                                    let updated_slm = Value::Object(slm).to_string();
                                    tx.execute(
                                        "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                                        params![&updated_slm, &survivors[sidx].0],
                                    )?;
                                    survivors[sidx].3 = Some(dup_model.clone());
                                    survivors[sidx].4 = updated_slm;
                                }
                            }
                            // Soft-prune redundant duplicate in local_meta_json (leaves immutable
                            // signed content/meta_json untouched) and prune its bot-proposed arrows.
                            let mut dlm = serde_json::from_str::<Value>(&local_meta_json)
                                .ok()
                                .and_then(|v| v.as_object().cloned())
                                .unwrap_or_default();
                            dlm.insert("ui_state".to_owned(), serde_json::json!("pruned"));
                            dlm.insert(
                                "pruned_duplicate_of".to_owned(),
                                serde_json::json!(&survivors[sidx].0),
                            );
                            tx.execute(
                                "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                                params![Value::Object(dlm).to_string(), &id],
                            )?;
                            tx.execute(
                                "UPDATE arrows SET status = 'pruned', weight = -1.0 \
                                 WHERE source_id = ?1 AND status = 'proposed'",
                                params![&id],
                            )?;
                            tx.execute(
                                "UPDATE arrows SET status = 'pruned', weight = -1.0 \
                                 WHERE target_id = ?1 AND status = 'proposed'",
                                params![&id],
                            )?;
                            summary.pruned_duplicate_assistants += 1;
                        } else {
                            survivors.push((id, ti, prefix, model, local_meta_json));
                        }
                    }
                }
            }

            // 5. Recompute materialized effective visibility & purge vault_only semantic vectors.
            recompute_all_effective_visibility_in_tx(tx)?;
            summary.visibility_recomputed = true;
            summary.purged_vault_only_vectors = purge_vault_only_semantic_vectors_in_conn(tx)?;

            // 6. Rebuild missing FTS rows and missing/ineligible vector rows.
            //    Use a linear O(N) scan of `nodes_fts` rather than `NOT EXISTS (SELECT 1 FROM
            //    nodes_fts WHERE id = n.id)` because `nodes_fts.id` is UNINDEXED in FTS5 and a
            //    correlated subquery degenerates to O(N^2) full-table scans on large vaults.
            let existing_fts_ids: std::collections::HashSet<String> = {
                let mut stmt = tx.prepare("SELECT id FROM nodes_fts")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<std::collections::HashSet<_>>>()?
            };
            let missing_fts_rows: Vec<(String, String)> = {
                let mut stmt = tx.prepare("SELECT id, content FROM nodes")?;
                let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                let mut out = Vec::new();
                for row in rows {
                    let (nid, content) = row?;
                    if !existing_fts_ids.contains(&nid) {
                        out.push((nid, content));
                    }
                }
                out
            };
            for (nid, content) in missing_fts_rows {
                tx.execute(
                    "INSERT INTO nodes_fts(id, content) VALUES (?1, ?2)",
                    params![nid, content],
                )?;
                summary.rebuilt_fts_rows += 1;
            }

            let ineligible_ids: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT id FROM nodes \
                     WHERE kind = 'tool_run' \
                        OR COALESCE(json_extract(meta_json, '$.snapshot_role'), '') = 'l2_burst'",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for nid in ineligible_ids {
                let removed =
                    tx.execute("DELETE FROM nodes_vec WHERE node_id = ?1", params![nid])?;
                let _ = tx.execute(
                    "DELETE FROM nodes_semantic_vec WHERE node_id = ?1",
                    params![nid],
                )?;
                let _ = tx.execute(
                    "DELETE FROM v8_embedding_meta WHERE node_id = ?1",
                    params![nid],
                )?;
                summary.purged_ineligible_vec_rows += removed;
            }

            for (nid, content) in nodes_missing_vectors(tx)? {
                if index_node_vector(tx, &nid, &content)? {
                    summary.rebuilt_vec_rows += 1;
                }
            }

            Ok(summary)
        })?;

        let mut report = self.read_only(move |conn| audit_in_conn(conn, &req))?;
        report.fixes = Some(fixes);
        Ok(report)
    }
}
