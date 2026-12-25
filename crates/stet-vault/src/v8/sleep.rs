//! Ontology "Sleep Cycle" (`SPEC.md` §9.5–§9.6 `align_memes` & 1-off noise decay).
//!
//! Runs a deterministic three-signal alignment pass across readable `kind = 'meme'` hubs:
//! 1. **Lexical Stem & Vector Cosine Similarity:** stem-normalized token equivalence (collapsing
//!    hyphen/whitespace/plural drift such as `#ai-safety` vs `#ai safety` vs `#ai safeties`) plus
//!    `nodes_vec` cosine similarity when two memes share the same embedding space (`v8_embedding_meta`
//!    neural model or both local hash vectors).
//! 2. **Structural Neighborhood Overlap:** Overlap/Jaccard coefficient across content nodes tagged
//!    with each meme and shared associative targets (`supports`, `contradicts`, `abstracts`,
//!    `synthesizes`).
//! 3. **Explicit `associative.aliases` Arrows:** boosts or locks equivalence pairs already linked.
//!
//! When a pair clears `similarity_threshold` (default `0.68`):
//! - Selects the canonical hub deterministically (`canon_tag_count`, `total_tag_count`, earlier
//!   `created_at`, shorter label, lexical `id`).
//! - Emits an `associative.aliases` arrow (`duplicate -> canonical`) and, when `auto_fold` is true,
//!   re-homes `tagged_with` coverage onto the canonical hub while pooling `arrow_witnesses`
//!   losslessly and retiring redundant `proposed` duplicate tags via `valid_until = now`.
//! - Decays unreinforced 1-off `proposed` `tagged_with` noise arrows older than `noise_min_age_ms`
//!   (default 7 days; human `canon` tags are never decayed).

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::store::StoreError;

use super::embedding::{cosine_similarity, vector_from_blob, EMBEDDING_DIM};
use super::model::{
    ArrowRole, ArrowStatus, ArrowType, AttestationStanding, AuthorRole, NewArrow, Node,
};
use super::protocol::{insert_root_attestation_in_tx, upsert_witness_if_source_node_in_tx};
use super::retrieval::semantic_embedding_models;
use super::{
    ensure_derived_actor_in_tx, insert_arrow_returning_id_in_tx, now_ms, root_seed, row_to_node,
    Vault,
};

const DEFAULT_SIMILARITY_THRESHOLD: f64 = 0.68;
const DEFAULT_NOISE_MIN_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
const NOISE_DECAY_FACTOR: f64 = 0.5;
const NOISE_RETIRE_WEIGHT_FLOOR: f64 = 0.08;

/// Request to run an ontology consolidation & noise-decay sleep cycle (`align_memes`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlignMemesRequest {
    /// Minimum combined 3-signal alignment score in `(0.0, 1.0]` (default `0.68`).
    #[serde(default)]
    pub similarity_threshold: Option<f64>,
    /// Minimum age in ms before an unreinforced 1-off `proposed` tag decays (default 7 days).
    #[serde(default)]
    pub noise_min_age_ms: Option<i64>,
    /// Re-home incoming `tagged_with` arrows & pool `arrow_witnesses` onto the canonical hub (default `true`).
    #[serde(default)]
    pub auto_fold: Option<bool>,
    /// Compute candidate alignments and noise arrows without mutating SQLite.
    #[serde(default)]
    pub dry_run: bool,
}

/// One folded or proposed `#meme` equivalence pair produced by `align_memes`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlignedMemePair {
    pub canonical_meme_id: String,
    pub canonical_label: String,
    pub duplicate_meme_id: String,
    pub duplicate_label: String,
    pub score: f64,
    pub stem_similarity: f64,
    pub vector_similarity: f64,
    pub neighborhood_overlap: f64,
    pub alias_arrow_id: Option<String>,
    pub rehomed_tag_count: usize,
}

/// Outcome of `align_memes`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlignMemesOutcome {
    pub dry_run: bool,
    pub scanned_memes: usize,
    pub aligned_pairs: Vec<AlignedMemePair>,
    pub decayed_arrow_ids: Vec<String>,
    pub retired_noise_arrow_ids: Vec<String>,
}

fn stem_token(raw: &str) -> String {
    let w = raw.trim().to_ascii_lowercase();
    if w.len() > 4 && w.ends_with("ies") {
        format!("{}y", &w[..w.len() - 3])
    } else if w.len() > 4
        && w.ends_with("es")
        && (w.ends_with("ses") || w.ends_with("xes") || w.ends_with("ches") || w.ends_with("shes"))
    {
        w[..w.len() - 2].to_owned()
    } else if w.len() > 3
        && w.ends_with('s')
        && !w.ends_with("ss")
        && !w.ends_with("us")
        && !w.ends_with("is")
    {
        w[..w.len() - 1].to_owned()
    } else {
        w
    }
}

fn normalized_meme_stems(label: &str) -> BTreeSet<String> {
    label
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .map(stem_token)
        .filter(|s| !s.is_empty())
        .collect()
}

fn jaccard_set(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    if inter == 0 {
        return 0.0;
    }
    let union = a.union(b).count();
    inter as f64 / union.max(1) as f64
}

fn overlap_coeff(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    if inter == 0 {
        return 0.0;
    }
    let min_len = a.len().min(b.len());
    inter as f64 / min_len.max(1) as f64
}

fn load_meme_vectors(
    conn: &Connection,
    ids: &[String],
    sem_models: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, [f32; EMBEDDING_DIM]>, StoreError> {
    let mut out = BTreeMap::new();
    let mut lex_stmt = conn.prepare("SELECT embedding FROM nodes_vec WHERE node_id = ?1")?;
    let mut sem_stmt =
        conn.prepare("SELECT embedding FROM nodes_semantic_vec WHERE node_id = ?1")?;
    for id in ids {
        let blob = if sem_models.contains_key(id) {
            match sem_stmt
                .query_row(params![id], |r| r.get::<_, Vec<u8>>(0))
                .optional()?
            {
                Some(b) => Some(b),
                None => lex_stmt
                    .query_row(params![id], |r| r.get::<_, Vec<u8>>(0))
                    .optional()?,
            }
        } else {
            lex_stmt
                .query_row(params![id], |r| r.get::<_, Vec<u8>>(0))
                .optional()?
        };
        if let Some(blob) = blob {
            if let Some(vec) = vector_from_blob(&blob) {
                out.insert(id.clone(), vec);
            }
        }
    }
    Ok(out)
}

#[derive(Clone)]
struct IncomingTagRow {
    arrow_id: String,
    source_id: String,
    author_pubkey: String,
    status: ArrowStatus,
    weight: f64,
    votes: i64,
    canon_hits: i64,
    ghost_hits: i64,
    valid_from: i64,
    created_at: i64,
}

fn hub_rank(
    m: &Node,
    incoming_tags: &BTreeMap<String, Vec<IncomingTagRow>>,
) -> (
    usize,
    usize,
    i64,
    std::cmp::Reverse<usize>,
    std::cmp::Reverse<String>,
) {
    let tags = incoming_tags.get(&m.id).map(Vec::as_slice).unwrap_or(&[]);
    let canon_cnt = tags
        .iter()
        .filter(|t| t.status == ArrowStatus::Canon)
        .count();
    let total_cnt = tags.len();
    (
        canon_cnt,
        total_cnt,
        -m.created_at,
        std::cmp::Reverse(m.content.len()),
        std::cmp::Reverse(m.id.clone()),
    )
}

fn resolve_canon(start: &str, canon_of: &BTreeMap<String, String>) -> String {
    let mut cur = start.to_owned();
    let mut visited = BTreeSet::new();
    while visited.insert(cur.clone()) {
        if let Some(next) = canon_of.get(&cur) {
            cur = next.clone();
        } else {
            break;
        }
    }
    cur
}

fn load_active_incoming_tags_for_meme_in_tx(
    tx: &Transaction<'_>,
    meme_id: &str,
) -> Result<Vec<IncomingTagRow>, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT a.id, a.source_id, a.author_pubkey, a.status, a.weight, a.votes, \
                a.canon_hits, a.ghost_hits, a.valid_from, a.created_at \
         FROM arrows a \
         JOIN node_effective_visibility ev_s ON ev_s.node_id = a.source_id \
         LEFT JOIN node_effective_visibility ev_t ON ev_t.node_id = a.target_id \
         WHERE a.target_id = ?1 AND a.role = 'associative' AND a.type = 'tagged_with' \
           AND a.status <> 'pruned' AND a.valid_until IS NULL \
           AND ev_s.effective_visibility <> 'vault_only' \
           AND COALESCE(ev_t.effective_visibility, 'public') <> 'vault_only' \
         ORDER BY a.created_at, a.id",
    )?;
    let rows = stmt.query_map(params![meme_id], |r| {
        Ok(IncomingTagRow {
            arrow_id: r.get(0)?,
            source_id: r.get(1)?,
            author_pubkey: r.get(2)?,
            status: ArrowStatus::from_stored(&r.get::<_, String>(3)?).map_err(super::stored_err)?,
            weight: r.get(4)?,
            votes: r.get(5)?,
            canon_hits: r.get(6)?,
            ghost_hits: r.get(7)?,
            valid_from: r.get(8)?,
            created_at: r.get(9)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn repoint_prior_aliases_in_tx(
    tx: &Transaction<'_>,
    dup_id: &str,
    canon_id: &str,
    root_pubkey: &str,
    auto_fold: bool,
    now: i64,
) -> Result<(), StoreError> {
    let prior_aliases: Vec<(String, String, ArrowStatus, i64, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT a.id, a.source_id, a.status, a.created_at, a.valid_from \
             FROM arrows a \
             JOIN node_effective_visibility ev_s ON ev_s.node_id = a.source_id \
             WHERE a.target_id = ?1 AND a.role = 'associative' AND a.type = 'aliases' \
               AND a.status <> 'pruned' AND a.valid_until IS NULL \
               AND ev_s.effective_visibility <> 'vault_only' \
             ORDER BY a.created_at, a.id",
        )?;
        let rows = stmt.query_map(params![dup_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                ArrowStatus::from_stored(&r.get::<_, String>(2)?).map_err(super::stored_err)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    for (old_aid, alias_src, old_status, old_created, old_valid_from) in prior_aliases {
        let retire_ts = now
            .max(old_created.saturating_add(1))
            .max(old_valid_from.saturating_add(1));
        tx.execute(
            "UPDATE arrows SET valid_until = ?1 WHERE id = ?2 AND valid_until IS NULL",
            params![retire_ts, old_aid],
        )?;
        if alias_src == canon_id {
            continue;
        }
        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM arrows \
                 WHERE source_id = ?1 AND target_id = ?2 \
                   AND role = 'associative' AND type = 'aliases' \
                   AND status <> 'pruned' AND valid_until IS NULL \
                 LIMIT 1",
                params![alias_src, canon_id],
                |r| r.get(0),
            )
            .optional()?;
        if existing.is_none() {
            let status = if auto_fold || old_status == ArrowStatus::Canon {
                ArrowStatus::Canon
            } else {
                ArrowStatus::Proposed
            };
            let author_pubkey = if status == ArrowStatus::Proposed {
                ensure_derived_actor_in_tx(tx, AuthorRole::Bot, "stet:autowire")?.pubkey
            } else {
                root_pubkey.to_owned()
            };
            let minted = insert_arrow_returning_id_in_tx(
                tx,
                &NewArrow {
                    id: String::new(),
                    source_id: alias_src.clone(),
                    target_id: canon_id.to_owned(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Aliases,
                    author_pubkey,
                    status,
                    rationale: Some(format!(
                        "align_memes repointed transitive alias via `{dup_id}` -> `{canon_id}`"
                    )),
                    meta_json: Some(
                        json!({
                            "origin": "align_memes_repoint",
                            "repointed_from_meme_id": dup_id,
                        })
                        .to_string(),
                    ),
                    valid_from: now,
                    valid_until: None,
                    created_at: now,
                },
            )?;
            if status == ArrowStatus::Canon {
                insert_root_attestation_in_tx(tx, &minted, AttestationStanding::Canon, None, now)?;
            }
            upsert_witness_if_source_node_in_tx(tx, &alias_src, &minted, true, now)?;
        }
    }
    Ok(())
}

fn rehome_tags_and_pool_witnesses_in_tx(
    tx: &Transaction<'_>,
    dup_id: &str,
    canon_id: &str,
    incoming: &[IncomingTagRow],
    root_pubkey: &str,
    now: i64,
) -> Result<usize, StoreError> {
    let mut rehomed = 0usize;
    for tag in incoming {
        let retire_ts = now
            .max(tag.created_at.saturating_add(1))
            .max(tag.valid_from.saturating_add(1));
        if tag.source_id == canon_id {
            tx.execute(
                "UPDATE arrows SET valid_until = ?1 WHERE id = ?2 AND valid_until IS NULL",
                params![retire_ts, tag.arrow_id],
            )?;
            rehomed += 1;
            continue;
        }
        // Ensure `source_id -> canon_id` `tagged_with` arrow exists with at least `tag.status` / `tag.weight`.
        let existing_canon_tag: Option<(String, String, f64, i64, i64)> = tx
            .query_row(
                "SELECT id, status, weight, canon_hits, ghost_hits FROM arrows \
                 WHERE source_id = ?1 AND target_id = ?2 \
                   AND role = 'associative' AND type = 'tagged_with' \
                   AND status <> 'pruned' AND valid_until IS NULL \
                 ORDER BY created_at, id LIMIT 1",
                params![tag.source_id, canon_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;

        let target_arrow_id = match existing_canon_tag {
            Some((aid, cur_status, cur_w, cur_ch, cur_gh)) => {
                let merged_w = cur_w.max(tag.weight);
                let merged_ch = cur_ch.max(tag.canon_hits);
                let merged_gh = cur_gh.max(tag.ghost_hits);
                let promote_to_canon = tag.status == ArrowStatus::Canon && cur_status != "canon";
                if promote_to_canon {
                    tx.execute(
                        "UPDATE arrows SET status = 'canon', weight = ?1, canon_hits = ?2, ghost_hits = ?3 WHERE id = ?4",
                        params![merged_w.max(1.0), merged_ch, merged_gh, aid],
                    )?;
                    insert_root_attestation_in_tx(tx, &aid, AttestationStanding::Canon, None, now)?;
                } else {
                    tx.execute(
                        "UPDATE arrows SET weight = ?1, canon_hits = ?2, ghost_hits = ?3 WHERE id = ?4",
                        params![merged_w, merged_ch, merged_gh, aid],
                    )?;
                }
                aid
            }
            None => {
                let signer_pubkey = if tag.status == ArrowStatus::Proposed {
                    // Never sign rehomed `proposed` arrows with the human `root_pubkey`: preserve
                    // the original local derived bot actor if available, else use `stet:autowire`.
                    let is_local_bot: bool = tx
                        .query_row(
                            "SELECT 1 FROM actors \
                             WHERE pubkey = ?1 AND author_role = 'bot' \
                               AND key_origin = 'derived_child' AND operator_key = ?2",
                            params![tag.author_pubkey, root_pubkey],
                            |_| Ok(true),
                        )
                        .optional()?
                        .unwrap_or(false);
                    if is_local_bot {
                        tag.author_pubkey.clone()
                    } else {
                        ensure_derived_actor_in_tx(tx, AuthorRole::Bot, "stet:autowire")?.pubkey
                    }
                } else {
                    root_pubkey.to_owned()
                };
                let aid = insert_arrow_returning_id_in_tx(
                    tx,
                    &NewArrow {
                        id: String::new(),
                        source_id: tag.source_id.clone(),
                        target_id: canon_id.to_owned(),
                        role: ArrowRole::Associative,
                        arrow_type: ArrowType::TaggedWith,
                        author_pubkey: signer_pubkey,
                        status: tag.status,
                        rationale: Some(format!("folded from alias meme `{dup_id}`")),
                        meta_json: Some(
                            json!({
                                "origin": "align_memes_fold",
                                "folded_from_meme_id": dup_id,
                            })
                            .to_string(),
                        ),
                        valid_from: now,
                        valid_until: None,
                        created_at: now,
                    },
                )?;
                if tag.status == ArrowStatus::Canon {
                    insert_root_attestation_in_tx(tx, &aid, AttestationStanding::Canon, None, now)?;
                }
                tx.execute(
                    "UPDATE arrows SET weight = ?1, canon_hits = ?2, ghost_hits = ?3 WHERE id = ?4",
                    params![tag.weight, tag.canon_hits, tag.ghost_hits, aid],
                )?;
                aid
            }
        };

        // Pool `arrow_witnesses` from `tag.arrow_id` onto `target_arrow_id` losslessly!
        let witnesses: Vec<(String, i64, String, i64)> = {
            let mut wstmt = tx.prepare(
                "SELECT content_node_id, survived, session_day, created_at \
                 FROM arrow_witnesses WHERE arrow_id = ?1",
            )?;
            let rows = wstmt.query_map(params![tag.arrow_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (content_nid, survived, s_day, w_ts) in witnesses {
            tx.execute(
                "INSERT INTO arrow_witnesses(content_node_id, arrow_id, survived, session_day, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT(content_node_id, arrow_id) DO UPDATE SET \
                   survived = MAX(arrow_witnesses.survived, excluded.survived)",
                params![content_nid, target_arrow_id, survived, s_day, w_ts],
            )?;
        }

        // Retire duplicate `tagged_with` arrow via bi-temporal `valid_until` without deleting history.
        tx.execute(
            "UPDATE arrows SET valid_until = ?1 WHERE id = ?2 AND valid_until IS NULL",
            params![retire_ts, tag.arrow_id],
        )?;
        rehomed += 1;
    }
    Ok(rehomed)
}

impl Vault {
    /// Run the deterministic `align_memes` ontology sleep cycle (`SPEC.md` §9.5–§9.6):
    /// folds synonym/near-duplicate `#meme` hubs via 3-signal alignment (`aliases` + witness pooling)
    /// and decays aged 1-off unreinforced `proposed` noise arrows.
    pub fn align_memes(&self, request: AlignMemesRequest) -> Result<AlignMemesOutcome, StoreError> {
        let threshold = request
            .similarity_threshold
            .unwrap_or(DEFAULT_SIMILARITY_THRESHOLD);
        if !(threshold.is_finite() && threshold > 0.0 && threshold <= 1.0) {
            return Err(StoreError::InvalidInput(
                "similarity_threshold must be in (0.0, 1.0]".into(),
            ));
        }
        let noise_min_age_ms = request
            .noise_min_age_ms
            .unwrap_or(DEFAULT_NOISE_MIN_AGE_MS)
            .max(0);
        let auto_fold = request.auto_fold.unwrap_or(true);
        let dry_run = request.dry_run;

        self.writer.write_value(move |tx| {
            let now = now_ms();
            let memes: Vec<Node> = {
                let mut stmt = tx.prepare(
                    "SELECT n.id, n.kind, n.author_pubkey, n.author_role, n.parent_id, \
                            n.span_start, n.span_end, n.content, n.visibility, n.publish_after, \
                            n.meta_json, n.created_at, n.author_sig, n.local_meta_json \
                     FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'meme' \
                       AND ev.effective_visibility <> 'vault_only' \
                       AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
                       AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                     ORDER BY n.created_at, n.id",
                )?;
                let rows = stmt.query_map([], row_to_node)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };

            let meme_ids: Vec<String> = memes.iter().map(|m| m.id.clone()).collect();
            let meme_id_set: BTreeSet<String> = meme_ids.iter().cloned().collect();
            let sem_models = semantic_embedding_models(tx)?;
            let vectors = load_meme_vectors(tx, &meme_ids, &sem_models)?;

            // Gather active incoming `tagged_with` arrows and associative neighborhood per meme
            // strictly over non-`vault_only` endpoints so private nodes/edges never leak into alignment.
            let mut incoming_tags: BTreeMap<String, Vec<IncomingTagRow>> = BTreeMap::new();
            let mut neighborhood: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            let mut existing_aliases: BTreeMap<(String, String), ArrowStatus> = BTreeMap::new();
            let mut directed_canon_aliases: Vec<(String, String)> = Vec::new();

            {
                let mut stmt = tx.prepare(
                    "SELECT a.id, a.source_id, a.target_id, a.type, a.status, a.weight, a.votes, \
                            a.canon_hits, a.ghost_hits, a.created_at, a.valid_from, a.author_pubkey \
                     FROM arrows a \
                     JOIN node_effective_visibility ev_s ON ev_s.node_id = a.source_id \
                     LEFT JOIN node_effective_visibility ev_t ON ev_t.node_id = a.target_id \
                     WHERE a.role = 'associative' AND a.status <> 'pruned' AND a.valid_until IS NULL \
                       AND ev_s.effective_visibility <> 'vault_only' \
                       AND COALESCE(ev_t.effective_visibility, 'public') <> 'vault_only' \
                     ORDER BY a.created_at, a.id",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        ArrowStatus::from_stored(&r.get::<_, String>(4)?).map_err(super::stored_err)?,
                        r.get::<_, f64>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, i64>(7)?,
                        r.get::<_, i64>(8)?,
                        r.get::<_, i64>(9)?,
                        r.get::<_, i64>(10)?,
                        r.get::<_, String>(11)?,
                    ))
                })?;
                for row in rows {
                    let (aid, src, dst, atype, status, weight, votes, ch, gh, ts, vf, apk) = row?;
                    if atype == "tagged_with" && meme_id_set.contains(&dst) {
                        incoming_tags.entry(dst.clone()).or_default().push(IncomingTagRow {
                            arrow_id: aid,
                            source_id: src.clone(),
                            author_pubkey: apk,
                            status,
                            weight,
                            votes,
                            canon_hits: ch,
                            ghost_hits: gh,
                            valid_from: vf,
                            created_at: ts,
                        });
                        neighborhood.entry(dst).or_default().insert(src);
                    } else if atype == "aliases" && meme_id_set.contains(&src) && meme_id_set.contains(&dst) {
                        if status == ArrowStatus::Canon && src != dst {
                            directed_canon_aliases.push((src.clone(), dst.clone()));
                        }
                        let key = if src <= dst { (src, dst) } else { (dst, src) };
                        existing_aliases.insert(key, status);
                    } else {
                        if meme_id_set.contains(&src) {
                            neighborhood
                                .entry(src.clone())
                                .or_default()
                                .insert(format!("{atype}:{dst}"));
                        }
                        if meme_id_set.contains(&dst) {
                            neighborhood
                                .entry(dst)
                                .or_default()
                                .insert(format!("in:{atype}:{src}"));
                        }
                    }
                }
            }

            // Pre-seed transitive canonical map only for prior `canon` aliases whose duplicate
            // hub already has zero remaining active incoming tags (so manual `aliases` arrows
            // with un-rehomed tags still fold cleanly during this pass).
            let mut canon_of: BTreeMap<String, String> = BTreeMap::new();
            for (src, dst) in directed_canon_aliases {
                if incoming_tags.get(&src).is_none_or(Vec::is_empty) {
                    canon_of.insert(src, dst);
                }
            }

            let stems_by_id: BTreeMap<String, BTreeSet<String>> = memes
                .iter()
                .map(|m| (m.id.clone(), normalized_meme_stems(&m.content)))
                .collect();
            let meme_idx_by_id: BTreeMap<String, usize> = memes
                .iter()
                .enumerate()
                .map(|(idx, m)| (m.id.clone(), idx))
                .collect();

            let mut candidate_pairs: Vec<(f64, f64, f64, f64, usize, usize)> = Vec::new();
            for i in 0..memes.len() {
                for j in (i + 1)..memes.len() {
                    let ma = &memes[i];
                    let mb = &memes[j];
                    // Guard path-scoped wikilink memes (`folder/subtopic_a` vs `folder/subtopic_b`):
                    // sibling subtopics sharing only a folder prefix must not collapse onto each other
                    // unless their leaf subtopic stems also overlap.
                    if let (Some((pa, la)), Some((pb, lb))) =
                        (ma.content.rsplit_once('/'), mb.content.rsplit_once('/'))
                    {
                        if pa.trim().eq_ignore_ascii_case(pb.trim()) {
                            let leaf_a = normalized_meme_stems(la);
                            let leaf_b = normalized_meme_stems(lb);
                            if jaccard_set(&leaf_a, &leaf_b) < 0.5 {
                                continue;
                            }
                        }
                    }
                    let stems_a = &stems_by_id[&ma.id];
                    let stems_b = &stems_by_id[&mb.id];
                    let stem_sim = jaccard_set(stems_a, stems_b);

                    // Only compare `nodes_vec` when both memes share the exact same vector space!
                    let same_vec_space = sem_models.get(&ma.id) == sem_models.get(&mb.id);
                    let is_neural_space = same_vec_space && sem_models.contains_key(&ma.id);
                    let vec_sim = if same_vec_space {
                        match (vectors.get(&ma.id), vectors.get(&mb.id)) {
                            (Some(va), Some(vb)) => cosine_similarity(va, vb).max(0.0),
                            _ => 0.0,
                        }
                    } else {
                        0.0
                    };

                    let empty_nb = BTreeSet::new();
                    let nb_a = neighborhood.get(&ma.id).unwrap_or(&empty_nb);
                    let nb_b = neighborhood.get(&mb.id).unwrap_or(&empty_nb);
                    let nb_overlap = overlap_coeff(nb_a, nb_b);

                    let alias_key = if ma.id <= mb.id {
                        (ma.id.clone(), mb.id.clone())
                    } else {
                        (mb.id.clone(), ma.id.clone())
                    };
                    let alias_boost = match existing_aliases.get(&alias_key) {
                        Some(ArrowStatus::Canon) => 1.0,
                        Some(ArrowStatus::Proposed) => 0.45,
                        _ => 0.0,
                    };

                    // Combined 3-signal score:
                    // - Exact stem match (`#ai-safety` vs `#ai safety` vs `#ai safeties`) -> 1.0
                    // - High neural cosine (>= 0.85) or strong stem + neighborhood overlap -> clears 0.68
                    let score = if stem_sim >= 0.999 || alias_boost >= 1.0 {
                        1.0
                    } else if is_neural_space {
                        (0.65 * vec_sim + 0.25 * nb_overlap + 0.20 * stem_sim + alias_boost)
                            .clamp(0.0, 1.0)
                    } else {
                        (0.55 * stem_sim + 0.35 * nb_overlap + 0.15 * vec_sim + alias_boost)
                            .clamp(0.0, 1.0)
                    };

                    if score >= threshold {
                        candidate_pairs.push((score, stem_sim, vec_sim, nb_overlap, i, j));
                    }
                }
            }

            // Highest-confidence folds execute first; transitive `canon_of` compression + live
            // `incoming_tags` refresh + prior alias re-pointing ensure 3-way folds (`C -> B` then
            // `B -> A`) never strand tags or aliases on an intermediate duplicate hub.
            candidate_pairs.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.4.cmp(&b.4)).then_with(|| a.5.cmp(&b.5)));
            let (root_pubkey, _) = root_seed(tx)?;
            let mut folded_duplicates: BTreeSet<String> = BTreeSet::new();
            let mut aligned_pairs = Vec::new();

            for (score, stem_sim, vec_sim, nb_overlap, i, j) in candidate_pairs {
                let eff_a_id = resolve_canon(&memes[i].id, &canon_of);
                let eff_b_id = resolve_canon(&memes[j].id, &canon_of);
                if eff_a_id == eff_b_id {
                    continue;
                }
                let ma = meme_idx_by_id
                    .get(&eff_a_id)
                    .map(|&idx| &memes[idx])
                    .unwrap_or(&memes[i]);
                let mb = meme_idx_by_id
                    .get(&eff_b_id)
                    .map(|&idx| &memes[idx])
                    .unwrap_or(&memes[j]);
                if folded_duplicates.contains(&ma.id) || folded_duplicates.contains(&mb.id) {
                    continue;
                }
                let (canon, dup) =
                    if hub_rank(ma, &incoming_tags) >= hub_rank(mb, &incoming_tags) {
                        (ma, mb)
                    } else {
                        (mb, ma)
                    };
                folded_duplicates.insert(dup.id.clone());
                canon_of.insert(dup.id.clone(), canon.id.clone());
                for target in canon_of.values_mut() {
                    if *target == dup.id {
                        *target = canon.id.clone();
                    }
                }

                let mut alias_arrow_id = None;
                let mut rehomed_tag_count = 0usize;
                if !dry_run {
                    let existing_dir_alias: Option<String> = tx
                        .query_row(
                            "SELECT id FROM arrows \
                             WHERE source_id = ?1 AND target_id = ?2 \
                               AND role = 'associative' AND type = 'aliases' \
                               AND status <> 'pruned' AND valid_until IS NULL \
                             LIMIT 1",
                            params![dup.id, canon.id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    let aid = match existing_dir_alias {
                        Some(id) => id,
                        None => {
                            let status = if auto_fold {
                                ArrowStatus::Canon
                            } else {
                                ArrowStatus::Proposed
                            };
                            let alias_author_pubkey = if status == ArrowStatus::Proposed {
                                ensure_derived_actor_in_tx(tx, AuthorRole::Bot, "stet:autowire")?
                                    .pubkey
                            } else {
                                root_pubkey.clone()
                            };
                            let minted = insert_arrow_returning_id_in_tx(
                                tx,
                                &NewArrow {
                                    id: String::new(),
                                    source_id: dup.id.clone(),
                                    target_id: canon.id.clone(),
                                    role: ArrowRole::Associative,
                                    arrow_type: ArrowType::Aliases,
                                    author_pubkey: alias_author_pubkey,
                                    status,
                                    rationale: Some(format!(
                                        "align_memes consolidated #{} -> #{} (score {:.2})",
                                        dup.content, canon.content, score
                                    )),
                                    meta_json: Some(
                                        json!({
                                            "origin": "align_memes",
                                            "score": (score * 10_000.0).round() / 10_000.0,
                                            "stem_similarity": (stem_sim * 10_000.0).round() / 10_000.0,
                                            "vector_similarity": (vec_sim * 10_000.0).round() / 10_000.0,
                                            "neighborhood_overlap": (nb_overlap * 10_000.0).round() / 10_000.0,
                                        })
                                        .to_string(),
                                    ),
                                    valid_from: now,
                                    valid_until: None,
                                    created_at: now,
                                },
                            )?;
                            if status == ArrowStatus::Canon {
                                insert_root_attestation_in_tx(
                                    tx,
                                    &minted,
                                    AttestationStanding::Canon,
                                    None,
                                    now,
                                )?;
                            }
                            upsert_witness_if_source_node_in_tx(tx, &dup.id, &minted, true, now)?;
                            minted
                        }
                    };
                    alias_arrow_id = Some(aid);

                    if auto_fold {
                        let dup_tags = incoming_tags.remove(&dup.id).unwrap_or_default();
                        rehomed_tag_count = rehome_tags_and_pool_witnesses_in_tx(
                            tx,
                            &dup.id,
                            &canon.id,
                            &dup_tags,
                            &root_pubkey,
                            now,
                        )?;
                        // Refresh `incoming_tags[canon.id]` from DB so any subsequent transitive
                        // fold (`B -> A` after `C -> B`) re-homes ALL accumulated tags cleanly.
                        let refreshed = load_active_incoming_tags_for_meme_in_tx(tx, &canon.id)?;
                        incoming_tags.insert(canon.id.clone(), refreshed);
                        // Re-point any prior active `aliases` targeting `dup.id` directly to `canon.id`.
                        repoint_prior_aliases_in_tx(tx, &dup.id, &canon.id, &root_pubkey, auto_fold, now)?;
                        // Preserve any structural `formula` on `dup` when `canon` lacks one.
                        if let (Some(canon_node), Some(dup_node)) = (
                            super::node_in_tx(tx, &canon.id)?,
                            super::node_in_tx(tx, &dup.id)?,
                        ) {
                            if super::protocol::extract_meme_formula(&canon_node).is_none() {
                                if let Some(dup_formula) =
                                    super::protocol::extract_meme_formula(&dup_node)
                                {
                                    let _ = super::protocol::ensure_meme_with_formula_in_tx(
                                        tx,
                                        &canon_node.content,
                                        false,
                                        Some(&dup_formula),
                                        now,
                                    )?;
                                }
                            }
                        }
                    }
                } else if auto_fold {
                    let dup_tags = incoming_tags.remove(&dup.id).unwrap_or_default();
                    rehomed_tag_count = dup_tags.len();
                    let target_tags = incoming_tags.entry(canon.id.clone()).or_default();
                    for tag in dup_tags {
                        if !target_tags.iter().any(|t| t.source_id == tag.source_id) {
                            target_tags.push(tag);
                        }
                    }
                }

                aligned_pairs.push(AlignedMemePair {
                    canonical_meme_id: canon.id.clone(),
                    canonical_label: canon.content.clone(),
                    duplicate_meme_id: dup.id.clone(),
                    duplicate_label: dup.content.clone(),
                    score: (score * 10_000.0).round() / 10_000.0,
                    stem_similarity: (stem_sim * 10_000.0).round() / 10_000.0,
                    vector_similarity: (vec_sim * 10_000.0).round() / 10_000.0,
                    neighborhood_overlap: (nb_overlap * 10_000.0).round() / 10_000.0,
                    alias_arrow_id,
                    rehomed_tag_count,
                });
            }

            // 2. Noise decay pass: decay unreinforced 1-off `proposed` `tagged_with` arrows older
            //    than `noise_min_age_ms` whose target `#meme` has zero canon adoption and <= 1 witness.
            let mut decayed_arrow_ids = Vec::new();
            let mut retired_noise_arrow_ids = Vec::new();
            for m in &memes {
                if folded_duplicates.contains(&m.id) || canon_of.contains_key(&m.id) {
                    continue;
                }
                let Some(tags) = incoming_tags.get(&m.id) else {
                    continue;
                };
                if tags.len() != 1 {
                    continue;
                }
                let only = &tags[0];
                if only.status != ArrowStatus::Proposed
                    || only.votes > 0
                    || only.canon_hits > 1
                {
                    continue;
                }
                if now.saturating_sub(only.created_at) < noise_min_age_ms {
                    continue;
                }
                let distinct_days: i64 = tx.query_row(
                    "SELECT count(DISTINCT session_day) FROM arrow_witnesses WHERE arrow_id = ?1",
                    params![only.arrow_id],
                    |r| r.get(0),
                )?;
                if distinct_days > 1 {
                    continue;
                }
                let next_weight = ((only.weight * NOISE_DECAY_FACTOR) * 10_000.0).round() / 10_000.0;
                if next_weight < NOISE_RETIRE_WEIGHT_FLOOR {
                    if !dry_run {
                        let retire_ts = now
                            .max(only.created_at.saturating_add(1))
                            .max(only.valid_from.saturating_add(1));
                        tx.execute(
                            "UPDATE arrows SET valid_until = ?1 WHERE id = ?2 AND valid_until IS NULL",
                            params![retire_ts, only.arrow_id],
                        )?;
                    }
                    retired_noise_arrow_ids.push(only.arrow_id.clone());
                } else {
                    if !dry_run {
                        tx.execute(
                            "UPDATE arrows SET weight = ?1 WHERE id = ?2",
                            params![next_weight, only.arrow_id],
                        )?;
                    }
                    decayed_arrow_ids.push(only.arrow_id.clone());
                }
            }

            Ok(AlignMemesOutcome {
                dry_run,
                scanned_memes: memes.len(),
                aligned_pairs,
                decayed_arrow_ids,
                retired_noise_arrow_ids,
            })
        })
    }
}
