//! `stet-core/v1` + `stet-trace/v1` protocol primitives, non-destructive Essay Palette Editions,
//! v8 live pulse/burst ingestion, human arrow attestation/voting, DSH turn import, and
//! `.stet.jsonl` export/import.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::burst::{
    analyze, BurstEvent, BurstThresholds, CloseReason, DiffSnapshot, L0Event, L0Kind, L1Edit,
    StructuralSignals,
};
use crate::store::StoreError;

use super::model::{
    canonical_heads, Arrow, ArrowRole, ArrowStatus, ArrowType, ArrowWitness, Attestation,
    AttestationStanding, AuthorRole, Delegation, DpoPair, LiveProjection, NewArrow, NewNode, Node,
    NodeKind, ProjectionKind, Visibility,
};
use super::{
    arrow_in_tx, ensure_derived_actor_in_tx, identity, insert_arrow_returning_id_in_tx,
    insert_node_with_local_meta_in_tx, node_in_tx, now_ms, root_seed, row_to_arrow, row_to_node,
    schema, signing, stored_err, SettledBlock, Vault, ARROW_COLUMNS, NODE_COLUMNS,
};

// ---- UTC session day & base64 helpers -----------------------------------------------------

pub(crate) fn utc_session_day(ms: i64) -> String {
    let days = ms.max(0).div_euclid(86_400_000);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn decode_base64(input: &str) -> Result<Vec<u8>, StoreError> {
    let cleaned: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    let mut out = Vec::with_capacity(cleaned.len() * 3 / 4);
    let val_of = |b: u8| -> Result<u8, StoreError> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' | b'-' => Ok(62),
            b'/' | b'_' => Ok(63),
            _ => Err(StoreError::InvalidInput(
                "automerge_doc_base64 contains invalid base64 character".into(),
            )),
        }
    };
    for chunk in cleaned.chunks(4) {
        match chunk.len() {
            1 => {
                return Err(StoreError::InvalidInput(
                    "automerge_doc_base64 has invalid length".into(),
                ))
            }
            2 => {
                let a = val_of(chunk[0])?;
                let b = val_of(chunk[1])?;
                out.push((a << 2) | (b >> 4));
            }
            3 => {
                let a = val_of(chunk[0])?;
                let b = val_of(chunk[1])?;
                let c = val_of(chunk[2])?;
                out.push((a << 2) | (b >> 4));
                out.push((b << 4) | (c >> 2));
            }
            4 => {
                let a = val_of(chunk[0])?;
                let b = val_of(chunk[1])?;
                let c = val_of(chunk[2])?;
                let d = val_of(chunk[3])?;
                out.push((a << 2) | (b >> 4));
                out.push((b << 4) | (c >> 2));
                out.push((c << 6) | d);
            }
            _ => {}
        }
    }
    Ok(out)
}

fn read_block_moves_from_local_meta(raw_json: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw_json) {
        if let Some(Value::Object(moves)) = map.get("block_moves") {
            for (k, v) in moves {
                if let Some(orig) = v.as_str() {
                    let key = k.trim();
                    let val = orig.trim();
                    if !key.is_empty() && !val.is_empty() && key != val {
                        out.insert(key.to_owned(), val.to_owned());
                    }
                }
            }
        }
    }
    out
}

fn write_block_moves_into_local_meta(
    raw_json: &str,
    moves: &BTreeMap<String, String>,
) -> Result<String, StoreError> {
    let mut map = match serde_json::from_str::<Value>(raw_json) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    if moves.is_empty() {
        map.remove("block_moves");
    } else {
        let mut obj = Map::new();
        for (k, v) in moves {
            obj.insert(k.clone(), Value::String(v.clone()));
        }
        map.insert("block_moves".into(), Value::Object(obj));
    }
    serde_json::to_string(&Value::Object(map))
        .map_err(|err| StoreError::Internal(format!("serialize local_meta_json: {err}")))
}

/// True when `text` is non-empty and every non-blank line is a Markdown blockquote (`>` prefix).
pub fn is_markdown_blockquote(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut saw_non_empty = false;
    for line in trimmed.lines() {
        let l = line.trim_start();
        if l.is_empty() {
            continue;
        }
        if !l.starts_with('>') {
            return false;
        }
        saw_non_empty = true;
    }
    saw_non_empty
}

/// Strip Markdown blockquote lines (`^\s{0,3}>`) so external quotes do not contaminate Author Taste voice metrics.
pub fn strip_markdown_blockquotes(text: &str) -> String {
    let mut kept = Vec::new();
    for line in text.lines() {
        let trimmed_start = line.trim_start();
        let lead_spaces = line.len().saturating_sub(trimmed_start.len());
        if lead_spaces <= 3 && trimmed_start.starts_with('>') {
            continue;
        }
        kept.push(line);
    }
    kept.join("\n")
}

pub(crate) fn read_quoted_blocks_from_local_meta(raw_json: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw_json) {
        if let Some(Value::Array(arr)) = map.get("quoted_blocks") {
            for v in arr {
                if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    out.insert(s.to_owned());
                }
            }
        }
    }
    out
}

pub(crate) fn write_quoted_blocks_into_local_meta(
    raw_json: &str,
    quoted: &BTreeSet<String>,
) -> Result<String, StoreError> {
    let mut map = match serde_json::from_str::<Value>(raw_json) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    if quoted.is_empty() {
        map.remove("quoted_blocks");
    } else {
        map.insert(
            "quoted_blocks".into(),
            Value::Array(quoted.iter().cloned().map(Value::String).collect()),
        );
    }
    serde_json::to_string(&Value::Object(map))
        .map_err(|err| StoreError::Internal(format!("serialize local_meta_json: {err}")))
}

fn shallow_merge_json_object(current_json: &str, patch: &Value) -> Result<String, StoreError> {
    let Value::Object(patch_map) = patch else {
        return Err(StoreError::InvalidInput(
            "local_meta patch must be a JSON object".into(),
        ));
    };
    let mut map = match serde_json::from_str::<Value>(current_json) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    for (k, v) in patch_map {
        if v.is_null() {
            map.remove(k);
        } else {
            map.insert(k.clone(), v.clone());
        }
    }
    serde_json::to_string(&Value::Object(map))
        .map_err(|err| StoreError::Internal(format!("serialize local_meta_json: {err}")))
}

pub(crate) fn insert_root_attestation_in_tx(
    tx: &Transaction<'_>,
    target_id: &str,
    standing: AttestationStanding,
    valid_until: Option<i64>,
    created_at: i64,
) -> Result<Attestation, StoreError> {
    let (root_pubkey, seed) = root_seed(tx)?;
    let payload = signing::unsigned_attestation_payload(
        target_id,
        &root_pubkey,
        standing,
        valid_until,
        created_at,
    );
    let digest = signing::domain_content_id(signing::DOMAIN_ATTESTATION_V1, &payload);
    let id = hex::encode(digest);
    let root_sk = identity::root_secret_key(&seed)?;
    let sig = identity::sign_bip340(&root_sk, &digest);
    tx.execute(
        "INSERT INTO attestations(id, target_id, author_pubkey, standing, valid_until, \
                                  created_at, author_sig) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
         ON CONFLICT(id) DO NOTHING",
        params![
            id,
            target_id,
            root_pubkey,
            standing.as_str(),
            valid_until,
            created_at,
            sig.as_slice()
        ],
    )?;
    Ok(Attestation {
        id,
        target_id: target_id.to_owned(),
        author_pubkey: root_pubkey,
        standing,
        valid_until,
        created_at,
        author_sig: hex::encode(sig),
    })
}

pub(crate) fn upsert_witness_if_source_node_in_tx(
    tx: &Transaction<'_>,
    source_id: &str,
    arrow_id: &str,
    survived: bool,
    created_at: i64,
) -> Result<(), StoreError> {
    let is_node: Option<String> = tx
        .query_row(
            "SELECT id FROM nodes WHERE id = ?1",
            params![source_id],
            |row| row.get(0),
        )
        .optional()?;
    if is_node.is_some() {
        let day = utc_session_day(created_at);
        tx.execute(
            "INSERT INTO arrow_witnesses(content_node_id, arrow_id, survived, session_day, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(content_node_id, arrow_id) DO UPDATE SET \
               survived = excluded.survived, session_day = excluded.session_day, \
               created_at = excluded.created_at",
            params![source_id, arrow_id, survived as i64, day, created_at],
        )?;
        if survived {
            reinforce_arrow_spread_weight_in_tx(tx, arrow_id)?;
        }
    }
    Ok(())
}

/// Reinforce associative arrow weight across distinct UTC session days (`spread > burstiness`):
/// single-day repetition yields zero extra weight, whereas returning to a `#meme` or relation across
/// distinct session days increases `arrows.weight` monotonically.
pub(crate) fn reinforce_arrow_spread_weight_in_tx(
    tx: &Transaction<'_>,
    arrow_id: &str,
) -> Result<(), StoreError> {
    let arrow_row: Option<(String, String, i64, f64)> = tx
        .query_row(
            "SELECT role, status, votes, weight FROM arrows WHERE id = ?1",
            params![arrow_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((role, status, votes, current_weight)) = arrow_row else {
        return Ok(());
    };
    if role != "associative" || status == "pruned" {
        return Ok(());
    }
    let distinct_days: i64 = tx.query_row(
        "SELECT count(DISTINCT session_day) FROM arrow_witnesses \
         WHERE arrow_id = ?1 AND survived = 1",
        params![arrow_id],
        |row| row.get(0),
    )?;
    if distinct_days <= 1 {
        return Ok(());
    }
    let base = if status == "canon" { 1.0 } else { 0.25 };
    let spread_bonus = 0.15 * ((distinct_days - 1).min(10) as f64);
    let target_weight = (base + 0.05 * (votes as f64) + spread_bonus)
        .max(current_weight)
        .max(0.05);
    if (target_weight - current_weight).abs() > 1e-6 {
        tx.execute(
            "UPDATE arrows SET weight = ?1 WHERE id = ?2",
            params![target_weight, arrow_id],
        )?;
    }
    Ok(())
}

/// Promote `staged` nodes whose `publish_after` timestamp has elapsed (`<= now`) to `public`.
pub(crate) fn promote_due_staged_nodes_in_tx(
    tx: &Transaction<'_>,
    now: i64,
) -> Result<usize, StoreError> {
    let candidates: Vec<(String, String, String)> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT n.id, n.content, n.local_meta_json \
             FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.visibility = 'staged' \
               AND ev.effective_visibility = 'staged' \
               AND n.publish_after IS NOT NULL \
               AND n.publish_after <= ?1 \
               AND {} \
             ORDER BY n.created_at, n.id",
            super::retrieval::READABLE_PREDICATE
        ))?;
        let rows = stmt.query_map(params![now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut promoted = 0usize;
    for (nid, content, local_meta) in candidates {
        if super::settle_gate::should_hold_staged_promotion_in_tx(tx, &nid, &content, &local_meta)?
        {
            continue;
        }
        promoted += tx.execute(
            "UPDATE nodes SET visibility = 'public' WHERE id = ?1 AND visibility = 'staged'",
            params![nid],
        )?;
    }
    if promoted > 0 {
        schema::recompute_all_effective_visibility_in_tx(tx)?;
    }
    Ok(promoted)
}

/// Deterministically promote recurring `#meme` constellations into `kind = 'motif'` nodes via
/// two CRM (Cis-Regulatory Module) pathways:
/// 1. **PMI-Enriched Co-Occupancy CRM:** readable non-filename `#meme` pairs co-occurring across
///    `>= 3` distinct root contexts (with PMI >= 1.5 when >= 4 total contexts exist, killing
///    generic super-hub coincidences while preserving small-vault 3-context fixtures), OR across
///    `== 2` contexts separated by `>= 7` days with strong PMI `>= 3.0`.
/// 2. **Relational Argument CRM (`motif_role = "relational_crm"`):** 2–3 `#meme` subgraphs linked
///    by active epistemic argument arrows (`contradicts`, `synthesizes`, `supersedes`,
///    `stet:entails`, `stet:premise_of`, `stet:objection_to`) forming a closed triad or tension
///    fork (two distinct `#meme`s sharing a common target or contradicting pair).
pub(crate) fn promote_recurring_motifs_in_tx(
    tx: &Transaction<'_>,
    now: i64,
) -> Result<Vec<String>, StoreError> {
    let mut context_memes: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    let mut context_times: BTreeMap<String, i64> = BTreeMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT COALESCE(src.parent_id, src.id) AS root_ctx, src.created_at, \
                    m.id, LOWER(TRIM(m.content)) \
             FROM arrows a \
             JOIN nodes src ON src.id = a.source_id \
             JOIN nodes m ON m.id = a.target_id \
             JOIN node_effective_visibility ev_src ON ev_src.node_id = src.id \
             JOIN node_effective_visibility ev_m ON ev_m.node_id = m.id \
             WHERE a.role = 'associative' AND a.type = 'tagged_with' \
               AND a.status <> 'pruned' AND a.valid_until IS NULL \
               AND m.kind = 'meme' \
               AND ev_src.effective_visibility <> 'vault_only' \
               AND ev_m.effective_visibility <> 'vault_only' \
               AND COALESCE(json_extract(m.meta_json, '$.ui_state'), '') <> 'pruned' \
               AND COALESCE(json_extract(m.local_meta_json, '$.ui_state'), '') <> 'pruned' \
               AND (a.canon_hits > 0 OR a.status = 'canon' OR EXISTS ( \
                    SELECT 1 FROM arrow_witnesses w \
                    WHERE w.arrow_id = a.id AND w.survived = 1))",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (ctx_id, ctx_ts, meme_id, label) = row?;
            if !label.is_empty() && !super::routing::is_opaque_filename_meme(&label) {
                context_times
                    .entry(ctx_id.clone())
                    .and_modify(|t| *t = (*t).min(ctx_ts))
                    .or_insert(ctx_ts);
                context_memes
                    .entry(ctx_id)
                    .or_default()
                    .insert((label, meme_id));
            }
        }
    }

    type LabeledMemeKey = (String, String);
    type MemePairKey = (LabeledMemeKey, LabeledMemeKey);
    let total_contexts = context_memes.len();
    let mut meme_ctx_counts: BTreeMap<LabeledMemeKey, usize> = BTreeMap::new();
    let mut pair_contexts: BTreeMap<MemePairKey, BTreeSet<String>> = BTreeMap::new();
    for (ctx_id, memes) in &context_memes {
        if memes.len() < 2 || memes.len() > 24 {
            continue;
        }
        let ordered: Vec<&(String, String)> = memes.iter().collect();
        for m in &ordered {
            *meme_ctx_counts.entry((*m).clone()).or_insert(0) += 1;
        }
        for i in 0..ordered.len() {
            for j in (i + 1)..ordered.len() {
                pair_contexts
                    .entry((ordered[i].clone(), ordered[j].clone()))
                    .or_default()
                    .insert(ctx_id.clone());
            }
        }
    }

    let mut minted_motifs = Vec::new();
    let mut bot_pubkey_opt: Option<String> = None;
    const SEVEN_DAYS_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

    type MotifCandidate = (String, String, Vec<String>, Vec<String>, Value);
    let mut candidates: Vec<MotifCandidate> = Vec::new();

    for (((label_a, id_a), (label_b, id_b)), contexts) in pair_contexts {
        let c_ab = contexts.len();
        let c_a = meme_ctx_counts
            .get(&(label_a.clone(), id_a.clone()))
            .copied()
            .unwrap_or(1)
            .max(1);
        let c_b = meme_ctx_counts
            .get(&(label_b.clone(), id_b.clone()))
            .copied()
            .unwrap_or(1)
            .max(1);
        let pmi =
            ((c_ab as f64) * (total_contexts.max(1) as f64) / ((c_a * c_b).max(1) as f64)).log2();
        let time_span = {
            let mut min_t = i64::MAX;
            let mut max_t = i64::MIN;
            for cid in &contexts {
                if let Some(&t) = context_times.get(cid) {
                    min_t = min_t.min(t);
                    max_t = max_t.max(t);
                }
            }
            if max_t >= min_t {
                max_t - min_t
            } else {
                0
            }
        };
        // Small vaults (< 6 tagged contexts) preserve deterministic `c_ab >= 3` promotion;
        // larger graphs require PMI enrichment to filter generic super-hub noise.
        let passes = if total_contexts < 6 {
            c_ab >= 3
        } else {
            (c_ab >= 3 && pmi >= 1.5) || (c_ab == 2 && pmi >= 3.0 && time_span >= SEVEN_DAYS_MS)
        };
        if !passes {
            continue;
        }
        let motif_key = format!("{id_a}:{id_b}");
        let motif_content = format!("#{label_a} × #{label_b}");
        let motif_meta = json!({
            "motif_role": "promoted_subgraph",
            "motif_key": motif_key,
            "meme_ids": [id_a, id_b],
            "meme_labels": [label_a, label_b],
            "distinct_contexts": c_ab,
            "pmi": (pmi * 1_000.0).round() / 1_000.0,
        });
        candidates.push((
            motif_key,
            motif_content,
            vec![id_a, id_b],
            vec![label_a, label_b],
            motif_meta,
        ));
    }

    // Pathway 2: Relational Argument CRMs (closed epistemic triads / tension hubs over `#meme`s).
    {
        let mut stmt = tx.prepare(
            "SELECT a.source_id, LOWER(TRIM(ms.content)), a.target_id, LOWER(TRIM(mt.content)), a.type \
             FROM arrows a \
             JOIN nodes ms ON ms.id = a.source_id AND ms.kind = 'meme' \
             JOIN nodes mt ON mt.id = a.target_id AND mt.kind = 'meme' \
             JOIN node_effective_visibility evs ON evs.node_id = ms.id \
             JOIN node_effective_visibility evt ON evt.node_id = mt.id \
             WHERE a.role = 'associative' AND a.status <> 'pruned' AND a.valid_until IS NULL \
               AND a.type IN ('contradicts','synthesizes','supersedes','stet:entails','stet:premise_of','stet:objection_to') \
               AND evs.effective_visibility <> 'vault_only' \
               AND evt.effective_visibility <> 'vault_only' \
             ORDER BY a.id",
        )?;
        let rel_rows: Vec<(String, String, String, String, String)> = stmt
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut labels: BTreeMap<String, String> = BTreeMap::new();
        let mut out_adj: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut undirected: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (sid, sl, tid, tl, _) in &rel_rows {
            if super::routing::is_opaque_filename_meme(sl)
                || super::routing::is_opaque_filename_meme(tl)
            {
                continue;
            }
            labels.insert(sid.clone(), sl.clone());
            labels.insert(tid.clone(), tl.clone());
            out_adj.entry(sid.clone()).or_default().insert(tid.clone());
            undirected
                .entry(sid.clone())
                .or_default()
                .insert(tid.clone());
            undirected
                .entry(tid.clone())
                .or_default()
                .insert(sid.clone());
        }
        // Closed directed/undirected epistemic triads `{a, b, c}` (Uri Alon FFL / Credo triad).
        let mut seen_triads: BTreeSet<[String; 3]> = BTreeSet::new();
        for (a, nbrs_a) in &out_adj {
            for b in nbrs_a {
                if let Some(nbrs_b) = out_adj.get(b) {
                    for c in nbrs_b {
                        if c == a || c == b {
                            continue;
                        }
                        if undirected.get(a).is_some_and(|u| u.contains(c)) {
                            let mut triad = [a.clone(), b.clone(), c.clone()];
                            triad.sort();
                            if seen_triads.insert(triad.clone()) && seen_triads.len() <= 24 {
                                let m_labels: Vec<String> = triad
                                    .iter()
                                    .filter_map(|id| labels.get(id).cloned())
                                    .collect();
                                if m_labels.len() == 3 {
                                    let motif_key =
                                        format!("rel:{}:{}:{}", triad[0], triad[1], triad[2]);
                                    let motif_content = format!(
                                        "#{} × #{} × #{}",
                                        m_labels[0], m_labels[1], m_labels[2]
                                    );
                                    let motif_meta = json!({
                                        "motif_role": "relational_crm",
                                        "motif_key": motif_key,
                                        "meme_ids": triad,
                                        "meme_labels": m_labels,
                                    });
                                    candidates.push((
                                        motif_key,
                                        motif_content,
                                        triad.to_vec(),
                                        m_labels,
                                        motif_meta,
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    for (motif_key, motif_content, meme_ids, _meme_labels, motif_meta_val) in candidates {
        let existing_id: Option<String> = tx
            .query_row(
                "SELECT id FROM nodes \
                 WHERE kind = 'motif' \
                   AND json_extract(meta_json, '$.motif_key') = ?1 \
                 LIMIT 1",
                params![motif_key],
                |row| row.get(0),
            )
            .optional()?;
        if existing_id.is_some() {
            continue;
        }

        let bot_pubkey = match bot_pubkey_opt {
            Some(ref pk) => pk.clone(),
            None => {
                let actor = ensure_derived_actor_in_tx(tx, AuthorRole::Bot, "stet:ontology")?;
                bot_pubkey_opt = Some(actor.pubkey.clone());
                actor.pubkey
            }
        };

        let motif_ts = now + minted_motifs.len() as i64;
        let motif_id = insert_node_with_local_meta_in_tx(
            tx,
            &NewNode {
                id: String::new(),
                kind: NodeKind::Motif,
                author_pubkey: bot_pubkey.clone(),
                parent_id: None,
                span: None,
                content: motif_content,
                visibility: Visibility::Public,
                publish_after: None,
                heads: Vec::new(),
                meta_json: Some(motif_meta_val.to_string()),
                created_at: motif_ts,
            },
            "{}",
        )?;

        for meme_id in &meme_ids {
            insert_arrow_returning_id_in_tx(
                tx,
                &NewArrow {
                    id: String::new(),
                    source_id: meme_id.clone(),
                    target_id: motif_id.clone(),
                    role: ArrowRole::Structural,
                    arrow_type: ArrowType::MemberOf,
                    author_pubkey: bot_pubkey.clone(),
                    status: ArrowStatus::Proposed,
                    rationale: Some(
                        match motif_meta_val
                            .get("distinct_contexts")
                            .and_then(Value::as_u64)
                        {
                            Some(n) => format!("recurring motif across {n} distinct contexts"),
                            None => "relational argument CRM motif".to_owned(),
                        },
                    ),
                    meta_json: None,
                    valid_from: motif_ts,
                    valid_until: None,
                    created_at: motif_ts,
                },
            )?;
        }
        minted_motifs.push(motif_id);
    }

    Ok(minted_motifs)
}

// ---- Request & Outcome DTOs ---------------------------------------------------------------

/// `create_document`: create a root human-signed content-addressed `Node`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateDocumentRequest {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub kind: Option<NodeKind>,
    #[serde(default)]
    pub visibility: Option<Visibility>,
    #[serde(default)]
    pub meta: Option<Value>,
    #[serde(default)]
    pub local_meta: Option<Value>,
}

/// One block in `save_essay_draft`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EssayDraftBlockInput {
    pub block_id: String,
    #[serde(default)]
    pub ordinal: Option<i64>,
    #[serde(default)]
    pub kind: Option<ProjectionKind>,
    pub content: String,
}

/// `save_essay_draft`: atomic multi-block draft save + optional `local_meta` merge.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveEssayDraftRequest {
    pub doc_id: String,
    pub blocks: Vec<EssayDraftBlockInput>,
    #[serde(default)]
    pub head_hash: Option<String>,
    #[serde(default)]
    pub automerge_doc_base64: Option<String>,
    #[serde(default)]
    pub local_meta: Option<Value>,
}

/// Outcome of `save_essay_draft`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveEssayDraftOutcome {
    pub doc_id: String,
    pub head_hash: String,
    pub updated_at: i64,
    pub blocks: Vec<LiveProjection>,
}

/// `load_essay_automerge`: retrieve the persisted Automerge 3.5.0 CRDT binary for cold-boot hydration.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoadEssayAutomergeRequest {
    pub doc_id: String,
}

/// Outcome of `load_essay_automerge`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadEssayAutomergeOutcome {
    pub doc_id: String,
    pub automerge_doc_base64: Option<String>,
    pub head_hash: Option<String>,
}

/// `cite_external_source`: mint (or reuse) a first-class external quote/source `block` node,
/// wire an epistemic stance arrow (`supports`, `contradicts`, `synthesizes`, or `stet:quotes`),
/// extract `#meme` concepts, and record `origin = 'quoted'` taste provenance without polluting human voice.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CiteExternalSourceRequest {
    pub doc_id: String,
    #[serde(default)]
    pub block_id: Option<String>,
    pub quote_text: String,
    #[serde(default)]
    pub source_title: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub author_label: Option<String>,
    #[serde(default)]
    pub stance: Option<String>,
}

/// Outcome of `cite_external_source`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CiteExternalSourceOutcome {
    pub doc_id: String,
    pub source_node: Node,
    pub arrow_id: String,
    pub stance_type: String,
    pub meme_node_ids: Vec<String>,
    pub reused: bool,
}

/// `stet-trace/v1` privacy-preserving composition summary (`docs/PROTOCOL.md` §3.4).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceSummary {
    pub schema: String,
    pub edit_span_ms: i64,
    pub burst_count: i64,
    pub revision_count: i64,
    pub paste_ratio: f64,
    pub trace_root_hash: String,
}

/// Outcome of `ingest_trace` (aliased as `IngestV8PulseOutcome` for backwards compatibility).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IngestTraceOutcome {
    pub doc_id: String,
    pub accepted_events: usize,
    pub burst_count: usize,
    pub trace_summary: TraceSummary,
    #[serde(default)]
    pub burst_ids: Vec<i64>,
    #[serde(default)]
    pub minted_burst_ids: Vec<i64>,
    #[serde(default)]
    pub burst_node_ids: Vec<String>,
    #[serde(default)]
    pub minted_burst_node_ids: Vec<String>,
    #[serde(default)]
    pub meme_node_ids: Vec<String>,
}

/// Compatibility alias for [`IngestTraceOutcome`].
pub type IngestV8PulseOutcome = IngestTraceOutcome;

/// `burst_graph`: query the compiled L2 burst trajectory DAG, per-burst semantic `#meme`
/// subgraphs, witness survival (`canon` vs negative-space `ghost`), `dpo_pairs`, and any live
/// unsealed open burst.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BurstGraphRequest {
    #[serde(default)]
    pub doc_id: Option<String>,
}

/// Outcome of `burst_graph`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BurstGraphOutcome {
    pub doc_id: Option<String>,
    pub burst_nodes: Vec<Node>,
    pub meme_nodes: Vec<Node>,
    pub block_nodes: Vec<Node>,
    #[serde(default)]
    pub prompt_nodes: Vec<Node>,
    #[serde(default)]
    pub meme_prompt_hits: BTreeMap<String, usize>,
    pub arrows: Vec<Arrow>,
    pub witnesses: Vec<ArrowWitness>,
    pub dpo_pairs: Vec<DpoPair>,
    pub open_burst: Option<Value>,
}

/// `settle_edition`: non-destructive Essay Palette checkpoint.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettleEditionRequest {
    pub doc_id: String,
    #[serde(default)]
    pub trace: Option<Value>,
}

/// Outcome of `settle_edition`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SettleEditionOutcome {
    pub doc_id: String,
    pub edition: i64,
    pub snapshot_id: String,
    pub minted_blocks: Vec<SettledBlock>,
    pub reused_block_ids: Vec<String>,
    pub superseded_arrow_ids: Vec<String>,
    pub trace: Option<Value>,
}

/// `create_arrow`: human root-signed content-addressed `canon` `Arrow`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateArrowRequest {
    pub source_id: String,
    pub target_id: String,
    pub role: ArrowRole,
    #[serde(rename = "type")]
    pub arrow_type: ArrowType,
    #[serde(default)]
    pub rationale: Option<String>,
    #[serde(default)]
    pub valid_from: Option<i64>,
}

/// `propose_arrow`: derived-bot signed content-addressed `proposed` `Arrow`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposeArrowRequest {
    pub source_id: String,
    pub target_id: String,
    pub role: ArrowRole,
    #[serde(rename = "type")]
    pub arrow_type: ArrowType,
    pub rationale: String,
}

/// `ensure_meme`: atomic case-insensitive lookup-or-mint of a `public` `meme` ontology hub,
/// optionally recording a 1-line structural pattern `formula` in `local_meta_json.formula`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnsureMemeRequest {
    pub label: String,
    #[serde(default)]
    pub by_human: bool,
    #[serde(default)]
    pub formula: Option<String>,
}

/// Outcome of `ensure_meme`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnsureMemeOutcome {
    pub node: Node,
    pub reused: bool,
}

/// `create_trace_gloss`: idempotent `trace_gloss` node + `proposed` `compilation.interprets` arrow
/// summarizing a high-friction or revision burst on a document (or specific burst snapshot node).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTraceGlossRequest {
    pub doc_id: String,
    #[serde(default)]
    pub block_id: Option<String>,
    #[serde(default)]
    pub burst_id: Option<i64>,
    #[serde(default)]
    pub burst_node_id: Option<String>,
    pub gloss_kind: String,
    pub summary: String,
}

/// Outcome of `create_trace_gloss`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateTraceGlossOutcome {
    pub node: Node,
    pub arrow_id: Option<String>,
    pub already_exists: bool,
}

/// `attest_arrow`: human standing transition over an `Arrow`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttestArrowRequest {
    pub arrow_id: String,
    pub standing: AttestationStanding,
    #[serde(default)]
    pub valid_until: Option<i64>,
}

/// Outcome of `attest_arrow`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttestArrowOutcome {
    pub arrow: Arrow,
    pub attestation: Attestation,
}

/// `import_dsh_turn`: idempotent v8 turn import.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportDshTurnRequest {
    pub session_id: String,
    pub turn: i64,
    pub prompt_text: String,
    pub response_text: String,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub outcome: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub prompt_event_seqs: Vec<i64>,
    #[serde(default)]
    pub response_event_seqs: Vec<i64>,
    #[serde(default)]
    pub prompt_message_ids: Vec<String>,
    #[serde(default)]
    pub response_message_ids: Vec<String>,
    #[serde(default)]
    pub extractor_version: Option<String>,
}

/// Outcome of `import_dsh_turn`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportDshTurnOutcome {
    pub prompt_node_id: String,
    pub response_node_id: String,
    pub already_imported: bool,
}

/// Outcome of `export_jsonl`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExportJsonlOutcome {
    pub author_pubkey: String,
    pub record_count: usize,
    pub public_node_count: usize,
    pub jsonl: String,
    pub records: Vec<Value>,
}

/// Input to `import_jsonl`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportJsonlRequest {
    pub jsonl: String,
}

/// One rejected line during `import_jsonl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvalidJsonlLine {
    pub line: usize,
    pub reason: String,
}

/// Outcome of `import_jsonl`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImportJsonlOutcome {
    pub peer_pubkey: Option<String>,
    pub verified_count: usize,
    pub invalid_lines: Vec<InvalidJsonlLine>,
    pub nodes: Vec<Value>,
    pub arrows: Vec<Value>,
    pub delegations: Vec<Value>,
    pub attestations: Vec<Value>,
    pub trust: String,
}

// ---- Pulse conversion, burst compilation & trace computation ------------------------------

#[derive(Clone, Debug, Default)]
pub(crate) struct PulseEventTextMeta {
    pub(crate) real_inserted: String,
    pub(crate) real_deleted: String,
    pub(crate) block_text: Option<String>,
    pub(crate) backspace_chars: usize,
    pub(crate) is_agent_session: bool,
    pub(crate) modality: Option<String>,
}

pub(crate) struct ParsedPulseEvents {
    pub(crate) burst_events: Vec<BurstEvent>,
    pub(crate) text_meta: Vec<PulseEventTextMeta>,
    pub(crate) paste_bytes: i64,
    pub(crate) typed_bytes: i64,
    pub(crate) min_hw_ts_us: Option<i64>,
    pub(crate) max_hw_ts_us: Option<i64>,
}

pub(crate) fn convert_pulse_events(
    doc_id: &str,
    events: &[Value],
) -> Result<ParsedPulseEvents, StoreError> {
    let has_cm_l1_edits = events.iter().any(|ev| ev.get("edit").is_some());
    let has_explicit_edits = has_cm_l1_edits
        || events
            .iter()
            .any(|ev| ev.get("kind").and_then(Value::as_str) == Some("beforeinput"));

    let mut burst_events = Vec::with_capacity(events.len());
    let mut text_meta = Vec::with_capacity(events.len());
    let mut paste_bytes: u64 = 0;
    let mut typed_bytes: u64 = 0;
    let mut min_ts: Option<u64> = None;
    let mut max_ts: Option<u64> = None;

    for (idx, ev) in events.iter().enumerate() {
        let obj = ev.as_object().ok_or_else(|| {
            StoreError::InvalidPulse(format!("event at index {idx} must be a JSON object"))
        })?;
        let hw_ts_us = obj.get("hw_ts_us").and_then(Value::as_u64).ok_or_else(|| {
            StoreError::InvalidPulse(format!(
                "event at index {idx} requires non-negative integer hw_ts_us"
            ))
        })?;
        min_ts = Some(min_ts.map_or(hw_ts_us, |cur| cur.min(hw_ts_us)));
        max_ts = Some(max_ts.map_or(hw_ts_us, |cur| cur.max(hw_ts_us)));

        let node_id = obj
            .get("node_id")
            .or_else(|| obj.get("block_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        let tx_id = obj
            .get("tx_id")
            .or_else(|| obj.get("seq"))
            .and_then(Value::as_i64)
            .or(Some((idx + 1) as i64));

        let pulse: Option<L0Event> = if let Some(p_val) = obj.get("pulse") {
            if p_val.is_null() {
                None
            } else {
                Some(serde_json::from_value(p_val.clone()).map_err(|err| {
                    StoreError::InvalidPulse(format!("event {idx} invalid pulse: {err}"))
                })?)
            }
        } else if let Some(kind_val) = obj.get("kind") {
            let payload_val = obj.get("payload").cloned().unwrap_or_else(|| json!({}));
            Some(
                serde_json::from_value(json!({
                    "kind": kind_val,
                    "payload": payload_val,
                }))
                .map_err(|err| {
                    StoreError::InvalidPulse(format!("event {idx} invalid L0 kind/payload: {err}"))
                })?,
            )
        } else {
            None
        };

        let mut signals: StructuralSignals = obj
            .get("signals")
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|err| StoreError::InvalidPulse(format!("event {idx} signals: {err}")))?
            .unwrap_or_default();

        let explicit_edit: Option<L1Edit> = obj
            .get("edit")
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|err| StoreError::InvalidPulse(format!("event {idx} edit: {err}")))?;
        let mut edit = explicit_edit.clone();

        let block_text = obj
            .get("block_text")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let raw_modality = obj
            .get("modality")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_ascii_lowercase);
        let mut meta = PulseEventTextMeta {
            real_inserted: explicit_edit
                .as_ref()
                .map(|e| e.inserted.clone())
                .unwrap_or_default(),
            real_deleted: explicit_edit
                .as_ref()
                .map(|e| e.deleted.clone())
                .unwrap_or_default(),
            block_text,
            backspace_chars: 0,
            is_agent_session: false,
            modality: raw_modality.clone(),
        };

        let payload_obj = obj.get("payload").and_then(Value::as_object);
        let is_blockquote_edit = meta
            .modality
            .as_deref()
            .is_some_and(|m| m == "quoted_source")
            || (!meta.real_inserted.is_empty() && is_markdown_blockquote(&meta.real_inserted))
            || (meta.real_inserted.is_empty()
                && meta
                    .block_text
                    .as_deref()
                    .is_some_and(is_markdown_blockquote));
        if is_blockquote_edit && meta.modality.is_none() {
            meta.modality = Some("quoted_source".into());
        }

        if let Some(ref l0) = pulse {
            match l0.kind {
                L0Kind::Paste => {
                    let opt_text = payload_obj
                        .and_then(|p| p.get("text"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let is_quote_paste = is_blockquote_edit
                        || opt_text.as_deref().is_some_and(is_markdown_blockquote);
                    if is_quote_paste {
                        meta.modality = Some("quoted_source".into());
                    }
                    let bytes = payload_obj
                        .and_then(|p| p.get("byte_length"))
                        .and_then(Value::as_u64)
                        .or_else(|| opt_text.as_ref().map(|s| s.len() as u64))
                        .or_else(|| edit.as_ref().map(|e| e.inserted.len() as u64))
                        .unwrap_or(0);
                    // External quoted sources (`> ...` blockquotes / `quoted_source`) and external file diffs
                    // are excluded from `paste_bytes` so citing literature never inflates `paste_ratio`.
                    if !is_quote_paste
                        && !matches!(
                            meta.modality.as_deref(),
                            Some("dictation" | "external_file_diff")
                        )
                    {
                        paste_bytes = paste_bytes.saturating_add(bytes);
                    } else if matches!(
                        meta.modality.as_deref(),
                        Some("dictation" | "external_file_diff")
                    ) {
                        typed_bytes = typed_bytes.saturating_add(bytes);
                    }
                    if !has_cm_l1_edits && edit.is_none() && bytes > 0 {
                        if let Some(ref real_paste) = opt_text {
                            meta.real_inserted.clone_from(real_paste);
                        }
                        let inserted =
                            opt_text.unwrap_or_else(|| "p".repeat(bytes.min(4096) as usize));
                        edit = Some(L1Edit {
                            inserted,
                            deleted: String::new(),
                        });
                    }
                }
                L0Kind::CompositionEnd => {
                    if meta.modality.is_none() {
                        meta.modality = Some("dictation".into());
                    }
                    if !has_cm_l1_edits {
                        let data = payload_obj
                            .and_then(|p| p.get("data"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if !data.is_empty() {
                            typed_bytes = typed_bytes.saturating_add(data.len() as u64);
                            if edit.is_none() {
                                meta.real_inserted = data.to_owned();
                                edit = Some(L1Edit {
                                    inserted: data.to_owned(),
                                    deleted: String::new(),
                                });
                            }
                        }
                    }
                }
                L0Kind::BeforeInput if !has_cm_l1_edits => {
                    let input_type = payload_obj
                        .and_then(|p| p.get("input_type"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if input_type == "insertFromDictation" && meta.modality.is_none() {
                        meta.modality = Some("dictation".into());
                    }
                    let data = payload_obj
                        .and_then(|p| p.get("data"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if input_type == "insertParagraph" || input_type == "insertLineBreak" {
                        signals.enter = true;
                        typed_bytes = typed_bytes.saturating_add(1);
                        if edit.is_none() {
                            meta.real_inserted = "\n".into();
                            edit = Some(L1Edit {
                                inserted: "\n".into(),
                                deleted: String::new(),
                            });
                        }
                    } else if input_type.starts_with("insertFromPaste") {
                        if !data.is_empty() && edit.is_none() {
                            meta.real_inserted = data.to_owned();
                            edit = Some(L1Edit {
                                inserted: data.to_owned(),
                                deleted: String::new(),
                            });
                        }
                    } else if input_type.starts_with("insert") && !data.is_empty() {
                        typed_bytes = typed_bytes.saturating_add(data.len() as u64);
                        if edit.is_none() {
                            meta.real_inserted = data.to_owned();
                            edit = Some(L1Edit {
                                inserted: data.to_owned(),
                                deleted: String::new(),
                            });
                        }
                    } else if input_type.starts_with("delete") && edit.is_none() {
                        let del_chars = selection_span_chars(payload_obj).max(1);
                        meta.backspace_chars = del_chars;
                        edit = Some(L1Edit {
                            inserted: String::new(),
                            deleted: "x".repeat(del_chars.min(4096)),
                        });
                    }
                }
                L0Kind::KeyDown if !has_explicit_edits => {
                    let key = l0.payload.key.as_deref().unwrap_or("");
                    if key == "Enter" {
                        signals.enter = true;
                        typed_bytes = typed_bytes.saturating_add(1);
                        meta.real_inserted = "\n".into();
                        edit = Some(L1Edit {
                            inserted: "\n".into(),
                            deleted: String::new(),
                        });
                    } else if key == "Backspace" || key == "Delete" {
                        meta.backspace_chars = 1;
                        edit = Some(L1Edit {
                            inserted: String::new(),
                            deleted: "x".into(),
                        });
                    } else if l0.payload.is_typing_keydown()
                        || (key.chars().count() == 1
                            && !l0.payload.modifiers.ctrl
                            && !l0.payload.modifiers.meta
                            && !l0.payload.modifiers.alt)
                    {
                        if !key.is_empty() {
                            meta.real_inserted = key.to_owned();
                        }
                        let ins = if key.is_empty() { "x" } else { key };
                        typed_bytes = typed_bytes.saturating_add(ins.len() as u64);
                        edit = Some(L1Edit {
                            inserted: ins.to_owned(),
                            deleted: String::new(),
                        });
                    }
                }
                _ => {}
            }
        } else if let Some(ref e) = edit {
            if meta.modality.as_deref() != Some("quoted_source") {
                typed_bytes = typed_bytes.saturating_add(e.inserted.len() as u64);
            }
        }

        burst_events.push(BurstEvent {
            post_id: doc_id.to_owned(),
            node_id,
            tx_id,
            hw_ts_us,
            pulse,
            edit,
            signals,
        });
        text_meta.push(meta);
    }

    Ok(ParsedPulseEvents {
        burst_events,
        text_meta,
        paste_bytes: paste_bytes.min(i64::MAX as u64) as i64,
        typed_bytes: typed_bytes.min(i64::MAX as u64) as i64,
        min_hw_ts_us: min_ts.map(|v| v.min(i64::MAX as u64) as i64),
        max_hw_ts_us: max_ts.map(|v| v.min(i64::MAX as u64) as i64),
    })
}

fn selection_span_chars(payload_obj: Option<&Map<String, Value>>) -> usize {
    let Some(range) = payload_obj
        .and_then(|p| p.get("range"))
        .and_then(Value::as_object)
    else {
        return 1;
    };
    let anchor_node = range
        .get("anchor")
        .and_then(|a| a.get("node_id"))
        .and_then(Value::as_str);
    let head_node = range
        .get("head")
        .and_then(|h| h.get("node_id"))
        .and_then(Value::as_str);
    if anchor_node.is_some() && anchor_node == head_node {
        let a_off = range
            .get("anchor")
            .and_then(|a| a.get("offset"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let h_off = range
            .get("head")
            .and_then(|h| h.get("offset"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        a_off.abs_diff(h_off) as usize
    } else {
        1
    }
}

const BURST_CONCEPT_STOPWORDS: &[&str] = &[
    "about",
    "above",
    "across",
    "after",
    "again",
    "against",
    "almost",
    "along",
    "already",
    "also",
    "although",
    "always",
    "among",
    "another",
    "around",
    "assistant",
    "because",
    "become",
    "becomes",
    "been",
    "before",
    "being",
    "below",
    "between",
    "block",
    "both",
    "cannot",
    "chapter",
    "chat",
    "composition",
    "concluding",
    "could",
    "does",
    "doing",
    "done",
    "down",
    "draft",
    "during",
    "each",
    "edit",
    "edited",
    "editing",
    "either",
    "enough",
    "essay",
    "even",
    "every",
    "first",
    "from",
    "further",
    "given",
    "going",
    "hand",
    "have",
    "having",
    "heading",
    "here",
    "however",
    "into",
    "itself",
    "just",
    "keep",
    "keeps",
    "like",
    "made",
    "make",
    "makes",
    "making",
    "many",
    "markdown",
    "might",
    "more",
    "most",
    "much",
    "must",
    "need",
    "needs",
    "never",
    "next",
    "note",
    "notes",
    "nothing",
    "often",
    "once",
    "only",
    "opening",
    "other",
    "others",
    "over",
    "page",
    "paragraph",
    "prompt",
    "quite",
    "rather",
    "really",
    "reply",
    "response",
    "rewritten",
    "right",
    "same",
    "second",
    "section",
    "seem",
    "seems",
    "sentence",
    "several",
    "shall",
    "should",
    "since",
    "some",
    "something",
    "stet",
    "still",
    "such",
    "take",
    "taken",
    "takes",
    "than",
    "that",
    "their",
    "theirs",
    "them",
    "themselves",
    "then",
    "there",
    "therefore",
    "these",
    "they",
    "thing",
    "things",
    "think",
    "this",
    "those",
    "though",
    "three",
    "through",
    "thus",
    "today",
    "together",
    "turn",
    "typed",
    "typing",
    "under",
    "until",
    "untitled",
    "upon",
    "user",
    "using",
    "very",
    "want",
    "wants",
    "well",
    "were",
    "what",
    "whatever",
    "when",
    "where",
    "whether",
    "which",
    "while",
    "whose",
    "will",
    "with",
    "within",
    "without",
    "word",
    "words",
    "work",
    "works",
    "would",
    "write",
    "writing",
    "written",
    "your",
    "yours",
];

fn is_burst_stopword(word: &str) -> bool {
    word.chars().count() < 3
        || word.chars().all(|c| c.is_ascii_digit())
        || BURST_CONCEPT_STOPWORDS.binary_search(&word).is_ok()
}

fn burst_content_words(raw_text: &str) -> BTreeSet<String> {
    let mut words = BTreeSet::new();
    for raw_word in raw_text.split(|c: char| !(c.is_alphabetic() || c == '-')) {
        let norm = raw_word.trim_matches('-').to_lowercase();
        if (3..=32).contains(&norm.chars().count()) && !is_burst_stopword(&norm) {
            words.insert(norm);
        }
    }
    words
}

fn levenshtein_within(a: &str, b: &str, max_dist: usize) -> bool {
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let alen = ac.len();
    let blen = bc.len();
    if alen.abs_diff(blen) > max_dist {
        return false;
    }
    let mut prev: Vec<usize> = (0..=blen).collect();
    let mut curr: Vec<usize> = vec![0; blen + 1];
    for i in 1..=alen {
        curr[0] = i;
        let mut row_min = curr[0];
        for j in 1..=blen {
            let cost = usize::from(ac[i - 1] != bc[j - 1]);
            curr[j] = (prev[j] + 1)
                .min(curr[j - 1] + 1)
                .min(prev[j - 1] + cost);
            row_min = row_min.min(curr[j]);
        }
        if row_min > max_dist {
            return false;
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[blen] <= max_dist
}

/// True when a candidate ghost word is merely a mid-word prefix, truncation, or 1–2 char typo fix
/// of a surviving word (e.g., `"sovreign"` -> `"sovereign"`, `"encryp"` -> `"encrypted"`).
fn is_typo_or_prefix_of_surviving_word(word: &str, surviving_words: &BTreeSet<String>) -> bool {
    let wlen = word.chars().count();
    for sw in surviving_words {
        if sw == word {
            return true;
        }
        if wlen >= 4 && (sw.starts_with(word) || word.starts_with(sw.as_str())) {
            return true;
        }
        let max_d = if wlen >= 7 { 2 } else if wlen >= 5 { 1 } else { 0 };
        if max_d > 0 && levenshtein_within(word, sw, max_d) {
            return true;
        }
    }
    false
}

/// Filter raw deleted-text concepts so only genuine abandoned concepts (not typo fixes or short
/// keystroke backspace fragments) yield ghost `#meme` nodes.
pub(crate) fn extract_substantive_ghost_concepts(
    deleted_text: &str,
    surviving_text: &str,
    surviving_concepts: &BTreeSet<String>,
    existing_meme_lookup: impl Fn(&str) -> bool,
    max_concepts: usize,
) -> Vec<String> {
    if max_concepts == 0 || deleted_text.trim().is_empty() {
        return Vec::new();
    }
    let deleted_words = burst_content_words(deleted_text);
    let trimmed_len = deleted_text.trim().chars().count();
    let is_substantive_span = trimmed_len >= 10 || deleted_words.len() >= 2;
    let surviving_words = burst_content_words(surviving_text);

    extract_burst_concepts(deleted_text, max_concepts.saturating_mul(2))
        .into_iter()
        .filter(|concept| {
            if surviving_concepts.contains(concept) {
                return false;
            }
            let parts: Vec<&str> = concept.split_whitespace().collect();
            if parts.is_empty() {
                return false;
            }
            // Drop typo/prefix edits of surviving words (e.g. "sovreign" -> "sovereign").
            if parts
                .iter()
                .all(|p| is_typo_or_prefix_of_surviving_word(p, &surviving_words))
            {
                return false;
            }
            // A ghost must either match an existing vault #meme, be a multi-word concept phrase,
            // or come from a substantive deleted span (>= 10 chars or >= 2 content words, >= 6-char word).
            if existing_meme_lookup(concept) {
                return true;
            }
            if parts.len() >= 2 {
                return true;
            }
            is_substantive_span && parts[0].chars().count() >= 6
        })
        .take(max_concepts)
        .collect()
}

/// Deterministic, zero-LLM concept/bigram extractor run on every sealed burst's text delta so
/// fluent bursts and negative-space cuts immediately populate per-burst `#meme` subgraphs.
pub(crate) fn extract_burst_concepts(raw_text: &str, max_concepts: usize) -> Vec<String> {
    if max_concepts == 0 || raw_text.trim().is_empty() {
        return Vec::new();
    }
    let cleaned: String = raw_text
        .chars()
        .map(|c| {
            if matches!(c, '#' | '*' | '_' | '`' | '~' | '>') {
                ' '
            } else {
                c
            }
        })
        .collect();

    let mut bigram_scores: BTreeMap<String, usize> = BTreeMap::new();
    let mut unigram_scores: BTreeMap<String, usize> = BTreeMap::new();
    let mut first_order: BTreeMap<String, usize> = BTreeMap::new();
    let mut order_seq = 0usize;

    for clause in cleaned.split([
        '.', ',', '!', '?', ';', ':', '\n', '\r', '(', ')', '[', ']', '{', '}', '"', '“', '”', '—',
        '–', '/',
    ]) {
        let mut clause_words: Vec<String> = Vec::new();
        for raw_word in clause.split_whitespace() {
            if raw_word.starts_with("http://") || raw_word.starts_with("https://") {
                continue;
            }
            let norm: String = raw_word
                .chars()
                .filter(|c| c.is_alphabetic() || *c == '-')
                .collect::<String>()
                .trim_matches('-')
                .to_lowercase();
            if (3..=32).contains(&norm.chars().count()) {
                clause_words.push(norm);
            }
        }

        for pair in clause_words.windows(2) {
            let a = &pair[0];
            let b = &pair[1];
            if a == b || is_burst_stopword(a) || is_burst_stopword(b) {
                continue;
            }
            let total_chars = a.chars().count() + b.chars().count();
            if (8..=48).contains(&total_chars) {
                let phrase = format!("{a} {b}");
                *bigram_scores.entry(phrase.clone()).or_insert(0) += 3 + total_chars.min(12);
                first_order.entry(phrase).or_insert_with(|| {
                    order_seq += 1;
                    order_seq
                });
            }
        }

        for w in &clause_words {
            if is_burst_stopword(w) || w.chars().count() < 5 {
                continue;
            }
            *unigram_scores.entry(w.clone()).or_insert(0) += 1 + w.chars().count().min(10);
            first_order.entry(w.clone()).or_insert_with(|| {
                order_seq += 1;
                order_seq
            });
        }
    }

    let mut ranked_bigrams: Vec<(String, usize, usize)> = bigram_scores
        .into_iter()
        .map(|(k, score)| {
            let ord = first_order.get(&k).copied().unwrap_or(usize::MAX);
            (k, score, ord)
        })
        .collect();
    ranked_bigrams.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));

    let mut out: Vec<String> = Vec::new();
    let mut covered_words: BTreeSet<String> = BTreeSet::new();
    for (phrase, _, _) in ranked_bigrams {
        if out.len() >= max_concepts {
            break;
        }
        let parts: Vec<&str> = phrase.split_whitespace().collect();
        if parts.iter().all(|p| covered_words.contains(*p)) {
            continue;
        }
        for p in parts {
            covered_words.insert(p.to_owned());
        }
        out.push(phrase);
    }

    if out.len() < max_concepts {
        let mut ranked_unigrams: Vec<(String, usize, usize)> = unigram_scores
            .into_iter()
            .filter(|(w, _)| !covered_words.contains(w))
            .map(|(k, score)| {
                let ord = first_order.get(&k).copied().unwrap_or(usize::MAX);
                (k, score, ord)
            })
            .collect();
        ranked_unigrams.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
        for (word, _, _) in ranked_unigrams {
            if out.len() >= max_concepts {
                break;
            }
            out.push(word);
        }
    }

    out
}

fn compact_burst_text(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let truncated: String = collapsed
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        format!("{}…", truncated.trim_end())
    }
}

#[derive(Clone, Debug)]
struct ExtractedBurstSlice {
    inserted_text: String,
    deleted_text: String,
    after_block_text: String,
    is_pure_agent: bool,
    modality: Option<String>,
}

pub(crate) struct CompiledBurstsSummary {
    pub(crate) trace_summary: TraceSummary,
    pub(crate) burst_ids: Vec<i64>,
    pub(crate) minted_burst_ids: Vec<i64>,
    pub(crate) burst_node_ids: Vec<String>,
    pub(crate) minted_burst_node_ids: Vec<String>,
    pub(crate) meme_node_ids: Vec<String>,
}

fn normalize_scoped_meme_label(raw_label: &str) -> Option<String> {
    let collapsed = raw_label
        .trim()
        .trim_start_matches('#')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let normalized = collapsed
        .trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '!' | '?' | '"' | '\''))
        .trim()
        .to_lowercase();
    if normalized.len() < 2 || normalized.chars().count() > 64 {
        return None;
    }
    Some(normalized)
}

/// Read-only lookup of an already-existing non-pruned `#meme` hub (respecting `vault_only`
/// visibility isolation). Never mints new `#meme` nodes from raw keystroke bigrams.
fn lookup_existing_scoped_meme_in_tx(
    tx: &Transaction<'_>,
    raw_label: &str,
    visibility: Visibility,
) -> Result<Option<String>, StoreError> {
    let Some(normalized) = normalize_scoped_meme_label(raw_label) else {
        return Ok(None);
    };
    let existing_id: Option<String> = if visibility == Visibility::VaultOnly {
        tx.query_row(
            "SELECT id FROM nodes \
             WHERE kind = 'meme' AND LOWER(TRIM(content)) = ?1 \
               AND COALESCE(json_extract(meta_json, '$.ui_state'), '') <> 'pruned' \
               AND COALESCE(json_extract(local_meta_json, '$.ui_state'), '') <> 'pruned' \
             ORDER BY CASE visibility WHEN 'vault_only' THEN 0 ELSE 1 END, created_at, id LIMIT 1",
            params![normalized],
            |row| row.get(0),
        )
        .optional()?
    } else {
        tx.query_row(
            "SELECT n.id FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.kind = 'meme' AND LOWER(TRIM(n.content)) = ?1 \
               AND ev.effective_visibility <> 'vault_only' \
               AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
               AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
             ORDER BY n.created_at, n.id LIMIT 1",
            params![normalized],
            |row| row.get(0),
        )
        .optional()?
    };
    Ok(existing_id)
}

fn ensure_scoped_meme_in_tx(
    tx: &Transaction<'_>,
    raw_label: &str,
    visibility: Visibility,
    author_pubkey: &str,
    now: i64,
) -> Result<Option<String>, StoreError> {
    let Some(normalized) = normalize_scoped_meme_label(raw_label) else {
        return Ok(None);
    };
    if let Some(id) = lookup_existing_scoped_meme_in_tx(tx, &normalized, visibility)? {
        return Ok(Some(id));
    }

    let author_role = super::author_role_in_tx(tx, author_pubkey)?;
    let mut created_at = now;
    let mut input = NewNode {
        id: String::new(),
        kind: NodeKind::Meme,
        author_pubkey: author_pubkey.to_owned(),
        parent_id: None,
        span: None,
        content: normalized,
        visibility,
        publish_after: None,
        heads: Vec::new(),
        meta_json: None,
        created_at,
    };
    let default_meta = r#"{"head_hash":"","heads":[]}"#;
    loop {
        let candidate_id = signing::compute_node_id(&input, author_role, default_meta);
        let exists: Option<String> = tx
            .query_row(
                "SELECT id FROM nodes WHERE id = ?1",
                params![candidate_id],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            break;
        }
        created_at += 1;
        input.created_at = created_at;
    }
    let minted_id = insert_node_with_local_meta_in_tx(tx, &input, "{}")?;
    Ok(Some(minted_id))
}

fn attach_burst_meme_witness_in_tx(
    tx: &Transaction<'_>,
    burst_node_id: &str,
    meme_node_id: &str,
    bot_pubkey: &str,
    survived: bool,
    rationale: &str,
    now: i64,
) -> Result<String, StoreError> {
    let existing_arrow_id: Option<String> = tx
        .query_row(
            "SELECT id FROM arrows \
             WHERE source_id = ?1 AND target_id = ?2 \
               AND role = 'associative' AND type = 'tagged_with' \
               AND status <> 'pruned' AND valid_until IS NULL \
             LIMIT 1",
            params![burst_node_id, meme_node_id],
            |row| row.get(0),
        )
        .optional()?;

    let arrow_id = match existing_arrow_id {
        Some(id) => id,
        None => {
            let meta_str = json!({
                "origin": if survived { "burst_concept" } else { "negative_space_cut" },
                "survived": survived,
            })
            .to_string();
            insert_arrow_returning_id_in_tx(
                tx,
                &NewArrow {
                    id: String::new(),
                    source_id: burst_node_id.to_owned(),
                    target_id: meme_node_id.to_owned(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::TaggedWith,
                    author_pubkey: bot_pubkey.to_owned(),
                    status: ArrowStatus::Proposed,
                    rationale: Some(rationale.to_owned()),
                    meta_json: Some(meta_str),
                    valid_from: now,
                    valid_until: None,
                    created_at: now,
                },
            )?
        }
    };

    upsert_witness_if_source_node_in_tx(tx, burst_node_id, &arrow_id, survived, now)?;
    if survived {
        tx.execute(
            "UPDATE arrows SET canon_hits = canon_hits + 1 WHERE id = ?1",
            params![arrow_id],
        )?;
    } else {
        tx.execute(
            "UPDATE arrows SET ghost_hits = ghost_hits + 1 WHERE id = ?1",
            params![arrow_id],
        )?;
    }
    Ok(arrow_id)
}

#[allow(clippy::too_many_arguments)]
fn attach_meme_supersedes_in_tx(
    tx: &Transaction<'_>,
    kept_meme_id: &str,
    deleted_meme_id: &str,
    bot_pubkey: &str,
    block_id: &str,
    burst_ord: usize,
    kept_label: &str,
    deleted_label: &str,
    now: i64,
) -> Result<Option<String>, StoreError> {
    if kept_meme_id.is_empty() || deleted_meme_id.is_empty() || kept_meme_id == deleted_meme_id {
        return Ok(None);
    }
    let existing_arrow_id: Option<String> = tx
        .query_row(
            "SELECT id FROM arrows \
             WHERE source_id = ?1 AND target_id = ?2 \
               AND role = 'associative' AND type = 'supersedes' \
               AND status <> 'pruned' AND valid_until IS NULL \
             LIMIT 1",
            params![kept_meme_id, deleted_meme_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = existing_arrow_id {
        return Ok(Some(id));
    }

    let meta_str = json!({
        "origin": "burst_rewrite_supersedes",
        "block_id": block_id,
        "burst_ord": burst_ord,
    })
    .to_string();
    let arrow_id = insert_arrow_returning_id_in_tx(
        tx,
        &NewArrow {
            id: String::new(),
            source_id: kept_meme_id.to_owned(),
            target_id: deleted_meme_id.to_owned(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supersedes,
            author_pubkey: bot_pubkey.to_owned(),
            status: ArrowStatus::Proposed,
            rationale: Some(format!(
                "kept #{kept_label} superseded deleted #{deleted_label}"
            )),
            meta_json: Some(meta_str),
            valid_from: now,
            valid_until: None,
            created_at: now,
        },
    )?;
    Ok(Some(arrow_id))
}

pub(crate) fn rebuild_bursts_and_trace_in_tx(
    tx: &Transaction<'_>,
    doc_id: &str,
    now: i64,
    seal_trailing_burst: bool,
) -> Result<CompiledBurstsSummary, StoreError> {
    struct StoredBatch {
        session_id: String,
        paste_bytes: i64,
        typed_bytes: i64,
        min_hw_ts_us: Option<i64>,
        max_hw_ts_us: Option<i64>,
        batch_hash: String,
        events_json: String,
    }

    let mut stmt = tx.prepare(
        "SELECT session_id, paste_bytes, typed_bytes, min_hw_ts_us, max_hw_ts_us, \
                batch_hash, events_json \
         FROM v8_trace_batches WHERE doc_id = ?1 ORDER BY id",
    )?;
    let batches: Vec<StoredBatch> = stmt
        .query_map(params![doc_id], |row| {
            Ok(StoredBatch {
                session_id: row.get(0)?,
                paste_bytes: row.get(1)?,
                typed_bytes: row.get(2)?,
                min_hw_ts_us: row.get(3)?,
                max_hw_ts_us: row.get(4)?,
                batch_hash: row.get(5)?,
                events_json: row.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut all_events: Vec<BurstEvent> = Vec::new();
    let mut all_meta: Vec<PulseEventTextMeta> = Vec::new();
    let mut session_spans: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    let mut total_paste_bytes: i64 = 0;
    let mut total_typed_bytes: i64 = 0;
    let mut max_ts_us: u64 = 0;

    for batch in &batches {
        let is_agent = batch.session_id.starts_with("stet_agent");
        total_paste_bytes = total_paste_bytes.saturating_add(batch.paste_bytes);
        total_typed_bytes = total_typed_bytes.saturating_add(batch.typed_bytes);
        if !is_agent {
            if let (Some(b_min), Some(b_max)) = (batch.min_hw_ts_us, batch.max_hw_ts_us) {
                session_spans
                    .entry(batch.session_id.clone())
                    .and_modify(|(s_min, s_max)| {
                        *s_min = (*s_min).min(b_min);
                        *s_max = (*s_max).max(b_max);
                    })
                    .or_insert((b_min, b_max));
            }
        }
        let raw_events: Vec<Value> = serde_json::from_str(&batch.events_json)
            .map_err(|err| StoreError::InvalidStoredValue(err.to_string()))?;
        let parsed = convert_pulse_events(doc_id, &raw_events)?;
        for (ev, mut em) in parsed.burst_events.into_iter().zip(parsed.text_meta) {
            max_ts_us = max_ts_us.max(ev.hw_ts_us);
            em.is_agent_session = is_agent;
            all_events.push(ev);
            all_meta.push(em);
        }
    }

    let thresholds = BurstThresholds::default();
    let flush_hw_us = max_ts_us.saturating_add(thresholds.pause_us + 1);
    let drafts: Vec<DiffSnapshot> = if all_events.is_empty() {
        Vec::new()
    } else {
        analyze(&all_events, &thresholds, flush_hw_us)
    };

    // Run an identical indexed pass where `tx_id` is 1..=all_events.len() so each burst's exact
    // event slice `[start_idx..end_idx]` is recovered without altering `draft` JCS or `trace_root_hash`.
    let slice_bounds: Vec<(usize, usize)> = if all_events.is_empty() {
        Vec::new()
    } else {
        let mut indexed = all_events.clone();
        for (i, ev) in indexed.iter_mut().enumerate() {
            ev.tx_id = Some((i + 1) as i64);
        }
        analyze(&indexed, &thresholds, flush_hw_us)
            .into_iter()
            .map(|sd| {
                let first = sd.tx_first.unwrap_or(1).max(1) as usize - 1;
                let last = sd.tx_last.unwrap_or((first + 1) as i64).max(1) as usize;
                (first.min(all_meta.len()), last.min(all_meta.len()))
            })
            .collect()
    };

    // Reconstruct per-burst inserted/deleted text and simulated/explicit block state.
    let live_block_texts: BTreeMap<String, String> = {
        let mut stmt =
            tx.prepare("SELECT block_id, content FROM live_projections WHERE doc_id = ?1")?;
        let rows = stmt.query_map(params![doc_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.collect::<rusqlite::Result<BTreeMap<_, _>>>()?
    };

    let mut running_block_text: BTreeMap<String, String> = BTreeMap::new();
    let mut extracted_slices: Vec<ExtractedBurstSlice> = Vec::with_capacity(drafts.len());
    for (idx, draft) in drafts.iter().enumerate() {
        let block_id = draft.node_id.clone().unwrap_or_default();
        let before_block_text = running_block_text
            .get(&block_id)
            .cloned()
            .unwrap_or_default();
        let (start_i, end_i) = slice_bounds.get(idx).copied().unwrap_or((0, 0));
        let mut inserted_text = String::new();
        let mut deleted_text = String::new();
        let mut explicit_after: Option<String> = None;
        let mut simulated = before_block_text.clone();
        let mut saw_human_event = false;
        let mut burst_modality: Option<String> = None;

        for em in all_meta.get(start_i..end_i).unwrap_or(&[]) {
            if !em.is_agent_session {
                saw_human_event = true;
            }
            if let Some(ref m) = em.modality {
                if m != "keyboard" && burst_modality.is_none() {
                    burst_modality = Some(m.clone());
                }
            }
            if !em.real_deleted.is_empty() {
                deleted_text.push_str(&em.real_deleted);
            } else if em.backspace_chars > 0 {
                let mut popped = Vec::new();
                for _ in 0..em.backspace_chars {
                    if let Some(ch) = simulated.pop() {
                        popped.push(ch);
                    }
                }
                popped.reverse();
                let popped_str: String = popped.into_iter().collect();
                if !popped_str.is_empty() {
                    deleted_text.push_str(&popped_str);
                } else if !inserted_text.is_empty() {
                    for _ in 0..em.backspace_chars {
                        if let Some(ch) = inserted_text.pop() {
                            deleted_text.push(ch);
                        }
                    }
                }
            }
            if !em.real_inserted.is_empty() {
                inserted_text.push_str(&em.real_inserted);
                simulated.push_str(&em.real_inserted);
            }
            if let Some(ref bt) = em.block_text {
                explicit_after = Some(bt.clone());
                simulated.clone_from(bt);
            }
        }

        let after_block_text = explicit_after.unwrap_or_else(|| {
            if !simulated.trim().is_empty() {
                simulated
            } else {
                live_block_texts.get(&block_id).cloned().unwrap_or_default()
            }
        });
        if !block_id.is_empty() && !after_block_text.is_empty() {
            running_block_text.insert(block_id, after_block_text.clone());
        }

        extracted_slices.push(ExtractedBurstSlice {
            inserted_text,
            deleted_text,
            after_block_text,
            is_pure_agent: !saw_human_event && start_i < end_i,
            modality: burst_modality,
        });
    }

    // Replace `doc_id`'s rows in `v8_bursts` with the deterministic snapshots.
    tx.execute("DELETE FROM v8_bursts WHERE doc_id = ?1", params![doc_id])?;

    let mut hasher = Sha256::new();
    hasher.update(b"stet.trace.root.v1\0");
    hasher.update(doc_id.as_bytes());
    hasher.update(b"\0batches\0");
    for batch in &batches {
        hasher.update(batch.batch_hash.as_bytes());
        hasher.update(b"\n");
    }
    hasher.update(b"\0bursts\0");

    let mut revision_count: i64 = 0;
    for (idx, draft) in drafts.iter().enumerate() {
        let is_rev = draft.is_revision() || draft.undo_count > 0;
        if is_rev {
            revision_count += 1;
        }
        let close_reason = serde_json::to_value(draft.close_reason)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "pause".to_owned());
        let block_id = draft.node_id.clone().unwrap_or_default();
        let tx_first = draft.tx_first.unwrap_or(0);
        let tx_last = draft.tx_last.unwrap_or(tx_first);
        let t_start = draft.t_start_hw_us.min(i64::MAX as u64) as i64;
        let t_end = draft.t_end_hw_us.min(i64::MAX as u64) as i64;

        // Commit pure draft JCS into trace_root_hash before attaching local text summary.
        let mut draft_val = serde_json::to_value(draft)
            .map_err(|err| StoreError::Internal(format!("serialize burst draft: {err}")))?;
        let draft_jcs = signing::canonicalize_jcs(&draft_val);
        hasher.update(draft_jcs.as_bytes());
        hasher.update(b"\n");

        if let (Some(obj), Some(slice)) = (draft_val.as_object_mut(), extracted_slices.get(idx)) {
            obj.insert(
                "text".into(),
                json!({
                    "inserted": slice.inserted_text,
                    "deleted": slice.deleted_text,
                    "block_text": slice.after_block_text,
                }),
            );
        }
        let stored_snapshot_json = signing::canonicalize_jcs(&draft_val);

        tx.execute(
            "INSERT INTO v8_bursts(doc_id, block_id, tx_first, tx_last, t_start_hw_us, \
                                   t_end_hw_us, close_reason, high_friction, is_revision, \
                                   paste_bytes, snapshot_json, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, ?11)",
            params![
                doc_id,
                block_id,
                tx_first,
                tx_last,
                t_start,
                t_end,
                close_reason,
                draft.high_friction as i64,
                is_rev as i64,
                stored_snapshot_json,
                now + idx as i64
            ],
        )?;
    }

    let edit_span_us: i64 = session_spans
        .values()
        .map(|(s_min, s_max)| s_max.saturating_sub(*s_min))
        .fold(0i64, i64::saturating_add);
    let edit_span_ms = edit_span_us / 1_000;
    let total_input_bytes = total_paste_bytes.saturating_add(total_typed_bytes);
    let paste_ratio = if total_input_bytes <= 0 {
        0.0
    } else {
        let raw = (total_paste_bytes as f64 / total_input_bytes as f64).clamp(0.0, 1.0);
        (raw * 10_000.0).round() / 10_000.0
    };
    let trace_root_hash = hex::encode(hasher.finalize());

    // Compile every closed L2 burst into an immutable `kind = 'snapshot'` graph node, trajectory
    // DAG arrows (`replies_to` / `forks_from` / `supersedes`), `burst_rewrite` DPO contrast pairs,
    // and deterministic per-burst `#meme` semantic subgraphs (`canon_hits` vs `ghost_hits`).
    let sealed_len = if seal_trailing_burst
        || drafts
            .last()
            .is_some_and(|d| d.close_reason != CloseReason::Pause)
    {
        drafts.len()
    } else {
        drafts.len().saturating_sub(1)
    };

    let doc_eff_vis: String = tx.query_row(
        "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
        params![doc_id],
        |row| row.get(0),
    )?;
    let burst_visibility = if doc_eff_vis == "vault_only" {
        Visibility::VaultOnly
    } else {
        Visibility::Staged
    };

    let mut burst_ids = Vec::new();
    let mut minted_burst_ids = Vec::new();
    let mut burst_node_ids = Vec::new();
    let mut minted_burst_node_ids = Vec::new();
    let mut meme_id_set = BTreeSet::new();

    if sealed_len > 0 {
        let (root_pubkey, _) = root_seed(tx)?;
        let mut bot_pubkey_opt: Option<String> = None;
        let mut prev_burst_node_id: Option<String> = None;
        let mut prev_block_burst: BTreeMap<String, (String, String)> = BTreeMap::new();
        let mut pending_block_ghosts: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

        for idx in 0..sealed_len {
            let draft = &drafts[idx];
            let slice = &extracted_slices[idx];
            if slice.is_pure_agent {
                continue;
            }
            let block_id = draft.node_id.clone().unwrap_or_default();

            let existing_burst_id: Option<String> = tx
                .query_row(
                    "SELECT id FROM nodes \
                     WHERE parent_id = ?1 AND kind = 'snapshot' \
                       AND json_extract(meta_json, '$.snapshot_role') = 'l2_burst' \
                       AND CAST(json_extract(meta_json, '$.burst.burst_ord') AS INTEGER) = ?2 \
                     ORDER BY created_at, id LIMIT 1",
                    params![doc_id, idx as i64],
                    |row| row.get(0),
                )
                .optional()?;

            if let Some(existing_id) = existing_burst_id {
                prev_burst_node_id = Some(existing_id.clone());
                if !block_id.is_empty() {
                    if draft.chars_inserted == 0 && draft.chars_deleted > 0 {
                        let mut gstmt = tx.prepare(
                            "SELECT m.id, m.content FROM arrows a \
                             JOIN nodes m ON m.id = a.target_id \
                             WHERE a.source_id = ?1 AND a.role = 'associative' \
                               AND a.type = 'tagged_with' AND a.status <> 'pruned' \
                               AND a.valid_until IS NULL AND a.ghost_hits > 0 AND a.canon_hits = 0 \
                               AND m.kind = 'meme' \
                             ORDER BY a.created_at, a.id LIMIT 3",
                        )?;
                        let rows = gstmt.query_map(params![&existing_id], |row| {
                            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                        })?;
                        let entry = pending_block_ghosts.entry(block_id.clone()).or_default();
                        for row in rows {
                            let pair = row?;
                            if !entry.iter().any(|(gid, _)| gid == &pair.0) {
                                entry.push(pair);
                            }
                        }
                        if entry.len() > 3 {
                            let keep_from = entry.len() - 3;
                            entry.drain(0..keep_from);
                        }
                    } else if draft.chars_inserted > 0 {
                        pending_block_ghosts.remove(&block_id);
                    }
                    if !slice.after_block_text.is_empty() {
                        prev_block_burst.insert(
                            block_id,
                            (existing_id.clone(), slice.after_block_text.clone()),
                        );
                    }
                }
                burst_ids.push((idx + 1) as i64);
                burst_node_ids.push(existing_id);
                continue;
            }

            let is_rev = draft.is_revision() || draft.undo_count > 0;
            let close_reason = serde_json::to_value(draft.close_reason)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "pause".to_owned());
            let duration_ms =
                (draft.t_end_hw_us.saturating_sub(draft.t_start_hw_us) / 1_000) as i64;
            let posture = if draft.chars_inserted == 0 && draft.chars_deleted > 0 {
                "cut"
            } else if draft.high_friction {
                "friction"
            } else if is_rev {
                "revision"
            } else if draft.rollover_rate.unwrap_or(0.0) >= 0.20 {
                "rollover"
            } else {
                "fluent"
            };

            let ins_clean = compact_burst_text(&slice.inserted_text, 280);
            let del_clean = compact_burst_text(&slice.deleted_text, 160);
            let after_clean = compact_burst_text(&slice.after_block_text, 240);
            let burst_content = if !ins_clean.is_empty() && !del_clean.is_empty() {
                format!("+ {ins_clean}  (− {del_clean})")
            } else if !ins_clean.is_empty() {
                ins_clean.clone()
            } else if !del_clean.is_empty() {
                format!("[cut] − {del_clean}")
            } else if !after_clean.is_empty() {
                after_clean.clone()
            } else {
                format!(
                    "[burst #{} · +{} / -{} chars · {}]",
                    idx + 1,
                    draft.chars_inserted,
                    draft.chars_deleted,
                    close_reason
                )
            };

            let burst_ts = now + idx as i64;
            let burst_modality_str = slice.modality.as_deref().unwrap_or("keyboard");
            let burst_meta = json!({
                "snapshot_role": "l2_burst",
                "burst": {
                    "burst_ord": idx,
                    "burst_doc_id": doc_id,
                    "block_id": block_id,
                    "modality": burst_modality_str,
                    "t_start_hw_us": draft.t_start_hw_us,
                    "t_end_hw_us": draft.t_end_hw_us,
                    "duration_ms": duration_ms,
                    "close_reason": close_reason,
                    "chars_inserted": draft.chars_inserted,
                    "chars_deleted": draft.chars_deleted,
                    "rewrite_count": draft.rewrite_count,
                    "undo_count": draft.undo_count,
                    "high_friction": draft.high_friction,
                    "is_revision": is_rev,
                    "rollover_rate": draft.rollover_rate,
                    "dwell_p50_us": draft.dwell.p50_us,
                    "flight_p50_us": draft.flight.p50_us,
                    "rhythm_breaks": draft.rhythm_breaks,
                    "stall_gaps": draft.stall_gaps,
                    "posture": posture,
                    "inserted_text": slice.inserted_text,
                    "deleted_text": slice.deleted_text,
                }
            })
            .to_string();

            let burst_node_id = insert_node_with_local_meta_in_tx(
                tx,
                &NewNode {
                    id: String::new(),
                    kind: NodeKind::Snapshot,
                    author_pubkey: root_pubkey.clone(),
                    parent_id: Some(doc_id.to_owned()),
                    span: None,
                    content: burst_content,
                    visibility: burst_visibility,
                    publish_after: None,
                    heads: Vec::new(),
                    meta_json: Some(burst_meta),
                    created_at: burst_ts,
                },
                r#"{"board":"burst"}"#,
            )?;

            // 1. Causal trajectory DAG edge from previous burst (`forks_from` on pivot/cut/undo, else `replies_to`)
            let is_branch_pivot = draft.undo_count > 0
                || matches!(
                    draft.close_reason,
                    CloseReason::Undo | CloseReason::BigDelete
                )
                || (is_rev && draft.chars_deleted >= 8);
            if let Some(ref prev_id) = prev_burst_node_id {
                let traj_type = if is_branch_pivot {
                    ArrowType::ForksFrom
                } else {
                    ArrowType::RepliesTo
                };
                let traj_arrow_id = insert_arrow_returning_id_in_tx(
                    tx,
                    &NewArrow {
                        id: String::new(),
                        source_id: burst_node_id.clone(),
                        target_id: prev_id.clone(),
                        role: ArrowRole::Causal,
                        arrow_type: traj_type,
                        author_pubkey: root_pubkey.clone(),
                        status: ArrowStatus::Canon,
                        rationale: Some(format!("burst #{} ({posture})", idx + 1)),
                        meta_json: Some(
                            json!({
                                "origin": "burst_trajectory",
                                "burst_ord": idx,
                                "posture": posture,
                            })
                            .to_string(),
                        ),
                        valid_from: burst_ts,
                        valid_until: None,
                        created_at: burst_ts,
                    },
                )?;
                let survived_flag = !(draft.chars_inserted == 0 && draft.chars_deleted > 0);
                upsert_witness_if_source_node_in_tx(
                    tx,
                    &burst_node_id,
                    &traj_arrow_id,
                    survived_flag,
                    burst_ts,
                )?;
            }

            // 2. Same-block rewrite superseding + `burst_rewrite` DPO contrast pair harvesting
            if !block_id.is_empty() && (is_rev || draft.chars_deleted >= 6) {
                if let Some((prev_blk_burst_id, prev_blk_text)) = prev_block_burst.get(&block_id) {
                    if prev_blk_burst_id != &burst_node_id
                        && !prev_blk_text.trim().is_empty()
                        && !slice.after_block_text.trim().is_empty()
                        && prev_blk_text.trim() != slice.after_block_text.trim()
                    {
                        let sup_vf = burst_ts + 1;
                        let sup_arrow_id = insert_arrow_returning_id_in_tx(
                            tx,
                            &NewArrow {
                                id: String::new(),
                                source_id: burst_node_id.clone(),
                                target_id: prev_blk_burst_id.clone(),
                                role: ArrowRole::Associative,
                                arrow_type: ArrowType::Supersedes,
                                author_pubkey: root_pubkey.clone(),
                                status: ArrowStatus::Canon,
                                rationale: Some(format!(
                                    "burst #{} rewrote block `{block_id}`",
                                    idx + 1
                                )),
                                meta_json: Some(
                                    json!({
                                        "origin": "burst_rewrite",
                                        "block_id": block_id,
                                        "burst_ord": idx,
                                    })
                                    .to_string(),
                                ),
                                valid_from: sup_vf,
                                valid_until: None,
                                created_at: sup_vf,
                            },
                        )?;
                        upsert_witness_if_source_node_in_tx(
                            tx,
                            &burst_node_id,
                            &sup_arrow_id,
                            true,
                            sup_vf,
                        )?;

                        let dpo_id = schema::sha256_hex(
                            format!("dpo:burst_rewrite:{doc_id}:{burst_node_id}").as_bytes(),
                        );
                        tx.execute(
                            "INSERT INTO dpo_pairs(id, meme_or_node_id, prompt_context, \
                                                   preferred_text, rejected_text, signal_source, \
                                                   weight, created_at) \
                             VALUES (?1, ?2, ?3, ?4, ?5, 'burst_rewrite', 1.0, ?6) \
                             ON CONFLICT(id) DO NOTHING",
                            params![
                                dpo_id,
                                burst_node_id,
                                format!("block:{block_id} burst:{}", idx + 1),
                                slice.after_block_text.trim(),
                                prev_blk_text.trim(),
                                sup_vf
                            ],
                        )?;
                    }
                }
            }

            // 3. Zero-cost existing-#meme matching on sealed bursts:
            //    NEVER mint brand-new `#meme` nodes out of raw regex bigrams; only match
            //    already-existing `#meme` hubs in the vault (created by the batched LLM compiler
            //    or human), wiring kept vs ghost witnesses and `[kept] --supersedes--> [deleted]`.
            let surviving_source = if !slice.inserted_text.trim().is_empty() {
                slice.inserted_text.as_str()
            } else if draft.chars_deleted > 0 && draft.chars_inserted == 0 {
                ""
            } else {
                slice.after_block_text.as_str()
            };
            let surviving_concepts = extract_burst_concepts(surviving_source, 4);
            let surviving_set: BTreeSet<String> = surviving_concepts.iter().cloned().collect();
            let mut after_concept_set: BTreeSet<String> =
                extract_burst_concepts(&slice.after_block_text, 6)
                    .into_iter()
                    .collect();
            for c in &surviving_concepts {
                after_concept_set.insert(c.clone());
            }
            let surviving_context = format!("{surviving_source}\n{}", slice.after_block_text);
            let meme_exists = |label: &str| -> bool {
                lookup_existing_scoped_meme_in_tx(tx, label, burst_visibility)
                    .ok()
                    .flatten()
                    .is_some()
            };
            let mut ghost_concepts: Vec<String> = extract_substantive_ghost_concepts(
                &slice.deleted_text,
                &surviving_context,
                &surviving_set,
                meme_exists,
                3,
            );
            if !block_id.is_empty() && (is_rev || draft.chars_deleted >= 6) {
                if let Some((_, prev_blk_text)) = prev_block_burst.get(&block_id) {
                    if !prev_blk_text.trim().is_empty()
                        && !slice.after_block_text.trim().is_empty()
                        && prev_blk_text.trim() != slice.after_block_text.trim()
                    {
                        for prev_c in extract_substantive_ghost_concepts(
                            prev_blk_text,
                            &slice.after_block_text,
                            &after_concept_set,
                            meme_exists,
                            3,
                        ) {
                            if ghost_concepts.len() >= 3 {
                                break;
                            }
                            if !ghost_concepts.contains(&prev_c) {
                                ghost_concepts.push(prev_c);
                            }
                        }
                    }
                }
            }
            ghost_concepts.truncate(3);

            // Match ONLY already-existing vault `#meme` hubs; leave all new meme extraction to the LLM batcher.
            let matched_kept: Vec<(String, String)> = if burst_visibility != Visibility::VaultOnly {
                let mut out = Vec::new();
                for label in &surviving_concepts {
                    if let Some(meme_id) =
                        lookup_existing_scoped_meme_in_tx(tx, label, burst_visibility)?
                    {
                        if !out.iter().any(|(id, _)| id == &meme_id) {
                            out.push((meme_id, label.clone()));
                        }
                    }
                }
                out
            } else {
                Vec::new()
            };
            let matched_ghosts: Vec<(String, String)> = if burst_visibility != Visibility::VaultOnly
            {
                let mut out = Vec::new();
                for label in &ghost_concepts {
                    if let Some(meme_id) =
                        lookup_existing_scoped_meme_in_tx(tx, label, burst_visibility)?
                    {
                        if !matched_kept.iter().any(|(id, _)| id == &meme_id)
                            && !out.iter().any(|(id, _)| id == &meme_id)
                        {
                            out.push((meme_id, label.clone()));
                        }
                    }
                }
                out
            } else {
                Vec::new()
            };

            if !matched_kept.is_empty() || !matched_ghosts.is_empty() {
                let bot_pubkey = match bot_pubkey_opt {
                    Some(ref pk) => pk.clone(),
                    None => {
                        let actor =
                            ensure_derived_actor_in_tx(tx, AuthorRole::Bot, "stet:ontology")?;
                        bot_pubkey_opt = Some(actor.pubkey.clone());
                        actor.pubkey
                    }
                };

                for (meme_id, label) in &matched_kept {
                    attach_burst_meme_witness_in_tx(
                        tx,
                        &burst_node_id,
                        meme_id,
                        &bot_pubkey,
                        true,
                        &format!("burst #{} matched existing #{label}", idx + 1),
                        burst_ts,
                    )?;
                    meme_id_set.insert(meme_id.clone());
                }

                for (meme_id, label) in &matched_ghosts {
                    attach_burst_meme_witness_in_tx(
                        tx,
                        &burst_node_id,
                        meme_id,
                        &bot_pubkey,
                        false,
                        &format!("burst #{} cut existing #{label}", idx + 1),
                        burst_ts,
                    )?;
                    meme_id_set.insert(meme_id.clone());
                }

                // Wire `[kept meme] --supersedes--> [deleted/ghost meme]` for matched existing hubs.
                if !matched_kept.is_empty() && !matched_ghosts.is_empty() {
                    for (g_idx, (ghost_id, ghost_label)) in
                        matched_ghosts.iter().enumerate().take(3)
                    {
                        let (kept_id, kept_label) =
                            &matched_kept[g_idx.min(matched_kept.len() - 1)];
                        attach_meme_supersedes_in_tx(
                            tx,
                            kept_id,
                            ghost_id,
                            &bot_pubkey,
                            &block_id,
                            idx,
                            kept_label,
                            ghost_label,
                            burst_ts + 2,
                        )?;
                    }
                }
                if matched_kept.is_empty() && !matched_ghosts.is_empty() {
                    if !block_id.is_empty() {
                        let entry = pending_block_ghosts.entry(block_id.clone()).or_default();
                        for pair in matched_ghosts {
                            if !entry.iter().any(|(gid, _)| gid == &pair.0) {
                                entry.push(pair);
                            }
                        }
                        if entry.len() > 3 {
                            let keep_from = entry.len() - 3;
                            entry.drain(0..keep_from);
                        }
                    }
                } else if !matched_kept.is_empty() && !block_id.is_empty() {
                    if let Some(pending_ghosts) = pending_block_ghosts.remove(&block_id) {
                        for (g_idx, (ghost_id, ghost_label)) in
                            pending_ghosts.into_iter().enumerate().take(3)
                        {
                            let (kept_id, kept_label) =
                                &matched_kept[g_idx.min(matched_kept.len() - 1)];
                            attach_meme_supersedes_in_tx(
                                tx,
                                kept_id,
                                &ghost_id,
                                &bot_pubkey,
                                &block_id,
                                idx,
                                kept_label,
                                &ghost_label,
                                burst_ts + 2,
                            )?;
                        }
                    }
                }
            }

            prev_burst_node_id = Some(burst_node_id.clone());
            if !block_id.is_empty() && !slice.after_block_text.is_empty() {
                prev_block_burst.insert(
                    block_id,
                    (burst_node_id.clone(), slice.after_block_text.clone()),
                );
            }
            burst_ids.push((idx + 1) as i64);
            minted_burst_ids.push((idx + 1) as i64);
            burst_node_ids.push(burst_node_id.clone());
            minted_burst_node_ids.push(burst_node_id);
        }
    }

    Ok(CompiledBurstsSummary {
        trace_summary: TraceSummary {
            schema: "stet.trace.v1".to_owned(),
            edit_span_ms,
            burst_count: drafts.len() as i64,
            revision_count,
            paste_ratio,
            trace_root_hash,
        },
        burst_ids,
        minted_burst_ids,
        burst_node_ids,
        minted_burst_node_ids,
        meme_node_ids: meme_id_set.into_iter().collect(),
    })
}

pub(crate) use super::util::read_agent_blocks_from_local_meta;

fn write_agent_blocks_into_local_meta(
    local_meta_json: &str,
    agent_blocks: &BTreeSet<String>,
) -> Result<String, StoreError> {
    let mut map = match serde_json::from_str::<Value>(local_meta_json) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    map.remove("agent_blocks_patch");
    if agent_blocks.is_empty() {
        map.remove("agent_blocks");
    } else {
        map.insert(
            "agent_blocks".into(),
            Value::Array(
                agent_blocks
                    .iter()
                    .map(|s| Value::String(s.clone()))
                    .collect(),
            ),
        );
    }
    serde_json::to_string(&Value::Object(map)).map_err(|e| StoreError::Internal(e.to_string()))
}

fn compute_existing_doc_trace_in_tx(
    tx: &Transaction<'_>,
    doc_id: &str,
) -> Result<Option<Value>, StoreError> {
    let human_batch_count: i64 = tx.query_row(
        "SELECT count(*) FROM v8_trace_batches \
         WHERE doc_id = ?1 AND session_id NOT LIKE 'stet_agent%'",
        params![doc_id],
        |row| row.get(0),
    )?;
    if human_batch_count == 0 {
        return Ok(None);
    }
    let compiled = rebuild_bursts_and_trace_in_tx(tx, doc_id, now_ms(), true)?;
    let val = serde_json::to_value(compiled.trace_summary)
        .map_err(|err| StoreError::Internal(format!("serialize trace summary: {err}")))?;
    Ok(Some(val))
}

// ---- Vault methods ------------------------------------------------------------------------

impl Vault {
    /// List all root-signed `stet.delegation.v1` records in creation order.
    pub fn list_delegations(&self) -> Result<Vec<Delegation>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, operator_pubkey, child_pubkey, author_role, label, created_at, \
                        expires_at, author_sig \
                 FROM delegations ORDER BY created_at, id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(Delegation {
                    id: row.get(0)?,
                    operator_pubkey: row.get(1)?,
                    child_pubkey: row.get(2)?,
                    author_role: AuthorRole::from_stored(&row.get::<_, String>(3)?)
                        .map_err(stored_err)?,
                    label: row.get(4)?,
                    created_at: row.get(5)?,
                    expires_at: row.get(6)?,
                    author_sig: hex::encode(row.get::<_, Vec<u8>>(7)?),
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// List all root-signed `stet.attestation.v1` records in creation order.
    pub fn list_attestations(&self) -> Result<Vec<Attestation>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, target_id, author_pubkey, standing, valid_until, created_at, author_sig \
                 FROM attestations ORDER BY created_at, id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(Attestation {
                    id: row.get(0)?,
                    target_id: row.get(1)?,
                    author_pubkey: row.get(2)?,
                    standing: AttestationStanding::from_stored(&row.get::<_, String>(3)?)
                        .map_err(stored_err)?,
                    valid_until: row.get(4)?,
                    created_at: row.get(5)?,
                    author_sig: hex::encode(row.get::<_, Vec<u8>>(6)?),
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// List all local `dpo_pairs` rows in creation order.
    pub fn list_dpo_pairs(&self) -> Result<Vec<DpoPair>, StoreError> {
        self.writer.read(super::posture::load_dpo_pairs_in)
    }

    /// `create_document`: create a root human-signed content-addressed `Node`.
    pub fn create_document(&self, request: CreateDocumentRequest) -> Result<Node, StoreError> {
        let text = request.text.trim().to_owned();
        if text.is_empty() {
            return Err(StoreError::InvalidInput(
                "text must be a non-empty string".into(),
            ));
        }
        let kind = request.kind.unwrap_or(NodeKind::Block);
        let mut visibility = request.visibility.unwrap_or(Visibility::Staged);
        let (extra_meta_json, candidate_meta_json) = match request.meta {
            None | Some(Value::Null) => (None, r#"{"head_hash":"","heads":[]}"#.to_owned()),
            Some(Value::Object(mut map)) => {
                let extra = serde_json::to_string(&Value::Object(map.clone()))
                    .map_err(|err| StoreError::Internal(err.to_string()))?;
                map.entry("head_hash".to_owned())
                    .or_insert_with(|| Value::String(String::new()));
                map.entry("heads".to_owned())
                    .or_insert_with(|| Value::Array(Vec::new()));
                let merged = serde_json::to_string(&Value::Object(map))
                    .map_err(|err| StoreError::Internal(err.to_string()))?;
                (Some(extra), merged)
            }
            Some(_) => {
                return Err(StoreError::InvalidInput(
                    "meta must be a JSON object".into(),
                ))
            }
        };
        let local_meta_json = match request.local_meta {
            None | Some(Value::Null) => "{}".to_owned(),
            Some(Value::Object(map)) => {
                if map.contains_key("shredded") {
                    return Err(StoreError::InvalidInput(
                        "local_meta key `shredded` must be managed via shred_scratchpad".into(),
                    ));
                }
                if let Some(otr_val) = map.get("off_the_record") {
                    match otr_val.as_bool() {
                        Some(true) => visibility = Visibility::VaultOnly,
                        Some(false) => {}
                        None => {
                            return Err(StoreError::InvalidInput(
                                "local_meta key `off_the_record` must be a boolean".into(),
                            ));
                        }
                    }
                }
                serde_json::to_string(&Value::Object(map))
                    .map_err(|err| StoreError::Internal(err.to_string()))?
            }
            Some(_) => {
                return Err(StoreError::InvalidInput(
                    "local_meta must be a JSON object".into(),
                ))
            }
        };
        self.writer.write_value(move |tx| {
            let (root_pubkey, _) = root_seed(tx)?;
            let mut created_at = now_ms();
            let mut input = NewNode {
                id: String::new(),
                kind,
                author_pubkey: root_pubkey,
                parent_id: None,
                span: None,
                content: text,
                visibility,
                publish_after: None,
                heads: Vec::new(),
                meta_json: extra_meta_json,
                created_at,
            };
            // Guard sub-millisecond identical document creation from primary-key collision.
            loop {
                let candidate_id =
                    signing::compute_node_id(&input, AuthorRole::Human, &candidate_meta_json);
                let exists: Option<String> = tx
                    .query_row(
                        "SELECT id FROM nodes WHERE id = ?1",
                        params![candidate_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if exists.is_none() {
                    break;
                }
                created_at += 1;
                input.created_at = created_at;
            }
            let node_id = insert_node_with_local_meta_in_tx(tx, &input, &local_meta_json)?;
            node_in_tx(tx, &node_id)?
                .ok_or_else(|| StoreError::Internal("created document node vanished".into()))
        })
    }

    /// `save_essay_draft`: atomically upsert ordered live projection blocks, remove deleted blocks,
    /// and optionally shallow-merge `local_meta` onto the document node.
    pub fn save_essay_draft(
        &self,
        request: SaveEssayDraftRequest,
    ) -> Result<SaveEssayDraftOutcome, StoreError> {
        let doc_id = request.doc_id.trim().to_owned();
        if doc_id.is_empty() {
            return Err(StoreError::InvalidInput("doc_id must not be empty".into()));
        }
        let mut seen_ids = BTreeSet::new();
        for block in &request.blocks {
            let bid = block.block_id.trim();
            if bid.is_empty() {
                return Err(StoreError::InvalidInput(
                    "block_id must not be empty".into(),
                ));
            }
            if !seen_ids.insert(bid.to_owned()) {
                return Err(StoreError::InvalidInput(format!(
                    "duplicate block_id `{bid}` in blocks"
                )));
            }
        }
        if let Some(ref patch) = request.local_meta {
            if !patch.is_null() && !patch.is_object() {
                return Err(StoreError::InvalidInput(
                    "local_meta must be a JSON object".into(),
                ));
            }
            if let Some(patch_obj) = patch.as_object() {
                if patch_obj.contains_key("off_the_record") || patch_obj.contains_key("shredded") {
                    return Err(StoreError::InvalidInput(
                        "local_meta keys `off_the_record` and `shredded` must be managed via set_off_the_record or shred_scratchpad"
                            .into(),
                    ));
                }
            }
        }
        let automerge_bytes = match request.automerge_doc_base64.as_deref().map(str::trim) {
            Some(b64) if !b64.is_empty() => Some(decode_base64(b64)?),
            _ => None,
        };
        let joined_text = request
            .blocks
            .iter()
            .map(|b| b.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let head_hash = match request.head_hash.as_deref().map(str::trim) {
            Some(h) if !h.is_empty() => h.to_ascii_lowercase(),
            _ => schema::sha256_hex(joined_text.as_bytes()),
        };

        self.writer.write_value(move |tx| {
            let doc_row: Option<(String, String)> = tx
                .query_row(
                    "SELECT visibility, local_meta_json FROM nodes WHERE id = ?1",
                    params![doc_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((doc_vis, current_local_meta)) = doc_row else {
                return Err(StoreError::PostNotFound(doc_id.clone()));
            };
            if super::privacy::is_shredded_local_meta(&current_local_meta) {
                return Err(StoreError::InvalidInput(
                    "cannot save into a shredded scratchpad".into(),
                ));
            }
            let preserved_automerge: Option<Vec<u8>> =
                if automerge_bytes.is_none() && !request.blocks.is_empty() {
                    tx.query_row(
                        "SELECT automerge_doc FROM live_projections \
                         WHERE doc_id = ?1 AND automerge_doc IS NOT NULL \
                         ORDER BY ordinal ASC, updated_at DESC LIMIT 1",
                        params![doc_id],
                        |row| row.get::<_, Vec<u8>>(0),
                    )
                    .optional()?
                    .filter(|bytes| !bytes.is_empty())
                } else {
                    None
                };
            let effective_automerge = automerge_bytes
                .as_deref()
                .or(preserved_automerge.as_deref());
            let max_prev_updated: i64 = tx.query_row(
                "SELECT COALESCE(MAX(updated_at), 0) FROM live_projections WHERE doc_id = ?1",
                params![doc_id],
                |row| row.get(0),
            )?;
            let updated_at = now_ms().max(max_prev_updated + 1).max(1);

            for (idx, block) in request.blocks.iter().enumerate() {
                let block_id = block.block_id.trim();
                let ordinal = block.ordinal.unwrap_or(idx as i64);
                let kind = block.kind.unwrap_or(ProjectionKind::Paragraph);
                let am_blob = if idx == 0 { effective_automerge } else { None };
                tx.execute(
                    "INSERT INTO live_projections(doc_id, block_id, ordinal, kind, content, \
                                                  head_hash, updated_at, automerge_doc, visibility) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
                     ON CONFLICT(doc_id, block_id) DO UPDATE SET \
                       ordinal = excluded.ordinal, \
                       kind = excluded.kind, \
                       content = excluded.content, \
                       head_hash = excluded.head_hash, \
                       updated_at = excluded.updated_at, \
                       automerge_doc = COALESCE(excluded.automerge_doc, live_projections.automerge_doc), \
                       visibility = excluded.visibility",
                    params![
                        doc_id,
                        block_id,
                        ordinal,
                        kind.as_str(),
                        block.content,
                        head_hash,
                        updated_at,
                        am_blob,
                        doc_vis
                    ],
                )?;
            }

            let mut agent_blocks = read_agent_blocks_from_local_meta(&current_local_meta);
            let prev_agent_blocks = agent_blocks.clone();
            let mut block_moves = read_block_moves_from_local_meta(&current_local_meta);
            let prev_block_moves = block_moves.clone();

            if effective_automerge.is_some() {
                if let Some(first_block) = request.blocks.first() {
                    tx.execute(
                        "UPDATE live_projections SET automerge_doc = NULL \
                         WHERE doc_id = ?1 AND block_id != ?2",
                        params![doc_id, first_block.block_id.trim()],
                    )?;
                }
            }

            if let Some(Value::Object(ref patch_moves)) = request
                .local_meta
                .as_ref()
                .and_then(|v| v.get("block_moves"))
            {
                for (raw_bid, raw_orig) in patch_moves {
                    let bid = raw_bid.trim();
                    let Some(orig) = raw_orig.as_str().map(str::trim) else {
                        continue;
                    };
                    if bid.is_empty() || orig.is_empty() || bid == orig {
                        continue;
                    }
                    let root_orig = prev_block_moves
                        .get(orig)
                        .cloned()
                        .unwrap_or_else(|| orig.to_owned());
                    if root_orig != bid {
                        block_moves.insert(bid.to_owned(), root_orig);
                    }
                }
            }

            if !request.blocks.is_empty() {
                let keep_ids: BTreeSet<String> = request
                    .blocks
                    .iter()
                    .map(|b| b.block_id.trim().to_owned())
                    .collect();
                agent_blocks.retain(|bid| keep_ids.contains(bid));
                block_moves.retain(|bid, _| keep_ids.contains(bid));
                let existing_ids: Vec<String> = {
                    let mut stmt = tx
                        .prepare("SELECT block_id FROM live_projections WHERE doc_id = ?1")?;
                    let rows = stmt.query_map(params![doc_id], |row| row.get(0))?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };
                for existing_id in existing_ids {
                    if !keep_ids.contains(&existing_id) {
                        tx.execute(
                            "DELETE FROM live_projections WHERE doc_id = ?1 AND block_id = ?2",
                            params![doc_id, existing_id],
                        )?;
                    }
                }
            } else {
                agent_blocks.clear();
                block_moves.clear();
                tx.execute(
                    "DELETE FROM live_projections WHERE doc_id = ?1",
                    params![doc_id],
                )?;
            }

            if let Some(Value::Object(ref patch_obj)) = request
                .local_meta
                .as_ref()
                .and_then(|v| v.get("agent_blocks_patch"))
            {
                for (raw_bid, flag) in patch_obj {
                    let bid = raw_bid.trim();
                    if bid.is_empty() {
                        continue;
                    }
                    match flag.as_bool() {
                        Some(true) => {
                            if request.blocks.iter().any(|b| b.block_id.trim() == bid) {
                                agent_blocks.insert(bid.to_owned());
                            }
                        }
                        Some(false) => {
                            agent_blocks.remove(bid);
                        }
                        None => {}
                    }
                }
            }

            let has_local_patch = request.local_meta.as_ref().is_some_and(|p| !p.is_null());
            if has_local_patch
                || agent_blocks != prev_agent_blocks
                || block_moves != prev_block_moves
            {
                let (prov, distills) = super::prompt_essay::update_provenance_on_save_draft(
                    &current_local_meta,
                    request.local_meta.as_ref(),
                    &request.blocks,
                    &agent_blocks,
                );
                let base_meta = if let Some(ref patch) = request.local_meta {
                    if !patch.is_null() {
                        shallow_merge_json_object(&current_local_meta, patch)?
                    } else {
                        current_local_meta.clone()
                    }
                } else {
                    current_local_meta.clone()
                };
                let with_blocks = write_agent_blocks_into_local_meta(&base_meta, &agent_blocks)?;
                let with_prov = super::prompt_essay::write_provenance_and_distills_into_local_meta(
                    &with_blocks,
                    &prov,
                    &distills,
                )?;
                let final_meta = write_block_moves_into_local_meta(&with_prov, &block_moves)?;
                tx.execute(
                    "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                    params![final_meta, doc_id],
                )?;
            }

            let blocks = {
                let mut stmt = tx.prepare(
                    "SELECT doc_id, block_id, ordinal, kind, content, head_hash, updated_at \
                     FROM live_projections WHERE doc_id = ?1 ORDER BY ordinal, block_id",
                )?;
                let rows = stmt.query_map(params![doc_id], |row| {
                    Ok(LiveProjection {
                        doc_id: row.get(0)?,
                        block_id: row.get(1)?,
                        ordinal: row.get(2)?,
                        kind: ProjectionKind::from_stored(&row.get::<_, String>(3)?)
                            .map_err(stored_err)?,
                        content: row.get(4)?,
                        head_hash: row.get(5)?,
                        updated_at: row.get(6)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };

            Ok(SaveEssayDraftOutcome {
                doc_id,
                head_hash,
                updated_at,
                blocks,
            })
        })
    }

    /// `load_essay_automerge`: load the persisted Automerge 3.5.0 CRDT binary (`automerge_doc`)
    /// for an essay's live projection scratchpad so cold-boot editor mounts retain full CRDT DAG history.
    pub fn load_essay_automerge(
        &self,
        request: LoadEssayAutomergeRequest,
    ) -> Result<LoadEssayAutomergeOutcome, StoreError> {
        let doc_id = request.doc_id.trim().to_owned();
        if doc_id.is_empty() {
            return Err(StoreError::InvalidInput("doc_id must not be empty".into()));
        }
        self.writer.read(move |conn| {
            let exists: Option<i64> = conn
                .query_row("SELECT 1 FROM nodes WHERE id = ?1", params![doc_id], |r| {
                    r.get(0)
                })
                .optional()?;
            if exists.is_none() {
                return Err(StoreError::PostNotFound(doc_id));
            }
            let row: Option<(Vec<u8>, String)> = conn
                .query_row(
                    "SELECT automerge_doc, head_hash FROM live_projections \
                     WHERE doc_id = ?1 AND automerge_doc IS NOT NULL \
                     ORDER BY ordinal ASC, updated_at DESC LIMIT 1",
                    params![doc_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (automerge_doc_base64, head_hash) = match row {
                Some((bytes, hh)) if !bytes.is_empty() => (Some(encode_base64(&bytes)), Some(hh)),
                _ => (None, None),
            };
            Ok(LoadEssayAutomergeOutcome {
                doc_id,
                automerge_doc_base64,
                head_hash,
            })
        })
    }

    /// `ingest_trace`: persist a `@stet/trace` `TraceBatch`, run deterministic burst analysis,
    /// compile closed bursts into `kind = 'snapshot'` DAG nodes + per-burst `#meme` subgraphs,
    /// store `v8_bursts`, and return the updated `stet.trace.v1` summary.
    pub fn ingest_trace(&self, params: Value) -> Result<IngestTraceOutcome, StoreError> {
        let explicit_seal = params
            .get("seal_open_burst")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let batch_val = match params.get("batch") {
            Some(inner) if inner.is_object() => inner.clone(),
            _ => params,
        };
        let batch_obj = batch_val
            .as_object()
            .ok_or_else(|| StoreError::InvalidPulse("pulse batch must be a JSON object".into()))?;
        let doc_id = batch_obj
            .get("doc_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| StoreError::InvalidInput("doc_id must be a non-empty string".into()))?
            .to_owned();
        let session_id = match batch_obj.get("session_id") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
            Some(_) => {
                return Err(StoreError::InvalidPulse(
                    "session_id must be a non-empty string".into(),
                ))
            }
            None => "default".to_owned(),
        };
        let close_reason = batch_obj
            .get("close_reason")
            .and_then(Value::as_str)
            .map(str::trim);
        let seal_trailing =
            explicit_seal || !matches!(close_reason, Some("interval" | "threshold"));
        let explicit_batch_seq = match batch_obj.get("batch_seq") {
            Some(v) => {
                let seq = v.as_i64().ok_or_else(|| {
                    StoreError::InvalidPulse("batch_seq must be an integer >= 0".into())
                })?;
                if seq < 0 {
                    return Err(StoreError::InvalidPulse("batch_seq must be >= 0".into()));
                }
                Some(seq)
            }
            None => None,
        };
        let batch_modality = batch_obj
            .get("modality")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let events_val = batch_obj
            .get("events")
            .ok_or_else(|| StoreError::InvalidPulse("events array is required".into()))?;
        let mut events = events_val
            .as_array()
            .ok_or_else(|| StoreError::InvalidPulse("events must be a JSON array".into()))?
            .clone();
        if let Some(ref b_mod) = batch_modality {
            for ev in &mut events {
                if let Some(obj) = ev.as_object_mut() {
                    obj.entry("modality".to_owned())
                        .or_insert_with(|| Value::String(b_mod.clone()));
                }
            }
        }

        let parsed = convert_pulse_events(&doc_id, &events)?;
        let accepted_events = parsed.burst_events.len();
        let mut human_edit_chars_by_block: BTreeMap<String, usize> = BTreeMap::new();
        if !session_id.starts_with("stet_agent") {
            for (ev, em) in parsed.burst_events.iter().zip(parsed.text_meta.iter()) {
                let is_paste = matches!(ev.pulse.as_ref().map(|p| &p.kind), Some(L0Kind::Paste))
                    && !matches!(
                        em.modality.as_deref(),
                        Some("dictation" | "external_file_diff")
                    );
                let is_external_quote = em.modality.as_deref() == Some("quoted_source");
                if !is_paste && !is_external_quote {
                    if let Some(ref e) = ev.edit {
                        let edit_chars = e.inserted.chars().count() + e.deleted.chars().count();
                        if edit_chars > 0 {
                            if let Some(ref bid) = ev.node_id {
                                *human_edit_chars_by_block.entry(bid.clone()).or_insert(0) +=
                                    edit_chars;
                            }
                        }
                    }
                }
            }
        }
        let events_jcs = signing::canonicalize_jcs(&Value::Array(events));
        let batch_hash = schema::sha256_hex(events_jcs.as_bytes());

        self.writer.write_value(move |tx| {
            let doc_local_meta: Option<String> = tx
                .query_row(
                    "SELECT local_meta_json FROM nodes WHERE id = ?1",
                    params![doc_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(current_local_meta) = doc_local_meta else {
                return Err(StoreError::PostNotFound(doc_id.clone()));
            };
            if super::privacy::is_shredded_local_meta(&current_local_meta) {
                return Err(StoreError::InvalidInput(
                    "cannot ingest traces into a shredded scratchpad".into(),
                ));
            }
            if super::privacy::is_off_the_record_local_meta(&current_local_meta) {
                return Ok(IngestTraceOutcome {
                    doc_id,
                    accepted_events: 0,
                    burst_count: 0,
                    trace_summary: TraceSummary {
                        schema: "stet.trace.v1".into(),
                        edit_span_ms: 0,
                        burst_count: 0,
                        revision_count: 0,
                        paste_ratio: 0.0,
                        trace_root_hash: "0".repeat(64),
                    },
                    burst_ids: Vec::new(),
                    minted_burst_ids: Vec::new(),
                    burst_node_ids: Vec::new(),
                    minted_burst_node_ids: Vec::new(),
                    meme_node_ids: Vec::new(),
                });
            }
            if !human_edit_chars_by_block.is_empty() {
                let mut agent_blocks = read_agent_blocks_from_local_meta(&current_local_meta);
                if !agent_blocks.is_empty() {
                    let mut prov = super::prompt_essay::read_agent_provenance_map(&current_local_meta);
                    let mut distills =
                        super::prompt_essay::read_pending_distills_map(&current_local_meta);
                    let before_len = agent_blocks.len();
                    let reclaim_now = now_ms();
                    for (bid, batch_chars) in &human_edit_chars_by_block {
                        if !agent_blocks.contains(bid) {
                            continue;
                        }
                        let block_content: String = tx
                            .query_row(
                                "SELECT content FROM live_projections WHERE doc_id = ?1 AND block_id = ?2",
                                params![doc_id, bid],
                                |row| row.get::<_, String>(0),
                            )
                            .optional()?
                            .unwrap_or_default();
                        let block_len = block_content.chars().count();
                        // Require >= 12 chars of human typing (or >= 25% of a short block) so a
                        // 1-character punctuation tweak never falsely reclaims an AI block as human-traced.
                        let min_reclaim_chars = if block_len > 0 && block_len < 48 {
                            (block_len / 4).max(3)
                        } else {
                            12
                        };
                        if *batch_chars >= min_reclaim_chars {
                            agent_blocks.remove(bid);
                            super::prompt_essay::on_human_reclaim_agent_block_in_tx(
                                tx,
                                &doc_id,
                                bid,
                                &block_content,
                                &mut prov,
                                &mut distills,
                                reclaim_now,
                            )?;
                        }
                    }
                    if agent_blocks.len() != before_len {
                        let with_blocks =
                            write_agent_blocks_into_local_meta(&current_local_meta, &agent_blocks)?;
                        let updated_meta =
                            super::prompt_essay::write_provenance_and_distills_into_local_meta(
                                &with_blocks,
                                &prov,
                                &distills,
                            )?;
                        tx.execute(
                            "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                            params![updated_meta, doc_id],
                        )?;
                    }
                }
            }
            let now = now_ms();
            if accepted_events > 0 {
                let batch_seq = match explicit_batch_seq {
                    Some(seq) => seq,
                    None => tx.query_row(
                        "SELECT COALESCE(MAX(batch_seq), -1) + 1 FROM v8_trace_batches \
                         WHERE session_id = ?1 AND doc_id = ?2",
                        params![session_id, doc_id],
                        |row| row.get(0),
                    )?,
                };
                tx.execute(
                    "INSERT INTO v8_trace_batches(doc_id, session_id, batch_seq, event_count, \
                                                  paste_bytes, typed_bytes, min_hw_ts_us, \
                                                  max_hw_ts_us, batch_hash, events_json, created_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
                     ON CONFLICT(session_id, doc_id, batch_seq) DO NOTHING",
                    params![
                        doc_id,
                        session_id,
                        batch_seq,
                        accepted_events as i64,
                        parsed.paste_bytes,
                        parsed.typed_bytes,
                        parsed.min_hw_ts_us,
                        parsed.max_hw_ts_us,
                        batch_hash,
                        events_jcs,
                        now
                    ],
                )?;
            }

            let compiled = rebuild_bursts_and_trace_in_tx(tx, &doc_id, now, seal_trailing)?;
            let burst_count = compiled.trace_summary.burst_count.max(0) as usize;
            Ok(IngestTraceOutcome {
                doc_id,
                accepted_events,
                burst_count,
                trace_summary: compiled.trace_summary,
                burst_ids: compiled.burst_ids,
                minted_burst_ids: compiled.minted_burst_ids,
                burst_node_ids: compiled.burst_node_ids,
                minted_burst_node_ids: compiled.minted_burst_node_ids,
                meme_node_ids: compiled.meme_node_ids,
            })
        })
    }

    /// Backwards-compatible alias for [`Vault::ingest_trace`].
    pub fn ingest_v8_pulse(&self, params: Value) -> Result<IngestTraceOutcome, StoreError> {
        self.ingest_trace(params)
    }

    /// `cite_external_source`: mint (or reuse) an immutable external source/quote node, link it
    /// to `doc_id` with an epistemic stance arrow (`supports`, `contradicts`, `synthesizes`, or
    /// `stet:quotes`), extract `#meme` hubs, and record `origin = 'quoted'` in `taste_evidence`.
    pub fn cite_external_source(
        &self,
        request: CiteExternalSourceRequest,
    ) -> Result<CiteExternalSourceOutcome, StoreError> {
        let doc_id = request.doc_id.trim().to_owned();
        if doc_id.is_empty() {
            return Err(StoreError::InvalidInput("doc_id must not be empty".into()));
        }
        let quote_text = request.quote_text.trim().to_owned();
        if quote_text.is_empty() {
            return Err(StoreError::InvalidInput(
                "quote_text must not be empty".into(),
            ));
        }
        let source_title = request
            .source_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let source_url = request
            .source_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let author_label = request
            .author_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let block_id_opt = request
            .block_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let stance_norm = request
            .stance
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .unwrap_or_else(|| "stet:quotes".into());
        let arrow_type = match stance_norm.as_str() {
            "supports" => ArrowType::Supports,
            "contradicts" => ArrowType::Contradicts,
            "synthesizes" => ArrowType::Synthesizes,
            "quotes" | "stet:quotes" => ArrowType::Namespaced("stet:quotes".into()),
            other => {
                return Err(StoreError::InvalidInput(format!(
                    "unsupported citation stance `{other}` (expected supports, contradicts, synthesizes, or quotes)"
                )))
            }
        };
        let stance_type_str = arrow_type.as_str().to_owned();

        self.writer.write_value(move |tx| {
            let doc_local_meta: Option<String> = tx
                .query_row(
                    "SELECT local_meta_json FROM nodes WHERE id = ?1",
                    params![doc_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(current_local_meta) = doc_local_meta else {
                return Err(StoreError::PostNotFound(doc_id.clone()));
            };
            if super::privacy::is_shredded_local_meta(&current_local_meta) {
                return Err(StoreError::InvalidInput(
                    "cannot cite external source on a shredded scratchpad".into(),
                ));
            }
            if super::privacy::is_off_the_record_local_meta(&current_local_meta) {
                return Err(StoreError::InvalidInput(
                    "cannot cite external source into permanent graph while Off-the-Record scratch mode is enabled"
                        .into(),
                ));
            }
            let effective: String = tx.query_row(
                "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
                params![doc_id],
                |row| row.get(0),
            )?;
            let visibility = Visibility::from_stored(&effective)?;
            let (root_pubkey, _) = root_seed(tx)?;
            let now = now_ms();

            let ext_meta_obj = json!({
                "external_source": {
                    "quoted": true,
                    "origin": "external_quote",
                    "title": source_title,
                    "url": source_url,
                    "author": author_label,
                }
            });
            let ext_meta_str = signing::canonicalize_jcs(&ext_meta_obj);

            // Reuse existing identical external source node under matching visibility if present.
            let existing_source_id: Option<String> = tx
                .query_row(
                    "SELECT id FROM nodes \
                     WHERE kind = 'block' AND content = ?1 AND visibility = ?2 \
                       AND json_extract(meta_json, '$.external_source.quoted') = 1 \
                     ORDER BY created_at, id LIMIT 1",
                    params![quote_text, visibility.as_str()],
                    |row| row.get(0),
                )
                .optional()?;
            let (source_node_id, reused) = match existing_source_id {
                Some(id) => (id, true),
                None => {
                    let minted = insert_node_with_local_meta_in_tx(
                        tx,
                        &NewNode {
                            id: String::new(),
                            kind: NodeKind::Block,
                            author_pubkey: root_pubkey.clone(),
                            parent_id: None,
                            span: None,
                            content: quote_text.clone(),
                            visibility,
                            publish_after: None,
                            heads: Vec::new(),
                            meta_json: Some(ext_meta_str),
                            created_at: now,
                        },
                        r#"{"external_source":true}"#,
                    )?;
                    (minted, false)
                }
            };
            let source_node = node_in_tx(tx, &source_node_id)?
                .ok_or_else(|| StoreError::PostNotFound(source_node_id.clone()))?;

            let (arrow_id, _) = super::prompt_essay::ensure_canon_or_proposed_arrow_in_tx(
                tx,
                &doc_id,
                &source_node_id,
                ArrowRole::Associative,
                arrow_type,
                &root_pubkey,
                ArrowStatus::Canon,
                Some(format!(
                    "essay `{doc_id}` {} external source",
                    stance_type_str
                )),
                Some(
                    json!({
                        "origin": "external_citation",
                        "block_id": block_id_opt,
                        "source_title": source_title,
                        "source_url": source_url,
                    })
                    .to_string(),
                ),
                true,
                now,
            )?;

            // Extract deterministic #meme concepts from the cited passage and link `source_node -> #meme`.
            // For `vault_only` documents, sign local citation tagging arrows with `root_pubkey`
            // (human-initiated local citation) instead of a bot actor so `+ Cite` never rolls back
            // on `StoreError::VaultOnly`.
            let candidates = extract_burst_concepts(&quote_text, 4);
            let mut meme_node_ids = Vec::new();
            let tag_author_pubkey = if visibility == Visibility::VaultOnly {
                root_pubkey.clone()
            } else {
                ensure_derived_actor_in_tx(tx, AuthorRole::Bot, "stet:ontology")?.pubkey
            };
            for label in candidates {
                let Some(meme_id) =
                    ensure_scoped_meme_in_tx(tx, &label, visibility, &tag_author_pubkey, now)?
                else {
                    continue;
                };
                let _ = super::prompt_essay::ensure_canon_or_proposed_arrow_in_tx(
                    tx,
                    &source_node_id,
                    &meme_id,
                    ArrowRole::Associative,
                    ArrowType::TaggedWith,
                    &tag_author_pubkey,
                    ArrowStatus::Proposed,
                    Some(format!("cited source tagged with #{label}")),
                    Some(r#"{"origin":"external_citation"}"#.to_owned()),
                    false,
                    now,
                )?;
                meme_node_ids.push(meme_id);
            }

            // Record block_id in `quoted_blocks` if provided, and log `origin = 'quoted'` in `taste_evidence`.
            if let Some(ref bid) = block_id_opt {
                let mut quoted_blocks = read_quoted_blocks_from_local_meta(&current_local_meta);
                if quoted_blocks.insert(bid.clone()) {
                    let next_local =
                        write_quoted_blocks_into_local_meta(&current_local_meta, &quoted_blocks)?;
                    tx.execute(
                        "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                        params![next_local, doc_id],
                    )?;
                }
            }
            super::active::ensure_v8_taste_tables(tx)?;
            let ev_id = format!(
                "tev_quote_{}",
                &schema::sha256_hex(format!("{doc_id}:{source_node_id}").as_bytes())[..20]
            );
            let subject = source_title
                .as_deref()
                .or(author_label.as_deref())
                .unwrap_or("external citation");
            let detail = json!({
                "source_node_id": source_node_id,
                "stance": stance_type_str,
                "source_title": source_title,
                "source_url": source_url,
                "author": author_label,
            })
            .to_string();
            tx.execute(
                "INSERT INTO taste_evidence(evidence_id, kind, polarity, scope, scope_ref, subject, \
                                            detail_json, post_id, node_id, tx_id, origin, observed_at) \
                 VALUES (?1, 'diction', 'positive', 'document', ?2, ?3, ?4, ?2, ?5, ?6, 'quoted', ?6) \
                 ON CONFLICT(evidence_id) DO NOTHING",
                params![
                    ev_id,
                    doc_id,
                    subject,
                    detail,
                    block_id_opt.as_deref().unwrap_or("quote"),
                    now
                ],
            )?;

            Ok(CiteExternalSourceOutcome {
                doc_id,
                source_node,
                arrow_id,
                stance_type: stance_type_str,
                meme_node_ids,
                reused,
            })
        })
    }

    /// `burst_graph`: return the compiled L2 burst trajectory DAG, per-burst `#meme` hubs,
    /// settled blocks/glosses, witness survival flags (`canon` vs negative-space `ghost`),
    /// `dpo_pairs`, and any currently unsealed open burst.
    pub fn burst_graph(&self, request: BurstGraphRequest) -> Result<BurstGraphOutcome, StoreError> {
        let doc_filter = request
            .doc_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        self.writer.read(move |conn| {
            const N_COLS: &str = "n.id, n.kind, n.author_pubkey, n.author_role, n.parent_id, \
                n.span_start, n.span_end, n.content, n.visibility, n.publish_after, n.meta_json, \
                n.created_at, n.author_sig, n.local_meta_json";
            const READABLE_PRED: &str = super::retrieval::READABLE_PREDICATE;

            if let Some(ref doc_id) = doc_filter {
                let blocked_sql = format!(
                    "SELECT 1 FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.id = ?1 AND NOT ({READABLE_PRED})"
                );
                let blocked: Option<i64> = conn
                    .query_row(&blocked_sql, params![doc_id], |row| row.get(0))
                    .optional()?;
                if blocked.is_some() {
                    return Ok(BurstGraphOutcome {
                        doc_id: doc_filter,
                        burst_nodes: Vec::new(),
                        meme_nodes: Vec::new(),
                        block_nodes: Vec::new(),
                        prompt_nodes: Vec::new(),
                        meme_prompt_hits: BTreeMap::new(),
                        arrows: Vec::new(),
                        witnesses: Vec::new(),
                        dpo_pairs: Vec::new(),
                        open_burst: None,
                    });
                }
            }

            let burst_nodes: Vec<Node> = if let Some(ref doc_id) = doc_filter {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {N_COLS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.parent_id = ?1 AND n.kind = 'snapshot' \
                       AND json_extract(n.meta_json, '$.snapshot_role') = 'l2_burst' \
                       AND {READABLE_PRED} \
                     ORDER BY CAST(json_extract(n.meta_json, '$.burst.burst_ord') AS INTEGER), n.created_at, n.id"
                ))?;
                let rows = stmt.query_map(params![doc_id], row_to_node)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            } else {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {N_COLS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'snapshot' \
                       AND json_extract(n.meta_json, '$.snapshot_role') = 'l2_burst' \
                       AND {READABLE_PRED} \
                     ORDER BY n.created_at, n.id"
                ))?;
                let rows = stmt.query_map([], row_to_node)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };

            let block_nodes: Vec<Node> = if let Some(ref doc_id) = doc_filter {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {N_COLS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE (n.id = ?1 OR (n.parent_id = ?1 AND n.kind IN ('block', 'trace_gloss'))) \
                       AND {READABLE_PRED} \
                     ORDER BY n.created_at, n.id"
                ))?;
                let rows = stmt.query_map(params![doc_id], row_to_node)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            } else {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {N_COLS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind IN ('block', 'trace_gloss', 'motif') \
                       AND {READABLE_PRED} \
                     ORDER BY n.created_at, n.id LIMIT 200"
                ))?;
                let rows = stmt.query_map([], row_to_node)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };

            let mut focal_ids: BTreeSet<String> = BTreeSet::new();
            for n in &burst_nodes {
                focal_ids.insert(n.id.clone());
            }
            for n in &block_nodes {
                focal_ids.insert(n.id.clone());
            }
            let raw_prompt_nodes = super::prompt_essay::load_engaged_prompt_nodes_in(
                conn,
                doc_filter.as_deref(),
                &focal_ids,
            )?;
            let mut prompt_nodes = Vec::with_capacity(raw_prompt_nodes.len());
            for pn in raw_prompt_nodes {
                let readable: Option<i64> = conn
                    .query_row(
                        &format!(
                            "SELECT 1 FROM nodes n \
                             JOIN node_effective_visibility ev ON ev.node_id = n.id \
                             WHERE n.id = ?1 AND {READABLE_PRED}"
                        ),
                        params![pn.id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if readable.is_some() {
                    prompt_nodes.push(pn);
                }
            }
            let prompt_id_set: BTreeSet<String> =
                prompt_nodes.iter().map(|n| n.id.clone()).collect();
            for n in &prompt_nodes {
                focal_ids.insert(n.id.clone());
            }

            let all_arrows: Vec<Arrow> = {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {ARROW_COLUMNS} FROM arrows \
                     WHERE status <> 'pruned' ORDER BY created_at, id"
                ))?;
                let rows = stmt.query_map([], row_to_arrow)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };

            let mut arrows: Vec<Arrow> = all_arrows
                .iter()
                .filter(|a| focal_ids.contains(&a.source_id) || focal_ids.contains(&a.target_id))
                .cloned()
                .collect();

            let mut connected_ids: BTreeSet<String> = BTreeSet::new();
            for a in &arrows {
                if !focal_ids.contains(&a.source_id) {
                    connected_ids.insert(a.source_id.clone());
                }
                if !focal_ids.contains(&a.target_id) {
                    connected_ids.insert(a.target_id.clone());
                }
            }

            let mut meme_nodes = Vec::new();
            let mut hidden_connected: BTreeSet<String> = BTreeSet::new();
            for cid in &connected_ids {
                if let Some(node) = conn
                    .query_row(
                        &format!(
                            "SELECT {N_COLS} FROM nodes n \
                             JOIN node_effective_visibility ev ON ev.node_id = n.id \
                             WHERE n.id = ?1 AND {READABLE_PRED}"
                        ),
                        params![cid],
                        row_to_node,
                    )
                    .optional()?
                {
                    meme_nodes.push(node);
                } else if !super::endpoint_is_non_vault_only_in(conn, cid, true)? {
                    hidden_connected.insert(cid.clone());
                }
            }

            if !hidden_connected.is_empty() {
                arrows.retain(|a| {
                    !hidden_connected.contains(&a.source_id)
                        && !hidden_connected.contains(&a.target_id)
                });
            }

            // Include `#meme -> #meme` semantic/supersession arrows between memes in scope,
            // plus 1-hop readable `#meme` endpoints connected via `supersedes` so ghost/deleted
            // versions replaced by a kept meme always ride along into the graph.
            let mut meme_id_set: BTreeSet<String> = meme_nodes
                .iter()
                .filter(|n| n.kind == NodeKind::Meme)
                .map(|n| n.id.clone())
                .collect();
            let mut loaded_node_ids: BTreeSet<String> =
                meme_nodes.iter().map(|n| n.id.clone()).collect();
            let mut extra_meme_ids: BTreeSet<String> = BTreeSet::new();
            for a in &all_arrows {
                if a.valid_until.is_some() || a.arrow_type != ArrowType::Supersedes {
                    continue;
                }
                let src_in = meme_id_set.contains(&a.source_id);
                let dst_in = meme_id_set.contains(&a.target_id);
                if src_in && !dst_in && !loaded_node_ids.contains(&a.target_id) {
                    extra_meme_ids.insert(a.target_id.clone());
                } else if dst_in && !src_in && !loaded_node_ids.contains(&a.source_id) {
                    extra_meme_ids.insert(a.source_id.clone());
                }
            }
            for mid in extra_meme_ids {
                if let Some(node) = conn
                    .query_row(
                        &format!(
                            "SELECT {N_COLS} FROM nodes n \
                             JOIN node_effective_visibility ev ON ev.node_id = n.id \
                             WHERE n.id = ?1 AND n.kind = 'meme' AND {READABLE_PRED}"
                        ),
                        params![mid],
                        row_to_node,
                    )
                    .optional()?
                {
                    meme_id_set.insert(node.id.clone());
                    loaded_node_ids.insert(node.id.clone());
                    meme_nodes.push(node);
                }
            }

            let mut seen_arrow_ids: BTreeSet<String> =
                arrows.iter().map(|a| a.id.clone()).collect();
            for a in &all_arrows {
                if a.valid_until.is_some() || seen_arrow_ids.contains(&a.id) {
                    continue;
                }
                if meme_id_set.contains(&a.source_id) && meme_id_set.contains(&a.target_id) {
                    seen_arrow_ids.insert(a.id.clone());
                    arrows.push(a.clone());
                }
            }

            let mut meme_prompt_hits: BTreeMap<String, usize> = BTreeMap::new();
            for a in &arrows {
                if a.arrow_type == ArrowType::TaggedWith && prompt_id_set.contains(&a.source_id) {
                    *meme_prompt_hits.entry(a.target_id.clone()).or_default() += 1;
                }
            }

            let witnesses: Vec<ArrowWitness> = {
                let mut stmt = conn.prepare(
                    "SELECT content_node_id, arrow_id, survived, session_day, created_at \
                     FROM arrow_witnesses ORDER BY created_at, content_node_id, arrow_id",
                )?;
                let rows = stmt.query_map([], |row| {
                    Ok(ArrowWitness {
                        content_node_id: row.get(0)?,
                        arrow_id: row.get(1)?,
                        survived: row.get::<_, i64>(2)? != 0,
                        session_day: row.get(3)?,
                        created_at: row.get(4)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
                    .into_iter()
                    .filter(|w| focal_ids.contains(&w.content_node_id))
                    .collect()
            };

            let dpo_pairs: Vec<DpoPair> = {
                let all_dpo = super::posture::load_dpo_pairs_in(conn)?;
                if doc_filter.is_some() {
                    all_dpo
                        .into_iter()
                        .filter(|p| focal_ids.contains(&p.meme_or_node_id))
                        .collect()
                } else {
                    let mut filtered = Vec::with_capacity(all_dpo.len());
                    let dpo_blocked_sql = format!(
                        "SELECT 1 FROM nodes n \
                         JOIN node_effective_visibility ev ON ev.node_id = n.id \
                         WHERE n.id = ?1 AND NOT ({READABLE_PRED})"
                    );
                    for p in all_dpo {
                        let blocked: Option<i64> = conn
                            .query_row(&dpo_blocked_sql, params![p.meme_or_node_id], |row| {
                                row.get(0)
                            })
                            .optional()?;
                        if blocked.is_none() {
                            filtered.push(p);
                        }
                    }
                    filtered
                }
            };

            let open_burst: Option<Value> = if let Some(ref doc_id) = doc_filter {
                let total_bursts: i64 = conn.query_row(
                    "SELECT count(*) FROM v8_bursts WHERE doc_id = ?1",
                    params![doc_id],
                    |row| row.get(0),
                )?;
                if (total_bursts as usize) > burst_nodes.len() {
                    conn.query_row(
                        "SELECT snapshot_json FROM v8_bursts WHERE doc_id = ?1 \
                         ORDER BY burst_id DESC LIMIT 1",
                        params![doc_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                } else {
                    None
                }
            } else {
                None
            };

            Ok(BurstGraphOutcome {
                doc_id: doc_filter,
                burst_nodes,
                meme_nodes,
                block_nodes,
                prompt_nodes,
                meme_prompt_hits,
                arrows,
                witnesses,
                dpo_pairs,
                open_burst,
            })
        })
    }

    /// `settle_edition`: non-destructive Essay Palette checkpoint that mints/reuses signed
    /// content-addressed `block` nodes, emits `associative.supersedes` arrows for edited blocks,
    /// mints one `snapshot` node, and leaves `live_projections` intact.
    pub fn settle_edition(
        &self,
        request: SettleEditionRequest,
    ) -> Result<SettleEditionOutcome, StoreError> {
        let doc_id = request.doc_id.trim().to_owned();
        if doc_id.is_empty() {
            return Err(StoreError::InvalidInput("doc_id must not be empty".into()));
        }
        let explicit_trace = match request.trace {
            None | Some(Value::Null) => None,
            Some(Value::Object(mut map)) => {
                map.entry("schema".to_owned())
                    .or_insert_with(|| Value::String("stet.trace.v1".to_owned()));
                Some(Value::Object(map))
            }
            Some(_) => {
                return Err(StoreError::InvalidInput(
                    "trace must be a JSON object when provided".into(),
                ))
            }
        };

        self.writer.write_value(move |tx| {
            let doc_local_meta: Option<String> = tx
                .query_row(
                    "SELECT local_meta_json FROM nodes WHERE id = ?1",
                    params![doc_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(doc_local_meta) = doc_local_meta else {
                return Err(StoreError::PostNotFound(doc_id.clone()));
            };
            if super::privacy::is_shredded_local_meta(&doc_local_meta) {
                return Err(StoreError::InvalidInput(
                    "cannot commit an edition of a shredded scratchpad".into(),
                ));
            }
            if super::privacy::is_off_the_record_local_meta(&doc_local_meta) {
                return Err(StoreError::InvalidInput(
                    "cannot commit an edition while Off-the-Record scratch mode is enabled; disable Off-the-Record first"
                        .into(),
                ));
            }
            let agent_blocks = read_agent_blocks_from_local_meta(&doc_local_meta);
            let block_moves = read_block_moves_from_local_meta(&doc_local_meta);
            let quoted_blocks = read_quoted_blocks_from_local_meta(&doc_local_meta);
            let agent_provenance = super::prompt_essay::read_agent_provenance_map(&doc_local_meta);
            let mut pending_distills =
                super::prompt_essay::read_pending_distills_map(&doc_local_meta);
            let had_pending_distills = !pending_distills.is_empty();

            let effective: String = tx.query_row(
                "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
                params![doc_id],
                |row| row.get(0),
            )?;
            let visibility = Visibility::from_stored(&effective)?;

            let live_blocks: Vec<LiveProjection> = {
                let mut stmt = tx.prepare(
                    "SELECT doc_id, block_id, ordinal, kind, content, head_hash, updated_at \
                     FROM live_projections WHERE doc_id = ?1 ORDER BY ordinal, block_id",
                )?;
                let rows = stmt.query_map(params![doc_id], |row| {
                    Ok(LiveProjection {
                        doc_id: row.get(0)?,
                        block_id: row.get(1)?,
                        ordinal: row.get(2)?,
                        kind: ProjectionKind::from_stored(&row.get::<_, String>(3)?)
                            .map_err(stored_err)?,
                        content: row.get(4)?,
                        head_hash: row.get(5)?,
                        updated_at: row.get(6)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            if live_blocks.is_empty() {
                return Err(StoreError::InvalidInput(format!(
                    "document `{doc_id}` has no live blocks to settle"
                )));
            }

            // Determine next edition and locate latest prior edition's settled block nodes.
            let prior_snapshots: Vec<Node> = {
                let mut stmt = tx.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes \
                     WHERE parent_id = ?1 AND kind = 'snapshot' ORDER BY created_at, id"
                ))?;
                let rows = stmt.query_map(params![doc_id], row_to_node)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut max_edition: i64 = 0;
            let mut latest_snapshot: Option<Node> = None;
            for snap in prior_snapshots {
                if let Ok(Value::Object(meta)) = serde_json::from_str::<Value>(&snap.meta_json) {
                    if let Some(ed) = meta.get("edition").and_then(Value::as_i64) {
                        if ed >= max_edition {
                            max_edition = ed;
                            latest_snapshot = Some(snap);
                        }
                    }
                }
            }
            let edition = max_edition + 1;

            let mut prior_blocks: BTreeMap<String, Node> = BTreeMap::new();
            if let Some(ref snap) = latest_snapshot {
                if let Ok(Value::Object(meta)) = serde_json::from_str::<Value>(&snap.meta_json) {
                    let block_ids = meta
                        .get("block_ids")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let block_node_ids = meta
                        .get("block_node_ids")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    for (bid_val, nid_val) in block_ids.iter().zip(block_node_ids.iter()) {
                        if let (Some(bid), Some(nid)) = (bid_val.as_str(), nid_val.as_str()) {
                            if let Some(prev_node) = node_in_tx(tx, nid)? {
                                prior_blocks.insert(bid.to_owned(), prev_node);
                            }
                        }
                    }
                }
            }
            if prior_blocks.is_empty() {
                // Fallback to any prior settled block nodes under `doc_id`.
                let mut stmt = tx.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes \
                     WHERE parent_id = ?1 AND kind = 'block' ORDER BY created_at, id"
                ))?;
                let rows = stmt.query_map(params![doc_id], row_to_node)?;
                for row in rows {
                    let prev_node = row?;
                    if let Ok(Value::Object(meta)) =
                        serde_json::from_str::<Value>(&prev_node.meta_json)
                    {
                        if let Some(bid) = meta
                            .get("settled_from")
                            .and_then(|sf| sf.get("block_id"))
                            .and_then(Value::as_str)
                        {
                            prior_blocks.insert(bid.to_owned(), prev_node);
                        }
                    }
                }
            }

            let any_human_live_block = live_blocks
                .iter()
                .any(|b| !agent_blocks.contains(&b.block_id));
            let raw_trace = match explicit_trace {
                Some(val) => Some(val),
                None => compute_existing_doc_trace_in_tx(tx, &doc_id)?,
            };
            let trace = if any_human_live_block {
                raw_trace
            } else {
                None
            };

            let max_prior_ts: i64 = tx.query_row(
                "SELECT COALESCE(MAX(created_at), 0) FROM ( \
                   SELECT created_at FROM nodes WHERE id = ?1 OR parent_id = ?1 \
                   UNION ALL \
                   SELECT valid_from AS created_at FROM arrows WHERE source_id = ?1 \
                 )",
                params![doc_id],
                |row| row.get(0),
            )?;
            let now = now_ms().max(max_prior_ts + 1);
            let (root_pubkey, _) = root_seed(tx)?;
            let mut ai_actor_pubkey: Option<String> = None;

            let mut minted_blocks = Vec::new();
            let mut reused_block_ids = Vec::new();
            let mut superseded_arrow_ids = Vec::new();
            let mut edition_block_ids = Vec::with_capacity(live_blocks.len());
            let mut edition_block_node_ids = Vec::with_capacity(live_blocks.len());

            let live_block_id_set: BTreeSet<String> =
                live_blocks.iter().map(|b| b.block_id.clone()).collect();
            let mut claimed_prior_origins: BTreeSet<String> = BTreeSet::new();

            for live in &live_blocks {
                edition_block_ids.push(live.block_id.clone());
                let moved_origin = block_moves
                    .get(&live.block_id)
                    .filter(|orig| {
                        !live_block_id_set.contains(*orig) && !claimed_prior_origins.contains(*orig)
                    })
                    .cloned();
                let matched_prior = if let Some(direct) = prior_blocks.get(&live.block_id) {
                    Some(direct)
                } else if let Some(ref orig_id) = moved_origin {
                    let found = prior_blocks.get(orig_id);
                    if found.is_some() {
                        claimed_prior_origins.insert(orig_id.clone());
                    }
                    found
                } else {
                    None
                };

                if let Some(prior_node) = matched_prior {
                    if prior_node.content == live.content {
                        reused_block_ids.push(prior_node.id.clone());
                        edition_block_node_ids.push(prior_node.id.clone());
                        continue;
                    }
                }

                let heads: Vec<String> = live
                    .head_hash
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .map(str::trim)
                    .filter(|h| !h.is_empty())
                    .map(str::to_owned)
                    .collect();
                let canonical = canonical_heads(&heads);
                let is_agent_block = agent_blocks.contains(&live.block_id);
                let is_quoted_block =
                    quoted_blocks.contains(&live.block_id) || is_markdown_blockquote(&live.content);
                let block_prov = agent_provenance.get(&live.block_id);
                let mut settled_from = json!({
                    "doc_id": doc_id,
                    "block_id": live.block_id,
                    "edition": edition,
                    "kind": live.kind.as_str(),
                    "ordinal": live.ordinal,
                    "projection_updated_at": live.updated_at,
                    "projection_head_hash": live.head_hash,
                });
                if is_quoted_block {
                    if let Value::Object(ref mut sf_map) = settled_from {
                        sf_map.insert("quoted".into(), Value::Bool(true));
                    }
                }
                if let Some(ref orig_id) = moved_origin {
                    if let Value::Object(ref mut sf_map) = settled_from {
                        sf_map.insert("moved_from_block_id".into(), Value::String(orig_id.clone()));
                    }
                }
                if is_agent_block {
                    if let Value::Object(ref mut sf_map) = settled_from {
                        sf_map.insert("origin".into(), Value::String("agent".into()));
                        if let Some(m) = block_prov.and_then(|p| p.model.as_deref()) {
                            sf_map.insert("model".into(), Value::String(m.to_owned()));
                        }
                        if let Some(tid) = block_prov.and_then(|p| p.source_turn_id.as_deref()) {
                            sf_map.insert("source_turn_id".into(), Value::String(tid.to_owned()));
                        }
                    }
                }
                let mut meta_map = Map::new();
                meta_map.insert("settled_from".into(), settled_from);
                if !is_agent_block && !is_quoted_block {
                    if let Some(ref trace_val) = trace {
                        meta_map.insert("trace".into(), trace_val.clone());
                    }
                }
                let meta_str = serde_json::to_string(&Value::Object(meta_map))
                    .map_err(|err| StoreError::Internal(err.to_string()))?;

                let block_author_pubkey = if is_agent_block {
                    if let Some(model_id) = block_prov.and_then(|p| p.model.as_deref()) {
                        ensure_derived_actor_in_tx(
                            tx,
                            AuthorRole::HumanAcceptedAi,
                            &format!("stet:composition:{model_id}"),
                        )?
                        .pubkey
                    } else if let Some(ref pk) = ai_actor_pubkey {
                        pk.clone()
                    } else {
                        let actor = ensure_derived_actor_in_tx(
                            tx,
                            AuthorRole::HumanAcceptedAi,
                            "stet:composition",
                        )?;
                        ai_actor_pubkey = Some(actor.pubkey.clone());
                        actor.pubkey
                    }
                } else {
                    root_pubkey.clone()
                };

                let block_node_id = insert_node_with_local_meta_in_tx(
                    tx,
                    &NewNode {
                        id: String::new(),
                        kind: NodeKind::Block,
                        author_pubkey: block_author_pubkey,
                        parent_id: Some(doc_id.clone()),
                        span: None,
                        content: live.content.clone(),
                        visibility,
                        publish_after: None,
                        heads: canonical.heads.clone(),
                        meta_json: Some(meta_str),
                        created_at: now,
                    },
                    "{}",
                )?;

                let contains_arrow_id = insert_arrow_returning_id_in_tx(
                    tx,
                    &NewArrow {
                        id: String::new(),
                        source_id: doc_id.clone(),
                        target_id: block_node_id.clone(),
                        role: ArrowRole::Structural,
                        arrow_type: ArrowType::Contains,
                        author_pubkey: root_pubkey.clone(),
                        status: ArrowStatus::Canon,
                        rationale: Some(format!(
                            "edition {edition} settled from live block `{}`",
                            live.block_id
                        )),
                        meta_json: Some(
                            json!({
                                "edition": edition,
                                "block_id": live.block_id,
                                "ordinal": live.ordinal,
                            })
                            .to_string(),
                        ),
                        valid_from: now,
                        valid_until: None,
                        created_at: now,
                    },
                )?;
                insert_root_attestation_in_tx(
                    tx,
                    &contains_arrow_id,
                    AttestationStanding::Canon,
                    None,
                    now,
                )?;
                upsert_witness_if_source_node_in_tx(tx, &doc_id, &contains_arrow_id, true, now)?;

                // Link settled block back to its L2 burst `snapshot` nodes via `compilation.compiles_from`
                // (`role = 'compilation'` does not alter `node_effective_visibility` of public blocks).
                let block_burst_ids: Vec<String> = {
                    let origin_param = moved_origin.as_deref().unwrap_or(&live.block_id);
                    let mut bstmt = tx.prepare(
                        "SELECT id FROM nodes \
                         WHERE parent_id = ?1 AND kind = 'snapshot' \
                           AND json_extract(meta_json, '$.snapshot_role') = 'l2_burst' \
                           AND (json_extract(meta_json, '$.burst.block_id') = ?2 \
                                OR json_extract(meta_json, '$.burst.block_id') = ?3) \
                         ORDER BY CAST(json_extract(meta_json, '$.burst.burst_ord') AS INTEGER), created_at, id",
                    )?;
                    let rows = bstmt.query_map(
                        params![doc_id, live.block_id, origin_param],
                        |row| row.get(0),
                    )?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };
                for burst_nid in block_burst_ids {
                    let cf_id = insert_arrow_returning_id_in_tx(
                        tx,
                        &NewArrow {
                            id: String::new(),
                            source_id: block_node_id.clone(),
                            target_id: burst_nid,
                            role: ArrowRole::Compilation,
                            arrow_type: ArrowType::CompilesFrom,
                            author_pubkey: root_pubkey.clone(),
                            status: ArrowStatus::Canon,
                            rationale: Some(format!(
                                "edition {edition} block `{}` compiled from L2 burst",
                                live.block_id
                            )),
                            meta_json: Some(
                                json!({
                                    "edition": edition,
                                    "block_id": live.block_id,
                                })
                                .to_string(),
                            ),
                            valid_from: now,
                            valid_until: None,
                            created_at: now,
                        },
                    )?;
                    upsert_witness_if_source_node_in_tx(tx, &block_node_id, &cf_id, true, now)?;
                }

                // Wire prompt/turn lineage onto the settled block (`WP-A`):
                // - Agent-authored block -> `compilation.compiles_from` -> `source_turn_id`
                // - Human-synthesized block -> `compilation.distills` -> `pending_distills[block_id]`
                if is_agent_block {
                    if let Some(turn_id) = block_prov.and_then(|p| p.source_turn_id.as_deref()) {
                        if node_in_tx(tx, turn_id)?.is_some() {
                            let _ = super::prompt_essay::ensure_canon_or_proposed_arrow_in_tx(
                                tx,
                                &block_node_id,
                                turn_id,
                                ArrowRole::Compilation,
                                ArrowType::CompilesFrom,
                                &root_pubkey,
                                ArrowStatus::Canon,
                                Some(format!(
                                    "edition {edition} agent block `{}` compiled from assistant turn",
                                    live.block_id
                                )),
                                Some(
                                    json!({
                                        "edition": edition,
                                        "block_id": live.block_id,
                                        "origin": "stet_composition",
                                    })
                                    .to_string(),
                                ),
                                true,
                                now,
                            )?;
                        }
                    }
                } else if let Some(turn_ids) = pending_distills.remove(&live.block_id) {
                    for turn_id in turn_ids {
                        if node_in_tx(tx, &turn_id)?.is_some() {
                            let _ = super::prompt_essay::ensure_canon_or_proposed_arrow_in_tx(
                                tx,
                                &block_node_id,
                                &turn_id,
                                ArrowRole::Compilation,
                                ArrowType::Distills,
                                &root_pubkey,
                                ArrowStatus::Canon,
                                Some(format!(
                                    "edition {edition} human block `{}` distilled from sparred turn",
                                    live.block_id
                                )),
                                Some(
                                    json!({
                                        "edition": edition,
                                        "block_id": live.block_id,
                                    })
                                    .to_string(),
                                ),
                                true,
                                now,
                            )?;
                        }
                    }
                }

                if let Some(prior_node) = matched_prior {
                    let max_prior_arrow_vf: i64 = tx.query_row(
                        "SELECT COALESCE(MAX(valid_from), 0) FROM arrows WHERE source_id = ?1",
                        params![prior_node.id],
                        |row| row.get(0),
                    )?;
                    let supersedes_vf = now.max(max_prior_arrow_vf + 1);
                    let sup_arrow_id = insert_arrow_returning_id_in_tx(
                        tx,
                        &NewArrow {
                            id: String::new(),
                            source_id: block_node_id.clone(),
                            target_id: prior_node.id.clone(),
                            role: ArrowRole::Associative,
                            arrow_type: ArrowType::Supersedes,
                            author_pubkey: root_pubkey.clone(),
                            status: ArrowStatus::Canon,
                            rationale: Some(format!(
                                "edition {edition} supersedes prior block `{}`",
                                live.block_id
                            )),
                            meta_json: Some(
                                json!({
                                    "edition": edition,
                                    "block_id": live.block_id,
                                })
                                .to_string(),
                            ),
                            valid_from: supersedes_vf,
                            valid_until: None,
                            created_at: supersedes_vf,
                        },
                    )?;
                    insert_root_attestation_in_tx(
                        tx,
                        &sup_arrow_id,
                        AttestationStanding::Canon,
                        None,
                        supersedes_vf,
                    )?;
                    upsert_witness_if_source_node_in_tx(
                        tx,
                        &block_node_id,
                        &sup_arrow_id,
                        true,
                        supersedes_vf,
                    )?;
                    superseded_arrow_ids.push(sup_arrow_id);
                }

                edition_block_node_ids.push(block_node_id.clone());
                minted_blocks.push(SettledBlock {
                    block_id: live.block_id.clone(),
                    node_id: block_node_id,
                    arrow_id: contains_arrow_id,
                    projection_head_hash: live.head_hash.clone(),
                    head_hash: canonical.head_hash,
                    heads: canonical.heads,
                });
            }

            let snapshot_content = live_blocks
                .iter()
                .map(|b| b.content.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            let mut snap_meta = Map::new();
            snap_meta.insert("edition".into(), json!(edition));
            snap_meta.insert("doc_id".into(), json!(doc_id));
            snap_meta.insert("block_node_ids".into(), json!(edition_block_node_ids));
            snap_meta.insert("block_ids".into(), json!(edition_block_ids));
            if let Some(ref trace_val) = trace {
                snap_meta.insert("trace".into(), trace_val.clone());
            }
            let snap_meta_str = serde_json::to_string(&Value::Object(snap_meta))
                .map_err(|err| StoreError::Internal(err.to_string()))?;

            let snapshot_id = insert_node_with_local_meta_in_tx(
                tx,
                &NewNode {
                    id: String::new(),
                    kind: NodeKind::Snapshot,
                    author_pubkey: root_pubkey.clone(),
                    parent_id: Some(doc_id.clone()),
                    span: None,
                    content: snapshot_content,
                    visibility,
                    publish_after: None,
                    heads: Vec::new(),
                    meta_json: Some(snap_meta_str),
                    created_at: now,
                },
                "{}",
            )?;

            for (idx, block_node_id) in edition_block_node_ids.iter().enumerate() {
                let snap_contains_id = insert_arrow_returning_id_in_tx(
                    tx,
                    &NewArrow {
                        id: String::new(),
                        source_id: snapshot_id.clone(),
                        target_id: block_node_id.clone(),
                        role: ArrowRole::Structural,
                        arrow_type: ArrowType::Contains,
                        author_pubkey: root_pubkey.clone(),
                        status: ArrowStatus::Canon,
                        rationale: Some(format!("edition {edition} snapshot block {idx}")),
                        meta_json: Some(
                            json!({
                                "ordinal": idx,
                                "edition": edition,
                                "block_id": edition_block_ids[idx],
                            })
                            .to_string(),
                        ),
                        valid_from: now,
                        valid_until: None,
                        created_at: now,
                    },
                )?;
                insert_root_attestation_in_tx(
                    tx,
                    &snap_contains_id,
                    AttestationStanding::Canon,
                    None,
                    now,
                )?;
                upsert_witness_if_source_node_in_tx(
                    tx,
                    &snapshot_id,
                    &snap_contains_id,
                    true,
                    now,
                )?;
            }

            let _ = promote_recurring_motifs_in_tx(tx, now)?;

            if had_pending_distills {
                let refreshed_local_meta: String = tx.query_row(
                    "SELECT local_meta_json FROM nodes WHERE id = ?1",
                    params![doc_id],
                    |row| row.get(0),
                )?;
                let cleaned_meta =
                    super::prompt_essay::write_provenance_and_distills_into_local_meta(
                        &refreshed_local_meta,
                        &agent_provenance,
                        &pending_distills,
                    )?;
                tx.execute(
                    "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                    params![cleaned_meta, doc_id],
                )?;
            }

            Ok(SettleEditionOutcome {
                doc_id,
                edition,
                snapshot_id,
                minted_blocks,
                reused_block_ids,
                superseded_arrow_ids,
                trace,
            })
        })
    }

    /// `set_visibility`: update a node's own visibility (plus its live scratchpad and any settled
    /// edition children that shared the document's previous visibility) and return the updated `Node`.
    pub fn set_visibility(
        &self,
        node_id: &str,
        visibility: Visibility,
    ) -> Result<Node, StoreError> {
        let node_id = node_id.trim().to_owned();
        if node_id.is_empty() {
            return Err(StoreError::InvalidInput("node_id must not be empty".into()));
        }
        self.writer.write_value(move |tx| {
            let row: Option<(String, String, Option<String>)> = tx
                .query_row(
                    "SELECT visibility, local_meta_json, parent_id FROM nodes WHERE id = ?1",
                    params![node_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            let Some((old_vis, local_meta_json, parent_id)) = row else {
                return Err(StoreError::PostNotFound(node_id.clone()));
            };
            if super::privacy::is_shredded_local_meta(&local_meta_json) {
                return Err(StoreError::InvalidInput(
                    "cannot modify visibility of a shredded scratchpad".into(),
                ));
            }
            if super::privacy::is_off_the_record_local_meta(&local_meta_json)
                && visibility != Visibility::VaultOnly
            {
                return Err(StoreError::InvalidInput(
                    "cannot widen visibility while Off-the-Record scratch mode is enabled".into(),
                ));
            }
            if visibility == Visibility::VaultOnly {
                tx.execute(
                    "UPDATE nodes SET visibility = ?1, publish_after = NULL WHERE id = ?2",
                    params![visibility.as_str(), node_id],
                )?;
                if parent_id.is_some() {
                    let next_local = shallow_merge_json_object(
                        &local_meta_json,
                        &json!({"explicit_vault_only": true}),
                    )?;
                    tx.execute(
                        "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                        params![next_local, node_id],
                    )?;
                }
            } else {
                tx.execute(
                    "UPDATE nodes SET visibility = ?1 WHERE id = ?2",
                    params![visibility.as_str(), node_id],
                )?;
                let had_explicit_vault_only = serde_json::from_str::<Value>(&local_meta_json)
                    .ok()
                    .and_then(|v| v.get("explicit_vault_only").and_then(Value::as_bool))
                    .unwrap_or(false);
                if had_explicit_vault_only {
                    let next_local = shallow_merge_json_object(
                        &local_meta_json,
                        &json!({"explicit_vault_only": false}),
                    )?;
                    tx.execute(
                        "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                        params![next_local, node_id],
                    )?;
                }
            }
            // Propagate visibility change to settled edition children (`block` / `snapshot`) and
            // Markdown-ingested child blocks that inherited the document's previous visibility so
            // `node_effective_visibility` over bidirectional `structural.contains` links reflects
            // the document's new standing, without ever declassifying an explicitly `vault_only`
            // or `off_the_record` child.
            let child_ids: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT id FROM nodes \
                     WHERE parent_id = ?1 AND visibility = ?2 \
                       AND COALESCE(json_extract(local_meta_json, '$.explicit_vault_only'), 0) = 0 \
                       AND COALESCE(json_extract(local_meta_json, '$.off_the_record'), 0) = 0 \
                       AND COALESCE(json_extract(local_meta_json, '$.shredded'), 0) = 0 \
                       AND (json_extract(meta_json, '$.settled_from.doc_id') = ?1 \
                            OR json_extract(meta_json, '$.doc_id') = ?1 \
                            OR EXISTS ( \
                                SELECT 1 FROM arrows a \
                                WHERE a.source_id = ?1 AND a.target_id = nodes.id \
                                  AND a.role = 'structural' AND a.type = 'contains' \
                                  AND a.status = 'canon' \
                            ))",
                )?;
                let rows = stmt.query_map(params![node_id, old_vis], |row| row.get(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for cid in &child_ids {
                if visibility == Visibility::VaultOnly {
                    tx.execute(
                        "UPDATE nodes SET visibility = ?1, publish_after = NULL WHERE id = ?2",
                        params![visibility.as_str(), cid],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE nodes SET visibility = ?1 WHERE id = ?2",
                        params![visibility.as_str(), cid],
                    )?;
                }
            }
            let new_rank = schema::visibility_rank(visibility.as_str());
            let old_rank = schema::visibility_rank(&old_vis);
            if new_rank > old_rank {
                schema::propagate_effective_visibility_upward_in_tx(tx, &node_id, new_rank)?;
            } else {
                schema::recompute_all_effective_visibility_in_tx(tx)?;
            }
            if visibility == Visibility::VaultOnly {
                super::memome::silence_crawler_findings_for_private_anchors_in_tx(tx)?;
            }
            tx.execute(
                "UPDATE live_projections SET visibility = ?1 WHERE doc_id = ?2",
                params![visibility.as_str(), node_id],
            )?;
            node_in_tx(tx, &node_id)?
                .ok_or_else(|| StoreError::Internal("updated node vanished".into()))
        })
    }

    /// `update_local_meta`: shallow-merge `patch` into `nodes.local_meta_json` without touching
    /// signed `meta_json` or breaking `author_sig`.
    pub fn update_local_meta(&self, node_id: &str, patch: Value) -> Result<Node, StoreError> {
        let node_id = node_id.trim().to_owned();
        if node_id.is_empty() {
            return Err(StoreError::InvalidInput("node_id must not be empty".into()));
        }
        let Some(patch_obj) = patch.as_object() else {
            return Err(StoreError::InvalidInput(
                "patch must be a JSON object".into(),
            ));
        };
        if patch_obj.contains_key("off_the_record") || patch_obj.contains_key("shredded") {
            return Err(StoreError::InvalidInput(
                "local_meta keys `off_the_record` and `shredded` must be managed via set_off_the_record or shred_scratchpad"
                    .into(),
            ));
        }
        self.writer.write_value(move |tx| {
            let current: Option<String> = tx
                .query_row(
                    "SELECT local_meta_json FROM nodes WHERE id = ?1",
                    params![node_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(current) = current else {
                return Err(StoreError::PostNotFound(node_id.clone()));
            };
            if super::privacy::is_shredded_local_meta(&current) {
                return Err(StoreError::InvalidInput(
                    "cannot modify local_meta of a shredded scratchpad".into(),
                ));
            }
            let merged = shallow_merge_json_object(&current, &patch)?;
            tx.execute(
                "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                params![merged, node_id],
            )?;
            node_in_tx(tx, &node_id)?
                .ok_or_else(|| StoreError::Internal("updated node vanished".into()))
        })
    }

    /// `create_arrow`: mint a human root-signed content-addressed `canon` `Arrow` together with
    /// a root-signed `canon` `Attestation` and `ArrowWitness` (when `source_id` is a node).
    pub fn create_arrow(&self, request: CreateArrowRequest) -> Result<Arrow, StoreError> {
        let source_id = request.source_id.trim().to_owned();
        let target_id = request.target_id.trim().to_owned();
        if source_id.is_empty() || target_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "source_id and target_id must not be empty".into(),
            ));
        }
        self.writer.write_value(move |tx| {
            let (root_pubkey, _) = root_seed(tx)?;
            let now = now_ms();
            let valid_from = request.valid_from.unwrap_or(now);
            let arrow_id = insert_arrow_returning_id_in_tx(
                tx,
                &NewArrow {
                    id: String::new(),
                    source_id: source_id.clone(),
                    target_id,
                    role: request.role,
                    arrow_type: request.arrow_type,
                    author_pubkey: root_pubkey,
                    status: ArrowStatus::Canon,
                    rationale: request.rationale,
                    meta_json: None,
                    valid_from,
                    valid_until: None,
                    created_at: now,
                },
            )?;
            insert_root_attestation_in_tx(tx, &arrow_id, AttestationStanding::Canon, None, now)?;
            upsert_witness_if_source_node_in_tx(tx, &source_id, &arrow_id, true, now)?;
            arrow_in_tx(tx, &arrow_id)?
                .ok_or_else(|| StoreError::Internal("created arrow vanished".into()))
        })
    }

    /// `propose_arrow`: mint a derived-bot signed content-addressed `proposed` `Arrow` (idempotent
    /// when an active unpruned arrow with identical `(source_id, target_id, role, type)` exists).
    pub fn propose_arrow(&self, request: ProposeArrowRequest) -> Result<Arrow, StoreError> {
        self.propose_arrow_for_model(request, None)
    }

    /// Create a proposal-only `Arrow` (`status = 'proposed'`) attributed to a derived per-model
    /// bot actor (`stet-mcp:<model>`, or `stet-mcp` when `model` is `None`).
    ///
    /// Enforces `model_posture_policies` (including empirical `auto_adapted` postures), trailing-hour
    /// per-model and global caps (preventing model-rotation bypass), per-node open-proposal caps,
    /// and forbids `ArrowRole::Structural`.
    pub fn propose_arrow_for_model(
        &self,
        request: ProposeArrowRequest,
        model: Option<&str>,
    ) -> Result<Arrow, StoreError> {
        self.propose_arrow_for_model_with_witness(request, model, None)
    }

    /// Create a proposal-only `Arrow` with optional `survived` witness semantics (`Some(false)`
    /// records a negative-space ghost cut witness and `ghost_hits += 1`; `Some(true)` records a
    /// surviving witness and `canon_hits += 1`).
    pub fn propose_arrow_for_model_with_witness(
        &self,
        request: ProposeArrowRequest,
        model: Option<&str>,
        survived: Option<bool>,
    ) -> Result<Arrow, StoreError> {
        const MAX_PROPOSED_BOT_ARROWS_PER_HOUR: usize = 32;
        const MAX_OPEN_PROPOSED_ARROWS_PER_NODE: usize = 32;
        const ONE_HOUR_MS: i64 = 3_600_000;

        let source_id = request.source_id.trim().to_owned();
        let target_id = request.target_id.trim().to_owned();
        let rationale = request.rationale.trim().to_owned();
        if source_id.is_empty() || target_id.is_empty() || rationale.is_empty() {
            return Err(StoreError::InvalidInput(
                "source_id, target_id, and rationale must be non-empty".into(),
            ));
        }
        if request.role == ArrowRole::Structural {
            return Err(StoreError::InvalidInput(
                "propose_arrow forbids role `structural`; structural containment belongs to human canon writes"
                    .into(),
            ));
        }
        if request.arrow_type == ArrowType::RepliesTo {
            return Err(StoreError::InvalidInput(
                "propose_arrow forbids arrow type `replies_to`; bot replies belong in `propose_node`"
                    .into(),
            ));
        }
        let clean_model = super::posture::normalize_optional_model_id(model)?;
        let bot_label = super::posture::derived_bot_label("stet-mcp", clean_model.as_deref())?;
        self.writer.write_value(move |tx| {
            for endpoint in [&source_id, &target_id] {
                if !super::endpoint_is_non_vault_only_in(tx, endpoint, true)? {
                    return Err(StoreError::PostNotFound(endpoint.clone()));
                }
            }
            let existing_id: Option<String> = tx
                .query_row(
                    "SELECT id FROM arrows \
                     WHERE source_id = ?1 AND target_id = ?2 AND role = ?3 AND type = ?4 \
                       AND status <> 'pruned' AND valid_until IS NULL \
                     ORDER BY CASE status WHEN 'canon' THEN 0 ELSE 1 END, created_at, id LIMIT 1",
                    params![
                        source_id,
                        target_id,
                        request.role.as_str(),
                        request.arrow_type.as_str()
                    ],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(id) = existing_id {
                return arrow_in_tx(tx, &id)?
                    .ok_or_else(|| StoreError::Internal("existing arrow vanished".into()));
            }

            let cap_for_eff = |eff: &super::posture::EffectiveModelPolicy| -> usize {
                if eff.auto_adapted {
                    if eff.effective_profile == "summoned" {
                        0usize
                    } else {
                        5usize
                    }
                } else if eff.effective_profile == "summoned" {
                    5usize
                } else {
                    MAX_PROPOSED_BOT_ARROWS_PER_HOUR
                }
            };
            let model_cap = if let Some(ref m_id) = clean_model {
                let eff = super::posture::resolve_effective_model_policy_in(
                    tx,
                    crate::lineage::ActiveProfile::Revising,
                    m_id,
                )?;
                cap_for_eff(&eff)
            } else {
                let mut cap = MAX_PROPOSED_BOT_ARROWS_PER_HOUR;
                for eff in super::posture::resolve_all_effective_model_policies_in(
                    tx,
                    crate::lineage::ActiveProfile::Revising,
                )? {
                    cap = cap.min(cap_for_eff(&eff));
                    if eff
                        .explicit_policy
                        .as_ref()
                        .and_then(|p| p.max_profile.as_deref())
                        == Some("summoned")
                    {
                        cap = cap.min(5usize);
                    }
                }
                cap
            };

            let bot = ensure_derived_actor_in_tx(tx, AuthorRole::Bot, &bot_label)?;
            let model_pubkeys = super::posture::matching_bot_actor_pubkeys_in(
                tx,
                &bot.pubkey,
                clean_model.as_deref(),
            )?;
            let now = now_ms();
            let since = now.saturating_sub(ONE_HOUR_MS);

            let mut recent_model_count = 0i64;
            for pk in &model_pubkeys {
                let n: i64 = tx.query_row(
                    "SELECT count(*) FROM arrows \
                     WHERE author_pubkey = ?1 AND status <> 'pruned' AND created_at >= ?2",
                    params![pk, since],
                    |r| r.get(0),
                )?;
                recent_model_count += n.max(0);
            }
            if recent_model_count as usize >= model_cap {
                return Err(StoreError::InvalidInput(format!(
                    "proposal budget exhausted: {} proposed arrows by {} in trailing hour (max {})",
                    recent_model_count, bot_label, model_cap
                )));
            }

            let global_recent_count: i64 = tx.query_row(
                "SELECT count(*) FROM arrows \
                 WHERE author_pubkey IN ( \
                   SELECT pubkey FROM actors \
                   WHERE author_role = 'bot' \
                     AND (display_name = 'stet-mcp' OR display_name LIKE 'stet-mcp:%') \
                 ) \
                 AND status <> 'pruned' AND created_at >= ?1",
                params![since],
                |r| r.get(0),
            )?;
            if global_recent_count.max(0) as usize >= MAX_PROPOSED_BOT_ARROWS_PER_HOUR {
                return Err(StoreError::InvalidInput(format!(
                    "proposal budget exhausted: {} proposed MCP arrows in trailing hour (max {})",
                    global_recent_count.max(0),
                    MAX_PROPOSED_BOT_ARROWS_PER_HOUR
                )));
            }

            for endpoint in [&source_id, &target_id] {
                let mut model_open_count = 0i64;
                for pk in &model_pubkeys {
                    let n: i64 = tx.query_row(
                        "SELECT count(*) FROM arrows \
                         WHERE status = 'proposed' AND author_pubkey = ?1 \
                           AND (source_id = ?2 OR target_id = ?2)",
                        params![pk, endpoint],
                        |r| r.get(0),
                    )?;
                    model_open_count += n.max(0);
                }
                if model_open_count as usize >= model_cap {
                    return Err(StoreError::InvalidInput(format!(
                        "proposal budget exhausted: {} open proposed arrows by {} on endpoint {} (max {})",
                        model_open_count, bot_label, endpoint, model_cap
                    )));
                }
                let total_open_count: i64 = tx.query_row(
                    "SELECT count(*) FROM arrows \
                     WHERE status = 'proposed' \
                       AND (source_id = ?1 OR target_id = ?1) \
                       AND author_pubkey IN ( \
                         SELECT pubkey FROM actors \
                         WHERE author_role = 'bot' \
                           AND (display_name = 'stet-mcp' OR display_name LIKE 'stet-mcp:%') \
                       )",
                    params![endpoint],
                    |r| r.get(0),
                )?;
                if total_open_count.max(0) as usize >= MAX_OPEN_PROPOSED_ARROWS_PER_NODE {
                    return Err(StoreError::InvalidInput(format!(
                        "proposal budget exhausted: {} open proposed MCP arrows on endpoint {} (max {})",
                        total_open_count.max(0),
                        endpoint,
                        MAX_OPEN_PROPOSED_ARROWS_PER_NODE
                    )));
                }
            }

            let meta_json = match (request.arrow_type == ArrowType::TaggedWith, survived) {
                (true, Some(false)) => {
                    Some(r#"{"origin":"negative_space_cut","survived":false}"#.to_owned())
                }
                (true, Some(true)) => {
                    Some(r#"{"origin":"llm_compile","survived":true}"#.to_owned())
                }
                _ => None,
            };
            let arrow_id = insert_arrow_returning_id_in_tx(
                tx,
                &NewArrow {
                    id: String::new(),
                    source_id: source_id.clone(),
                    target_id,
                    role: request.role,
                    arrow_type: request.arrow_type.clone(),
                    author_pubkey: bot.pubkey,
                    status: ArrowStatus::Proposed,
                    rationale: Some(rationale),
                    meta_json,
                    valid_from: now,
                    valid_until: None,
                    created_at: now,
                },
            )?;
            if request.arrow_type == ArrowType::TaggedWith {
                if let Some(is_survived) = survived {
                    upsert_witness_if_source_node_in_tx(tx, &source_id, &arrow_id, is_survived, now)?;
                    if is_survived {
                        tx.execute(
                            "UPDATE arrows SET canon_hits = canon_hits + 1 WHERE id = ?1",
                            params![arrow_id],
                        )?;
                    } else {
                        tx.execute(
                            "UPDATE arrows SET ghost_hits = ghost_hits + 1 WHERE id = ?1",
                            params![arrow_id],
                        )?;
                    }
                }
            }
            arrow_in_tx(tx, &arrow_id)?
                .ok_or_else(|| StoreError::Internal("proposed arrow vanished".into()))
        })
    }
}

/// Sanitize an optional 1-line structural `#meme` formula (`<= 200` chars). Returns `None` if
/// blank, shorter than 6 characters, or identical to `meme_label`.
pub fn sanitize_meme_formula(raw: &str, meme_label: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = cleaned.trim();
    let len = trimmed.chars().count();
    if len < 6 || trimmed.eq_ignore_ascii_case(meme_label.trim()) {
        return None;
    }
    if len <= 200 {
        Some(trimmed.to_owned())
    } else {
        Some(trimmed.chars().take(200).collect())
    }
}

/// One verbatim direct quote from an authored block paired 1-to-1 with its AI translation and
/// quote-level speaker/model provenance (`local_meta_json.quote_glosses`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemeQuoteGloss {
    pub block_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub essay: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authored_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traced: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_source: Option<String>,
    pub quote: String,
    pub translation: String,
}

/// Synthesized, quote-grounded meaning stored in unsigned `local_meta_json` on a `#meme` hub
/// (preserving BIP-340 `author_sig` immutability on `nodes`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemeSynthesis {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formula: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quote_glosses: Vec<MemeQuoteGloss>,
}

/// Read a `#meme` or `motif` node's structural `formula` from `local_meta_json` (falling back to `meta_json`).
pub fn extract_meme_formula(node: &Node) -> Option<String> {
    if let Ok(Value::Object(local)) = serde_json::from_str::<Value>(&node.local_meta_json) {
        if let Some(f) = local
            .get("formula")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(f.to_owned());
        }
    }
    if let Ok(Value::Object(meta)) = serde_json::from_str::<Value>(&node.meta_json) {
        if let Some(f) = meta
            .get("formula")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(f.to_owned());
        }
    }
    None
}

/// Read a `#meme` hub's quote-grounded synthesis (`definition`, `formula`, `quote_glosses`) from
/// `local_meta_json`.
pub fn extract_meme_synthesis(node: &Node) -> MemeSynthesis {
    let formula = extract_meme_formula(node);
    let mut out = MemeSynthesis {
        definition: None,
        formula,
        quote_glosses: Vec::new(),
    };
    if let Ok(Value::Object(local)) = serde_json::from_str::<Value>(&node.local_meta_json) {
        if let Some(def) = local
            .get("definition")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.definition = Some(def.to_owned());
        }
        if let Some(arr) = local.get("quote_glosses").and_then(Value::as_array) {
            for item in arr {
                if let Ok(gloss) = serde_json::from_value::<MemeQuoteGloss>(item.clone()) {
                    if !gloss.quote.trim().is_empty() && !gloss.translation.trim().is_empty() {
                        out.quote_glosses.push(gloss);
                    }
                }
            }
        }
    }
    out
}

pub(crate) fn update_meme_synthesis_in_tx(
    tx: &Transaction<'_>,
    meme_id: &str,
    definition: Option<&str>,
    formula: Option<&str>,
    quote_glosses: &[MemeQuoteGloss],
) -> Result<bool, StoreError> {
    let Some(node) = node_in_tx(tx, meme_id)? else {
        return Ok(false);
    };
    let mut patch = serde_json::Map::new();
    if let Some(def) = definition.map(str::trim).filter(|s| !s.is_empty()) {
        let clipped: String = def.chars().take(420).collect();
        patch.insert("definition".to_owned(), Value::String(clipped));
    }
    if let Some(f) = formula.and_then(|raw| sanitize_meme_formula(raw, &node.content)) {
        patch.insert("formula".to_owned(), Value::String(f));
    }
    if !quote_glosses.is_empty() {
        patch.insert(
            "quote_glosses".to_owned(),
            serde_json::to_value(quote_glosses).unwrap_or_else(|_| Value::Array(Vec::new())),
        );
    }
    if patch.is_empty() {
        return Ok(false);
    }
    let updated_local = shallow_merge_json_object(&node.local_meta_json, &Value::Object(patch))?;
    tx.execute(
        "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
        params![updated_local, node.id],
    )?;
    Ok(true)
}

/// Merge new verbatim quote-translation glosses onto a `#meme` hub without erasing quotes already
/// collected from other essays. Deduplicates by `block_id` (updating an existing entry on re-run)
/// while preserving any prior `definition` or `formula` unless newly supplied.
pub(crate) fn merge_meme_quote_glosses_in_tx(
    tx: &Transaction<'_>,
    meme_id: &str,
    definition: Option<&str>,
    formula: Option<&str>,
    new_glosses: &[MemeQuoteGloss],
) -> Result<bool, StoreError> {
    let Some(node) = node_in_tx(tx, meme_id)? else {
        return Ok(false);
    };
    let existing = extract_meme_synthesis(&node);
    let mut merged: Vec<MemeQuoteGloss> = existing.quote_glosses;
    for gloss in new_glosses {
        if let Some(slot) = merged.iter_mut().find(|g| g.block_id == gloss.block_id) {
            *slot = gloss.clone();
        } else {
            merged.push(gloss.clone());
        }
    }
    if merged.len() > 24 {
        let drop_n = merged.len() - 24;
        merged.drain(0..drop_n);
    }
    let next_def = definition
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(existing.definition.as_deref());
    let next_formula = formula
        .and_then(|raw| sanitize_meme_formula(raw, &node.content))
        .or(existing.formula);
    update_meme_synthesis_in_tx(tx, meme_id, next_def, next_formula.as_deref(), &merged)
}

pub(crate) fn ensure_meme_with_formula_in_tx(
    tx: &Transaction<'_>,
    raw_label: &str,
    by_human: bool,
    raw_formula: Option<&str>,
    now: i64,
) -> Result<EnsureMemeOutcome, StoreError> {
    let collapsed = raw_label
        .trim()
        .trim_start_matches('#')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let normalized = collapsed
        .trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '!' | '?' | '"' | '\''))
        .trim()
        .to_lowercase();
    if normalized.is_empty() {
        return Err(StoreError::InvalidInput(
            "meme label must be non-empty".into(),
        ));
    }
    if normalized.chars().count() > 64 {
        return Err(StoreError::InvalidInput(
            "meme label must be at most 64 characters".into(),
        ));
    }
    let clean_formula = raw_formula.and_then(|f| sanitize_meme_formula(f, &normalized));

    let existing: Option<Node> = tx
        .query_row(
            "SELECT n.id, n.kind, n.author_pubkey, n.author_role, n.parent_id, n.span_start, \
                    n.span_end, n.content, n.visibility, n.publish_after, n.meta_json, \
                    n.created_at, n.author_sig, n.local_meta_json \
             FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.kind = 'meme' AND LOWER(TRIM(n.content)) = ?1 \
               AND ev.effective_visibility <> 'vault_only' \
               AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
               AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
             ORDER BY n.created_at, n.id LIMIT 1",
            params![normalized],
            row_to_node,
        )
        .optional()?;
    if let Some(node) = existing {
        if let Some(ref f) = clean_formula {
            let current = extract_meme_formula(&node);
            if current.is_none() || by_human {
                let updated_local =
                    shallow_merge_json_object(&node.local_meta_json, &json!({ "formula": f }))?;
                tx.execute(
                    "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                    params![updated_local, node.id],
                )?;
                let refreshed = node_in_tx(tx, &node.id)?
                    .ok_or_else(|| StoreError::Internal("existing meme vanished".into()))?;
                return Ok(EnsureMemeOutcome {
                    node: refreshed,
                    reused: true,
                });
            }
        }
        return Ok(EnsureMemeOutcome { node, reused: true });
    }

    let author_pubkey = if by_human {
        root_seed(tx)?.0
    } else {
        ensure_derived_actor_in_tx(tx, AuthorRole::Bot, "stet:ontology")?.pubkey
    };
    let author_role = super::author_role_in_tx(tx, &author_pubkey)?;
    let local_meta = match clean_formula {
        Some(f) => json!({ "formula": f }).to_string(),
        None => "{}".to_owned(),
    };
    let mut created_at = now;
    let mut input = NewNode {
        id: String::new(),
        kind: NodeKind::Meme,
        author_pubkey,
        parent_id: None,
        span: None,
        content: normalized,
        visibility: Visibility::Public,
        publish_after: None,
        heads: Vec::new(),
        meta_json: None,
        created_at,
    };
    let default_meta = r#"{"head_hash":"","heads":[]}"#;
    loop {
        let candidate_id = signing::compute_node_id(&input, author_role, default_meta);
        let exists: Option<String> = tx
            .query_row(
                "SELECT id FROM nodes WHERE id = ?1",
                params![candidate_id],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            break;
        }
        created_at += 1;
        input.created_at = created_at;
    }
    let node_id = insert_node_with_local_meta_in_tx(tx, &input, &local_meta)?;
    let node = node_in_tx(tx, &node_id)?
        .ok_or_else(|| StoreError::Internal("minted meme vanished".into()))?;
    Ok(EnsureMemeOutcome {
        node,
        reused: false,
    })
}

impl Vault {
    /// `ensure_meme`: atomically normalize `label`, reuse an existing unpruned `meme` hub when one
    /// matches case-insensitively, or mint a new `public` `meme` node signed by `root` (when
    /// `by_human` is `true`) or by the derived `bot` ontology child actor.
    pub fn ensure_meme(&self, request: EnsureMemeRequest) -> Result<EnsureMemeOutcome, StoreError> {
        let label = request.label;
        let by_human = request.by_human;
        let formula = request.formula;
        self.writer.write_value(move |tx| {
            ensure_meme_with_formula_in_tx(tx, &label, by_human, formula.as_deref(), now_ms())
        })
    }

    /// `create_trace_gloss`: idempotently record a bot-signed `trace_gloss` node under `doc_id`
    /// with a `proposed` `compilation.interprets` arrow back to `doc_id`.
    pub fn create_trace_gloss(
        &self,
        request: CreateTraceGlossRequest,
    ) -> Result<CreateTraceGlossOutcome, StoreError> {
        self.create_trace_gloss_with_catalyst(request, None)
    }

    /// `create_trace_gloss` with optional `catalyzed_by_turn_id` (`stet:catalyzed_by` arrow).
    pub fn create_trace_gloss_with_catalyst(
        &self,
        request: CreateTraceGlossRequest,
        catalyzed_by_turn_id: Option<&str>,
    ) -> Result<CreateTraceGlossOutcome, StoreError> {
        let catalyzed_turn = catalyzed_by_turn_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let doc_id = request.doc_id.trim().to_owned();
        let gloss_kind = request.gloss_kind.trim().to_owned();
        let summary = request.summary.trim().to_owned();
        if doc_id.is_empty() {
            return Err(StoreError::InvalidInput("doc_id must not be empty".into()));
        }
        if gloss_kind.is_empty() || gloss_kind.chars().count() > 64 {
            return Err(StoreError::InvalidInput(
                "gloss_kind must be 1..=64 characters".into(),
            ));
        }
        if summary.is_empty() || summary.chars().count() > 1024 {
            return Err(StoreError::InvalidInput(
                "summary must be 1..=1024 characters".into(),
            ));
        }
        let block_id = request
            .block_id
            .map(|b| b.trim().to_owned())
            .filter(|b| !b.is_empty());
        let burst_id = request.burst_id;
        let burst_node_id = request
            .burst_node_id
            .map(|b| b.trim().to_owned())
            .filter(|b| !b.is_empty());

        self.writer.write_value(move |tx| {
            let doc_exists: Option<String> = tx
                .query_row(
                    "SELECT id FROM nodes WHERE id = ?1",
                    params![doc_id],
                    |row| row.get(0),
                )
                .optional()?;
            if doc_exists.is_none() {
                return Err(StoreError::PostNotFound(doc_id));
            }
            let interprets_target = match burst_node_id {
                Some(ref bnid) => {
                    let exists: Option<String> = tx
                        .query_row("SELECT id FROM nodes WHERE id = ?1", params![bnid], |r| {
                            r.get(0)
                        })
                        .optional()?;
                    exists.unwrap_or_else(|| doc_id.clone())
                }
                None => doc_id.clone(),
            };

            if let Some(ref bnid) = burst_node_id {
                let existing: Option<Node> = tx
                    .query_row(
                        &format!(
                            "SELECT {NODE_COLUMNS} FROM nodes \
                             WHERE kind = 'trace_gloss' AND parent_id = ?1 \
                               AND json_extract(meta_json, '$.burst_node_id') = ?2 \
                             ORDER BY created_at, id LIMIT 1"
                        ),
                        params![doc_id, bnid],
                        row_to_node,
                    )
                    .optional()?;
                if let Some(node) = existing {
                    let arrow_id: Option<String> = tx
                        .query_row(
                            "SELECT id FROM arrows WHERE source_id = ?1 AND target_id = ?2 \
                               AND role = 'compilation' AND type = 'interprets' LIMIT 1",
                            params![node.id, interprets_target],
                            |row| row.get(0),
                        )
                        .optional()?;
                    return Ok(CreateTraceGlossOutcome {
                        node,
                        arrow_id,
                        already_exists: true,
                    });
                }
            }

            if let Some(bid) = burst_id {
                let existing: Option<Node> = tx
                    .query_row(
                        &format!(
                            "SELECT {NODE_COLUMNS} FROM nodes \
                             WHERE kind = 'trace_gloss' AND parent_id = ?1 \
                               AND CAST(json_extract(meta_json, '$.burst_id') AS INTEGER) = ?2 \
                             ORDER BY created_at, id LIMIT 1"
                        ),
                        params![doc_id, bid],
                        row_to_node,
                    )
                    .optional()?;
                if let Some(node) = existing {
                    let arrow_id: Option<String> = tx
                        .query_row(
                            "SELECT id FROM arrows WHERE source_id = ?1 AND target_id = ?2 \
                               AND role = 'compilation' AND type = 'interprets' LIMIT 1",
                            params![node.id, interprets_target],
                            |row| row.get(0),
                        )
                        .optional()?;
                    return Ok(CreateTraceGlossOutcome {
                        node,
                        arrow_id,
                        already_exists: true,
                    });
                }
            }

            let doc_eff_vis: String = tx.query_row(
                "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
                params![doc_id],
                |row| row.get(0),
            )?;
            let target_eff_vis: String = tx.query_row(
                "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
                params![interprets_target],
                |row| row.get(0),
            )?;
            let is_vault_only = doc_eff_vis == "vault_only" || target_eff_vis == "vault_only";
            let gloss_vis = if is_vault_only {
                Visibility::VaultOnly
            } else if burst_node_id.is_some() {
                Visibility::Staged
            } else {
                Visibility::Public
            };

            let gloss_author_pubkey = if is_vault_only {
                root_seed(tx)?.0
            } else {
                ensure_derived_actor_in_tx(tx, AuthorRole::Bot, "stet:ontology")?.pubkey
            };
            let now = now_ms();
            let mut meta_map = Map::new();
            meta_map.insert("doc_id".into(), Value::String(doc_id.clone()));
            meta_map.insert("gloss_kind".into(), Value::String(gloss_kind.clone()));
            if let Some(ref b) = block_id {
                meta_map.insert("block_id".into(), Value::String(b.clone()));
            }
            if let Some(bid) = burst_id {
                meta_map.insert("burst_id".into(), json!(bid));
            }
            if let Some(ref bnid) = burst_node_id {
                meta_map.insert("burst_node_id".into(), Value::String(bnid.clone()));
            }
            let meta_str = serde_json::to_string(&Value::Object(meta_map))
                .map_err(|e| StoreError::Internal(e.to_string()))?;

            let node_id = insert_node_with_local_meta_in_tx(
                tx,
                &NewNode {
                    id: String::new(),
                    kind: NodeKind::TraceGloss,
                    author_pubkey: gloss_author_pubkey.clone(),
                    parent_id: Some(doc_id.clone()),
                    span: None,
                    content: summary.clone(),
                    visibility: gloss_vis,
                    publish_after: None,
                    heads: Vec::new(),
                    meta_json: Some(meta_str),
                    created_at: now,
                },
                "{}",
            )?;
            let arrow_id = insert_arrow_returning_id_in_tx(
                tx,
                &NewArrow {
                    id: String::new(),
                    source_id: node_id.clone(),
                    target_id: interprets_target,
                    role: ArrowRole::Compilation,
                    arrow_type: ArrowType::Interprets,
                    author_pubkey: gloss_author_pubkey.clone(),
                    status: ArrowStatus::Proposed,
                    rationale: Some(format!("burst gloss ({gloss_kind})")),
                    meta_json: None,
                    valid_from: now,
                    valid_until: None,
                    created_at: now,
                },
            )?;
            if gloss_vis != Visibility::VaultOnly {
                if let Some(ref turn_id) = catalyzed_turn {
                    let turn_vis = super::prompt_essay::effective_visibility_in(tx, turn_id)?;
                    if turn_vis.is_some() && turn_vis != Some(Visibility::VaultOnly) {
                        let _ = super::prompt_essay::ensure_canon_or_proposed_arrow_in_tx(
                            tx,
                            &node_id,
                            turn_id,
                            ArrowRole::Associative,
                            ArrowType::Namespaced(
                                super::prompt_essay::PRED_CATALYZED_BY.to_owned(),
                            ),
                            &gloss_author_pubkey,
                            ArrowStatus::Proposed,
                            Some(format!("burst gloss ({gloss_kind}) catalyzed by chat turn")),
                            None,
                            false,
                            now,
                        )?;
                    }
                }
            }
            let node = node_in_tx(tx, &node_id)?
                .ok_or_else(|| StoreError::Internal("minted trace_gloss vanished".into()))?;
            Ok(CreateTraceGlossOutcome {
                node,
                arrow_id: Some(arrow_id),
                already_exists: false,
            })
        })
    }

    /// `attest_arrow`: record a root-signed `stet.attestation.v1` standing transition over an
    /// `Arrow`, updating its materialized `status`, `weight`, `valid_until`, and `arrow_witnesses`,
    /// and retiring target outgoing arrows when canonizing an `associative.supersedes` arrow.
    pub fn attest_arrow(
        &self,
        request: AttestArrowRequest,
    ) -> Result<AttestArrowOutcome, StoreError> {
        let arrow_id = request.arrow_id.trim().to_owned();
        if arrow_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "arrow_id must not be empty".into(),
            ));
        }
        self.writer.write_value(move |tx| {
            let existing = arrow_in_tx(tx, &arrow_id)?
                .ok_or_else(|| StoreError::EdgeNotFound(arrow_id.clone()))?;
            if let Some(until) = request.valid_until {
                if until <= existing.valid_from {
                    return Err(StoreError::InvalidInput(
                        "valid_until must be > arrow.valid_from".into(),
                    ));
                }
            }
            if request.standing == AttestationStanding::Canon {
                if super::arrow_would_cycle(
                    tx,
                    existing.role,
                    &existing.source_id,
                    &existing.target_id,
                    Some(&arrow_id),
                    true,
                )? {
                    return Err(StoreError::EdgeConflict(format!(
                        "canonizing arrow {} ({} -> {}) would create a cycle in the acyclic Arrow roles",
                        arrow_id, existing.source_id, existing.target_id
                    )));
                }
                super::prune_conflicting_proposed_acyclic_arrows_in_tx(
                    tx,
                    existing.role,
                    &existing.source_id,
                    &existing.target_id,
                    Some(&arrow_id),
                )?;
            }
            let now = now_ms();
            let attestation = insert_root_attestation_in_tx(
                tx,
                &arrow_id,
                request.standing,
                request.valid_until,
                now,
            )?;

            match request.standing {
                AttestationStanding::Canon => {
                    let weight = (1.0 + 0.05 * existing.votes as f64).max(0.01);
                    let valid_until = request.valid_until.or(existing.valid_until);
                    tx.execute(
                        "UPDATE arrows SET status = 'canon', weight = ?1, valid_until = ?2 \
                         WHERE id = ?3",
                        params![weight, valid_until, arrow_id],
                    )?;
                    tx.execute(
                        "UPDATE arrow_witnesses SET survived = 1 WHERE arrow_id = ?1",
                        params![arrow_id],
                    )?;
                    upsert_witness_if_source_node_in_tx(
                        tx,
                        &existing.source_id,
                        &arrow_id,
                        true,
                        now,
                    )?;
                    if existing.arrow_type == ArrowType::Supersedes {
                        let target_is_node: Option<String> = tx
                            .query_row(
                                "SELECT id FROM nodes WHERE id = ?1",
                                params![existing.target_id],
                                |row| row.get(0),
                            )
                            .optional()?;
                        if target_is_node.is_some() {
                            tx.execute(
                                "UPDATE arrows SET valid_until = ?1 \
                                 WHERE source_id = ?2 AND id <> ?3 AND status <> 'pruned' \
                                   AND valid_from < ?1 \
                                   AND (valid_until IS NULL OR valid_until > ?1)",
                                params![existing.valid_from, existing.target_id, arrow_id],
                            )?;
                        }
                    }
                }
                AttestationStanding::Pruned | AttestationStanding::Revoked => {
                    let valid_until = request.valid_until.or(existing.valid_until);
                    tx.execute(
                        "UPDATE arrows SET status = 'pruned', weight = -1.0, valid_until = ?1 \
                         WHERE id = ?2",
                        params![valid_until, arrow_id],
                    )?;
                    tx.execute(
                        "UPDATE arrow_witnesses SET survived = 0 WHERE arrow_id = ?1",
                        params![arrow_id],
                    )?;
                    upsert_witness_if_source_node_in_tx(
                        tx,
                        &existing.source_id,
                        &arrow_id,
                        false,
                        now,
                    )?;
                }
            }

            if matches!(existing.role, ArrowRole::Causal | ArrowRole::Structural) {
                schema::recompute_all_effective_visibility_in_tx(tx)?;
            }

            let arrow = arrow_in_tx(tx, &arrow_id)?
                .ok_or_else(|| StoreError::Internal("attested arrow vanished".into()))?;
            Ok(AttestArrowOutcome { arrow, attestation })
        })
    }

    /// `vote_arrow`: apply `delta` (`-1`, `0`, or `1`) to `arrows.votes` and recompute `weight`.
    pub fn vote_arrow(&self, arrow_id: &str, delta: i64) -> Result<Arrow, StoreError> {
        let arrow_id = arrow_id.trim().to_owned();
        if arrow_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "arrow_id must not be empty".into(),
            ));
        }
        if !matches!(delta, -1..=1) {
            return Err(StoreError::InvalidInput("delta must be -1, 0, or 1".into()));
        }
        self.writer.write_value(move |tx| {
            let existing = arrow_in_tx(tx, &arrow_id)?
                .ok_or_else(|| StoreError::EdgeNotFound(arrow_id.clone()))?;
            let votes = existing.votes.saturating_add(delta);
            let weight = if existing.status == ArrowStatus::Pruned {
                -1.0
            } else {
                (1.0 + 0.05 * votes as f64).max(0.01)
            };
            tx.execute(
                "UPDATE arrows SET votes = ?1, weight = ?2 WHERE id = ?3",
                params![votes, weight, arrow_id],
            )?;
            arrow_in_tx(tx, &arrow_id)?
                .ok_or_else(|| StoreError::Internal("voted arrow vanished".into()))
        })
    }

    /// `import_dsh_turn`: idempotently import one DSH turn into v8 (`turn_user` + `turn_assistant`
    /// nodes and `causal.replies_to` chain).
    pub fn import_dsh_turn(
        &self,
        request: ImportDshTurnRequest,
    ) -> Result<ImportDshTurnOutcome, StoreError> {
        self.import_dsh_turn_with_engagement(
            request,
            super::prompt_essay::ImportDshTurnEngagement::default(),
        )
    }

    /// `import_dsh_turn` with explicit Essay engagement refs, tool events, and staged prompt-trace
    /// correlation (`WP-A` / `WP-B`).
    pub fn import_dsh_turn_with_engagement(
        &self,
        request: ImportDshTurnRequest,
        engagement: super::prompt_essay::ImportDshTurnEngagement,
    ) -> Result<ImportDshTurnOutcome, StoreError> {
        let session_id = request.session_id.trim().to_owned();
        if session_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "session_id must be a non-empty string".into(),
            ));
        }
        if request.turn < 0 {
            return Err(StoreError::InvalidInput("turn must be >= 0".into()));
        }
        let prompt_text = request.prompt_text.trim().to_owned();
        let response_text = request.response_text.trim().to_owned();
        if prompt_text.is_empty() || response_text.is_empty() {
            return Err(StoreError::InvalidInput(
                "prompt_text and response_text must be non-empty".into(),
            ));
        }
        if request.started_at_ms < 0 || request.ended_at_ms < request.started_at_ms {
            return Err(StoreError::InvalidInput(
                "started_at_ms must be >= 0 and ended_at_ms >= started_at_ms".into(),
            ));
        }
        let outcome = request.outcome.trim().to_owned();
        if outcome.is_empty() {
            return Err(StoreError::InvalidInput(
                "outcome must be a non-empty string".into(),
            ));
        }
        let merged_refs =
            super::prompt_essay::merge_engaged_refs(&prompt_text, &engagement.engaged_refs);
        let staged_prompt_trace = self.prompt_traces.take_matching(&prompt_text, now_ms());

        self.writer.write_value(move |tx| {
            let existing_prompt: Option<String> = tx
                .query_row(
                    "SELECT id FROM nodes \
                     WHERE kind = 'turn_user' \
                       AND json_extract(meta_json, '$.dsh.session_id') = ?1 \
                       AND json_extract(meta_json, '$.dsh.turn') = ?2 \
                     ORDER BY created_at, id LIMIT 1",
                    params![session_id, request.turn],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(prompt_node_id) = existing_prompt {
                let existing_response: Option<String> = tx
                    .query_row(
                        "SELECT id FROM nodes \
                         WHERE kind = 'turn_assistant' \
                           AND (parent_id = ?1 \
                                OR (json_extract(meta_json, '$.dsh.session_id') = ?2 \
                                    AND json_extract(meta_json, '$.dsh.turn') = ?3)) \
                         ORDER BY created_at, id LIMIT 1",
                        params![prompt_node_id, session_id, request.turn],
                        |row| row.get(0),
                    )
                    .optional()?;
                let response_node_id = existing_response.ok_or_else(|| {
                    StoreError::Internal(format!(
                        "DSH turn ({session_id}, {}) has prompt {prompt_node_id} without response",
                        request.turn
                    ))
                })?;
                return Ok(ImportDshTurnOutcome {
                    prompt_node_id,
                    response_node_id,
                    already_imported: true,
                });
            }

            let (root_pubkey, _) = root_seed(tx)?;
            let model_label = request
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("default");
            let bot_actor =
                ensure_derived_actor_in_tx(tx, AuthorRole::Bot, &format!("dsh:{model_label}"))?;

            let prev_response_id: Option<String> = tx
                .query_row(
                    "SELECT id FROM nodes \
                     WHERE kind = 'turn_assistant' \
                       AND json_extract(meta_json, '$.dsh.session_id') = ?1 \
                       AND CAST(json_extract(meta_json, '$.dsh.turn') AS INTEGER) < ?2 \
                     ORDER BY CAST(json_extract(meta_json, '$.dsh.turn') AS INTEGER) DESC, \
                              created_at DESC, id LIMIT 1",
                    params![session_id, request.turn],
                    |row| row.get(0),
                )
                .optional()?;

            let turn_visibility =
                super::prompt_essay::compute_turn_visibility_in_tx(tx, &merged_refs)?;

            let mut prompt_meta_obj = json!({
                "dsh": {
                    "session_id": session_id,
                    "turn": request.turn,
                    "role": "prompt",
                    "started_at_ms": request.started_at_ms,
                    "ended_at_ms": request.ended_at_ms,
                    "outcome": outcome,
                    "provider": request.provider,
                    "model": request.model,
                    "parent_session_id": request.parent_session_id,
                    "event_seqs": request.prompt_event_seqs,
                    "message_ids": request.prompt_message_ids,
                    "extractor_version": request.extractor_version,
                }
            });
            if let (Some(ref staged), Some(map)) =
                (&staged_prompt_trace, prompt_meta_obj.as_object_mut())
            {
                map.insert(
                    "trace".into(),
                    serde_json::to_value(&staged.commitment)
                        .map_err(|e| StoreError::Internal(e.to_string()))?,
                );
            }
            let prompt_meta = prompt_meta_obj.to_string();

            let prompt_node_id = insert_node_with_local_meta_in_tx(
                tx,
                &NewNode {
                    id: String::new(),
                    kind: NodeKind::TurnUser,
                    author_pubkey: root_pubkey.clone(),
                    parent_id: None,
                    span: None,
                    content: prompt_text,
                    visibility: turn_visibility,
                    publish_after: None,
                    heads: Vec::new(),
                    meta_json: Some(prompt_meta),
                    created_at: request.started_at_ms,
                },
                r#"{"board":"dsh"}"#,
            )?;

            let response_meta = json!({
                "dsh": {
                    "session_id": session_id,
                    "turn": request.turn,
                    "role": "response",
                    "started_at_ms": request.started_at_ms,
                    "ended_at_ms": request.ended_at_ms,
                    "outcome": outcome,
                    "provider": request.provider,
                    "model": request.model,
                    "parent_session_id": request.parent_session_id,
                    "event_seqs": request.response_event_seqs,
                    "message_ids": request.response_message_ids,
                    "extractor_version": request.extractor_version,
                }
            })
            .to_string();

            let response_node_id = insert_node_with_local_meta_in_tx(
                tx,
                &NewNode {
                    id: String::new(),
                    kind: NodeKind::TurnAssistant,
                    author_pubkey: bot_actor.pubkey.clone(),
                    parent_id: Some(prompt_node_id.clone()),
                    span: None,
                    content: response_text,
                    visibility: turn_visibility,
                    publish_after: None,
                    heads: Vec::new(),
                    meta_json: Some(response_meta),
                    created_at: request.ended_at_ms,
                },
                r#"{"board":"dsh"}"#,
            )?;

            let reply_arrow_id = insert_arrow_returning_id_in_tx(
                tx,
                &NewArrow {
                    id: String::new(),
                    source_id: response_node_id.clone(),
                    target_id: prompt_node_id.clone(),
                    role: ArrowRole::Causal,
                    arrow_type: ArrowType::RepliesTo,
                    author_pubkey: root_pubkey.clone(),
                    status: ArrowStatus::Canon,
                    rationale: Some(format!(
                        "DSH turn {}: assistant response replies to user prompt",
                        request.turn
                    )),
                    meta_json: Some(
                        json!({
                            "origin": "dsh_import",
                            "session_id": session_id,
                            "turn": request.turn,
                        })
                        .to_string(),
                    ),
                    valid_from: request.ended_at_ms,
                    valid_until: None,
                    created_at: request.ended_at_ms,
                },
            )?;
            insert_root_attestation_in_tx(
                tx,
                &reply_arrow_id,
                AttestationStanding::Canon,
                None,
                request.ended_at_ms,
            )?;
            upsert_witness_if_source_node_in_tx(
                tx,
                &response_node_id,
                &reply_arrow_id,
                true,
                request.ended_at_ms,
            )?;

            if let Some(prev_id) = prev_response_id {
                let chain_arrow_id = insert_arrow_returning_id_in_tx(
                    tx,
                    &NewArrow {
                        id: String::new(),
                        source_id: prompt_node_id.clone(),
                        target_id: prev_id,
                        role: ArrowRole::Causal,
                        arrow_type: ArrowType::RepliesTo,
                        author_pubkey: root_pubkey.clone(),
                        status: ArrowStatus::Canon,
                        rationale: Some(format!(
                            "DSH turn {}: user prompt continues session {}",
                            request.turn, session_id
                        )),
                        meta_json: Some(
                            json!({
                                "origin": "dsh_import",
                                "session_id": session_id,
                                "turn": request.turn,
                            })
                            .to_string(),
                        ),
                        valid_from: request.started_at_ms,
                        valid_until: None,
                        created_at: request.started_at_ms,
                    },
                )?;
                insert_root_attestation_in_tx(
                    tx,
                    &chain_arrow_id,
                    AttestationStanding::Canon,
                    None,
                    request.started_at_ms,
                )?;
                upsert_witness_if_source_node_in_tx(
                    tx,
                    &prompt_node_id,
                    &chain_arrow_id,
                    true,
                    request.started_at_ms,
                )?;
            }

            super::prompt_essay::wire_imported_turn_engagement_in_tx(
                tx,
                &prompt_node_id,
                &response_node_id,
                &root_pubkey,
                &bot_actor.pubkey,
                request.model.as_deref(),
                &session_id,
                request.turn,
                request.started_at_ms,
                request.ended_at_ms,
                staged_prompt_trace,
                &merged_refs,
                &engagement.tool_events,
            )?;

            Ok(ImportDshTurnOutcome {
                prompt_node_id,
                response_node_id,
                already_imported: false,
            })
        })
    }

    /// `export_jsonl`: emit canonical RFC 8785 JCS `.stet.jsonl` lines for all signed
    /// `effective_visibility == 'public'` (and unpruned) nodes, their public arrows, any
    /// `Delegation`s authorizing derived child authors of those public records, and
    /// `Attestation`s targeting those public nodes/arrows.
    pub fn export_jsonl(&self) -> Result<ExportJsonlOutcome, StoreError> {
        self.export_jsonl_with_options(false)
    }

    /// `export_jsonl_with_options`: export canonical RFC 8785 JCS `.stet.jsonl` lines for `public`
    /// records (and optionally `staged` records when `include_staged` is `true`). `vault_only`,
    /// `obfuscated`, and pruned records are always hard-blocked.
    pub fn export_jsonl_with_options(
        &self,
        include_staged: bool,
    ) -> Result<ExportJsonlOutcome, StoreError> {
        self.writer
            .read(move |conn| export_jsonl_in_conn(conn, include_staged))
    }

    /// `import_jsonl`: parse and cryptographically verify `.stet.jsonl` records (`domain_content_id`
    /// + BIP-340 Schnorr signature) without trusting transport metadata or mutating local canon.
    pub fn import_jsonl(
        &self,
        request: ImportJsonlRequest,
    ) -> Result<ImportJsonlOutcome, StoreError> {
        Ok(verify_jsonl_stream(&request.jsonl))
    }

    /// `import_peer_jsonl`: verify every record in a peer `.stet.jsonl` stream (failing closed on
    /// tampered signatures or invalid digests) and store verified envelopes idempotently inside the
    /// isolated `peer_slice_records` ledger under `<slice_context trust="untrusted_peer">`.
    pub fn import_peer_jsonl(
        &self,
        slice_id: &str,
        jsonl: &str,
    ) -> Result<PeerImportReport, StoreError> {
        let slice = slice_id.trim().to_owned();
        if slice.is_empty() || slice == "solo" {
            return Err(StoreError::InvalidInput(
                "peer slice_id must be a non-empty name other than `solo`".into(),
            ));
        }
        let outcome = verify_jsonl_stream(jsonl);
        if let Some(bad) = outcome.invalid_lines.first() {
            return Err(StoreError::InvalidInput(format!(
                "invalid peer record at line {}: {}",
                bad.line, bad.reason
            )));
        }
        self.writer.write_value(move |tx| {
            fn bind_slice_root(
                slice_root: &mut Option<String>,
                slice: &str,
                candidate: &str,
            ) -> Result<(), StoreError> {
                match slice_root.as_deref() {
                    Some(existing_root) if existing_root != candidate => {
                        Err(StoreError::InvalidInput(format!(
                            "peer slice `{slice}` root pubkey mismatch: expected {existing_root}, got {candidate}"
                        )))
                    }
                    Some(_) => Ok(()),
                    None => {
                        *slice_root = Some(candidate.to_owned());
                        Ok(())
                    }
                }
            }

            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS peer_slice_records (
                   slice_id      TEXT NOT NULL CHECK (length(slice_id) > 0),
                   record_id     TEXT NOT NULL CHECK (length(record_id) = 64),
                   record_kind   TEXT NOT NULL CHECK (record_kind IN ('node','arrow','delegation','attestation')),
                   signer_pubkey TEXT NOT NULL CHECK (length(signer_pubkey) = 64),
                   jcs_json      TEXT NOT NULL,
                   imported_at   INTEGER NOT NULL CHECK (imported_at >= 0),
                   PRIMARY KEY (slice_id, record_id)
                 ) STRICT;",
            )?;
            let now = now_ms();

            // Validate single-peer consistency across both already-stored rows for `slice` and
            // the incoming batch: every human record/attestation/delegation must belong to one
            // peer root pubkey, and every derived child record must be authorized by a non-revoked,
            // unexpired root-signed `Delegation` in this slice (replaying existing + incoming
            // root-signed attestations in chronological `(created_at, id)` order first).
            let existing_rows: Vec<(String, String, String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT record_id, record_kind, signer_pubkey, jcs_json \
                     FROM peer_slice_records WHERE slice_id = ?1",
                )?;
                let rows = stmt.query_map(params![slice], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };

            let mut slice_root: Option<String> = None;
            let mut existing_child_keys: BTreeSet<String> = BTreeSet::new();
            let mut candidate_delegations: Vec<(String, String, String, String, Option<i64>)> =
                Vec::new();

            for (record_id, kind, signer, jcs) in &existing_rows {
                if kind == "delegation" {
                    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(jcs) {
                        if let (Some(op), Some(child), Some(role)) = (
                            obj.get("operator_pubkey").and_then(Value::as_str),
                            obj.get("child_pubkey").and_then(Value::as_str),
                            obj.get("author_role").and_then(Value::as_str),
                        ) {
                            let expires_at = obj.get("expires_at").and_then(Value::as_i64);
                            bind_slice_root(&mut slice_root, &slice, op)?;
                            existing_child_keys.insert(child.to_owned());
                            candidate_delegations.push((
                                record_id.clone(),
                                op.to_owned(),
                                child.to_owned(),
                                role.to_owned(),
                                expires_at,
                            ));
                        }
                    }
                } else if kind == "attestation" {
                    bind_slice_root(&mut slice_root, &slice, signer)?;
                } else if kind == "node" {
                    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(jcs) {
                        if obj.get("author_role").and_then(Value::as_str) == Some("human") {
                            bind_slice_root(&mut slice_root, &slice, signer)?;
                        }
                    }
                }
            }
            if slice_root.is_none() {
                for (_, kind, signer, _) in &existing_rows {
                    if kind == "arrow" && !existing_child_keys.contains(signer) {
                        bind_slice_root(&mut slice_root, &slice, signer)?;
                        break;
                    }
                }
            }

            let mut incoming_child_keys: BTreeSet<String> = BTreeSet::new();
            for val in &outcome.delegations {
                let Some(obj) = val.as_object() else { continue };
                let Some(del_id) = obj.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let Some(op) = obj.get("operator_pubkey").and_then(Value::as_str) else {
                    continue;
                };
                let Some(child) = obj.get("child_pubkey").and_then(Value::as_str) else {
                    continue;
                };
                let Some(role) = obj.get("author_role").and_then(Value::as_str) else {
                    continue;
                };
                let expires_at = obj.get("expires_at").and_then(Value::as_i64);
                bind_slice_root(&mut slice_root, &slice, op)?;
                incoming_child_keys.insert(child.to_owned());
                candidate_delegations.push((
                    del_id.to_owned(),
                    op.to_owned(),
                    child.to_owned(),
                    role.to_owned(),
                    expires_at,
                ));
            }
            for val in &outcome.nodes {
                let Some(obj) = val.as_object() else { continue };
                if obj.get("author_role").and_then(Value::as_str) == Some("human") {
                    if let Some(author) = obj.get("author_pubkey").and_then(Value::as_str) {
                        bind_slice_root(&mut slice_root, &slice, author)?;
                    }
                }
            }
            for val in &outcome.attestations {
                let Some(obj) = val.as_object() else { continue };
                if let Some(author) = obj.get("author_pubkey").and_then(Value::as_str) {
                    bind_slice_root(&mut slice_root, &slice, author)?;
                }
            }
            if slice_root.is_none() {
                for val in &outcome.arrows {
                    if let Some(author) = val
                        .as_object()
                        .and_then(|o| o.get("author_pubkey"))
                        .and_then(Value::as_str)
                    {
                        if !existing_child_keys.contains(author)
                            && !incoming_child_keys.contains(author)
                        {
                            bind_slice_root(&mut slice_root, &slice, author)?;
                            break;
                        }
                    }
                }
            }

            // Validate incoming attestations belong strictly to `slice_root` before replaying them.
            for val in &outcome.attestations {
                let Some(obj) = val.as_object() else { continue };
                let author = obj
                    .get("author_pubkey")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let Some(ref root_pk) = slice_root else {
                    return Err(StoreError::InvalidInput(format!(
                        "peer slice `{slice}` cannot determine root pubkey for attestation signed by `{author}`"
                    )));
                };
                if author != root_pk.as_str() {
                    return Err(StoreError::InvalidInput(format!(
                        "peer slice `{slice}` rejected attestation signed by unrelated third party `{author}`"
                    )));
                }
            }

            // Replay all existing + incoming root-signed `attestations` in `(created_at, id)`
            // order so revoked, pruned, or expired delegations are excluded before accepting
            // any child-signed nodes or arrows.
            let mut latest_standing: BTreeMap<String, (String, Option<i64>)> = BTreeMap::new();
            if let Some(ref root_pk) = slice_root {
                let mut ordered_attestations: Vec<(i64, String, String, String, Option<i64>)> =
                    Vec::new();
                let mut push_attestation = |att_id: &str, signer: &str, obj: &Map<String, Value>| {
                    if signer != root_pk.as_str() {
                        return;
                    }
                    if obj.get("author_pubkey").and_then(Value::as_str) != Some(root_pk.as_str()) {
                        return;
                    }
                    let Some(created_at) = obj.get("created_at").and_then(Value::as_i64) else {
                        return;
                    };
                    if created_at < 0 {
                        return;
                    }
                    let Some(target_id) = obj
                        .get("target_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    else {
                        return;
                    };
                    let Some(standing) = obj.get("standing").and_then(Value::as_str) else {
                        return;
                    };
                    if !matches!(standing, "canon" | "pruned" | "revoked") {
                        return;
                    }
                    let valid_until = match obj.get("valid_until") {
                        Some(Value::Null) | None => None,
                        Some(v) => match v.as_i64() {
                            Some(ts) => Some(ts),
                            None => return,
                        },
                    };
                    ordered_attestations.push((
                        created_at,
                        att_id.to_owned(),
                        target_id.to_owned(),
                        standing.to_owned(),
                        valid_until,
                    ));
                };

                for (record_id, kind, signer, jcs) in &existing_rows {
                    if kind == "attestation" {
                        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(jcs) {
                            push_attestation(record_id, signer, &obj);
                        }
                    }
                }
                for val in &outcome.attestations {
                    if let Some(obj) = val.as_object() {
                        if let (Some(att_id), Some(author)) = (
                            obj.get("id").and_then(Value::as_str),
                            obj.get("author_pubkey").and_then(Value::as_str),
                        ) {
                            push_attestation(att_id, author, obj);
                        }
                    }
                }
                ordered_attestations.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                for (_, _, target_id, standing, valid_until) in ordered_attestations {
                    latest_standing.insert(target_id, (standing, valid_until));
                }
            }

            let mut delegated_children: BTreeMap<String, Vec<(String, Option<i64>)>> =
                BTreeMap::new();
            if let Some(ref root_pk) = slice_root {
                for (del_id, op, child, role, expires_at) in candidate_delegations {
                    if op != *root_pk || role == "human" || child == *root_pk {
                        continue;
                    }
                    let standing = latest_standing.get(&del_id);
                    if standing
                        .is_some_and(|(st, _)| matches!(st.as_str(), "pruned" | "revoked"))
                    {
                        continue;
                    }
                    let effective_exp = match (expires_at, standing.and_then(|(_, vu)| *vu)) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };
                    if effective_exp.is_some_and(|e| e <= now) {
                        continue;
                    }
                    delegated_children
                        .entry(child)
                        .or_default()
                        .push((role, effective_exp));
                }
            }

            let is_valid_delegation =
                |child_pk: &str, expected_role: Option<&str>, record_ts: i64| -> bool {
                    delegated_children.get(child_pk).is_some_and(|entries| {
                        entries.iter().any(|(d_role, exp)| {
                            expected_role.is_none_or(|r| d_role.as_str() == r)
                                && (*exp).is_none_or(|e| e > record_ts && e > now)
                        })
                    })
                };

            for val in &outcome.nodes {
                let Some(obj) = val.as_object() else { continue };
                let author = obj
                    .get("author_pubkey")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let role = obj
                    .get("author_role")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let created_at = obj
                    .get("created_at")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let Some(ref root_pk) = slice_root else {
                    return Err(StoreError::InvalidInput(format!(
                        "peer slice `{slice}` cannot accept non-human node from `{author}` without a root-signed delegation"
                    )));
                };
                if role == "human" {
                    if author != root_pk.as_str() {
                        return Err(StoreError::InvalidInput(format!(
                            "peer slice `{slice}` rejected node signed by unrelated third party `{author}`"
                        )));
                    }
                } else if !is_valid_delegation(author, Some(role), created_at) {
                    return Err(StoreError::InvalidInput(format!(
                        "peer slice `{slice}` rejected `{role}` node signed by unauthorized, revoked, or expired child key `{author}`"
                    )));
                }
            }
            for val in &outcome.arrows {
                let Some(obj) = val.as_object() else { continue };
                let author = obj
                    .get("author_pubkey")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let created_at = obj
                    .get("created_at")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let Some(ref root_pk) = slice_root else {
                    return Err(StoreError::InvalidInput(format!(
                        "peer slice `{slice}` cannot determine root pubkey for arrow signed by `{author}`"
                    )));
                };
                if author != root_pk.as_str() && !is_valid_delegation(author, None, created_at) {
                    return Err(StoreError::InvalidInput(format!(
                        "peer slice `{slice}` rejected arrow signed by unauthorized, revoked, or expired key `{author}`"
                    )));
                }
            }

            let all_records: Vec<(String, String, String, String)> = outcome
                .delegations
                .iter()
                .chain(outcome.nodes.iter())
                .chain(outcome.arrows.iter())
                .chain(outcome.attestations.iter())
                .filter_map(|val| {
                    let obj = val.as_object()?;
                    let id = obj.get("id")?.as_str()?.to_owned();
                    let kind = obj.get("record")?.as_str()?.to_owned();
                    let signer = if kind == "delegation" {
                        obj.get("operator_pubkey")?.as_str()?.to_owned()
                    } else {
                        obj.get("author_pubkey")?.as_str()?.to_owned()
                    };
                    Some((id, kind, signer, signing::canonicalize_jcs(val)))
                })
                .collect();

            let mut imported_nodes = 0usize;
            let mut imported_arrows = 0usize;
            let mut imported_delegations = 0usize;
            let mut imported_attestations = 0usize;
            let mut skipped_duplicates = 0usize;
            for (rec_id, rec_kind, signer, jcs) in all_records {
                let inserted = tx.execute(
                    "INSERT INTO peer_slice_records(slice_id, record_id, record_kind, signer_pubkey, jcs_json, imported_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                     ON CONFLICT(slice_id, record_id) DO NOTHING",
                    params![slice, rec_id, rec_kind, signer, jcs, now],
                )?;
                if inserted == 0 {
                    skipped_duplicates += 1;
                } else {
                    match rec_kind.as_str() {
                        "node" => imported_nodes += 1,
                        "arrow" => imported_arrows += 1,
                        "delegation" => imported_delegations += 1,
                        "attestation" => imported_attestations += 1,
                        _ => {}
                    }
                }
            }
            Ok(PeerImportReport {
                slice_id: slice,
                peer_pubkey: slice_root.or(outcome.peer_pubkey),
                trust: "untrusted_peer".to_owned(),
                imported_nodes,
                imported_arrows,
                imported_delegations,
                imported_attestations,
                skipped_duplicates,
            })
        })
    }

    /// Prune or restore a node (`local_meta_json.ui_state = "pruned" | "canon"`) and record a
    /// root-signed `stet.attestation.v1` standing transition without invalidating `author_sig`.
    pub fn prune_or_restore_node(
        &self,
        node_id: &str,
        restore: bool,
    ) -> Result<(Node, Attestation), StoreError> {
        let target_id = node_id.trim().to_owned();
        if target_id.is_empty() {
            return Err(StoreError::InvalidInput("node_id must not be empty".into()));
        }
        let ui_state = if restore { "canon" } else { "pruned" };
        let standing = if restore {
            AttestationStanding::Canon
        } else {
            AttestationStanding::Pruned
        };
        self.writer.write_value(move |tx| {
            let existing = node_in_tx(tx, &target_id)?
                .ok_or_else(|| StoreError::PostNotFound(target_id.clone()))?;
            if super::privacy::is_shredded_local_meta(&existing.local_meta_json) {
                return Err(StoreError::InvalidInput(
                    "cannot prune or restore a shredded scratchpad".into(),
                ));
            }
            let merged = shallow_merge_json_object(
                &existing.local_meta_json,
                &json!({"ui_state": ui_state}),
            )?;
            tx.execute(
                "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                params![merged, target_id],
            )?;
            let now = now_ms();
            let att = insert_root_attestation_in_tx(tx, &target_id, standing, None, now)?;

            // Harvest `branch_prune` DPO preference pair when pruning a non-private content node
            // that has an unpruned, non-private superseding, sibling, or parent counterpart with
            // distinct text. Never harvest `vault_only` or `off_the_record` text into `dpo_pairs`.
            let target_eff_vis = super::prompt_essay::effective_visibility_in(tx, &target_id)?;
            let target_is_private = target_eff_vis == Some(Visibility::VaultOnly)
                || super::privacy::is_off_the_record_local_meta(&existing.local_meta_json);
            if !restore
                && !target_is_private
                && matches!(
                    existing.kind,
                    NodeKind::Block
                        | NodeKind::TurnUser
                        | NodeKind::TurnAssistant
                        | NodeKind::Snapshot
                )
                && !existing.content.trim().is_empty()
            {
                let readable_pred = super::retrieval::READABLE_PREDICATE;
                let preferred: Option<(String, String, String)> = tx
                    .query_row(
                        &format!(
                            "SELECT n.id, n.content, n.local_meta_json FROM arrows a \
                             JOIN nodes n ON n.id = a.source_id \
                             JOIN node_effective_visibility ev ON ev.node_id = n.id \
                             WHERE a.target_id = ?1 AND a.type = 'supersedes' AND a.status <> 'pruned' \
                               AND {readable_pred} \
                             ORDER BY a.created_at DESC, n.id LIMIT 1"
                        ),
                        params![target_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?
                    .or(match existing.parent_id.as_deref() {
                        Some(pid) => tx
                            .query_row(
                                &format!(
                                    "SELECT n.id, n.content, n.local_meta_json FROM nodes n \
                                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                                     WHERE n.parent_id = ?1 AND n.id <> ?2 AND n.kind = ?3 \
                                       AND {readable_pred} \
                                     ORDER BY n.created_at DESC, n.id LIMIT 1"
                                ),
                                params![pid, target_id, existing.kind.as_str()],
                                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                            )
                            .optional()?
                            .or(tx
                                .query_row(
                                    &format!(
                                        "SELECT n.id, n.content, n.local_meta_json FROM nodes n \
                                         JOIN node_effective_visibility ev ON ev.node_id = n.id \
                                         WHERE n.id = ?1 AND {readable_pred}"
                                    ),
                                    params![pid],
                                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                                )
                                .optional()?),
                        None => None,
                    });

                if let Some((pref_node_id, pref_text, pref_local_meta)) = preferred {
                    let pref_eff_vis =
                        super::prompt_essay::effective_visibility_in(tx, &pref_node_id)?;
                    let pref_is_private = pref_eff_vis == Some(Visibility::VaultOnly)
                        || super::privacy::is_off_the_record_local_meta(&pref_local_meta);
                    let pref_trimmed = pref_text.trim();
                    let rej_trimmed = existing.content.trim();
                    if !pref_is_private && !pref_trimmed.is_empty() && pref_trimmed != rej_trimmed {
                        let dpo_id = schema::sha256_hex(
                            format!("dpo:branch_prune:{target_id}:{pref_node_id}").as_bytes(),
                        );
                        tx.execute(
                            "INSERT INTO dpo_pairs(id, meme_or_node_id, prompt_context, \
                                                   preferred_text, rejected_text, signal_source, \
                                                   weight, created_at) \
                             VALUES (?1, ?2, ?3, ?4, ?5, 'branch_prune', 1.0, ?6) \
                             ON CONFLICT(id) DO NOTHING",
                            params![
                                dpo_id,
                                pref_node_id,
                                format!("branch_prune:{target_id}"),
                                pref_trimmed,
                                rej_trimmed,
                                now
                            ],
                        )?;
                    }
                }
            }

            let updated = node_in_tx(tx, &target_id)?
                .ok_or_else(|| StoreError::Internal("updated node vanished".into()))?;
            Ok((updated, att))
        })
    }

    /// Promote any `staged` nodes whose `publish_after <= as_of_ms` to `public`.
    pub fn promote_due_staged_nodes(&self, as_of_ms: Option<i64>) -> Result<usize, StoreError> {
        let cutoff = as_of_ms.unwrap_or_else(now_ms);
        self.writer
            .write_value(move |tx| promote_due_staged_nodes_in_tx(tx, cutoff))
    }

    /// Deterministically promote recurring `#meme` pairs (`>= 3` distinct contexts) into `motif` hubs.
    pub fn promote_motifs(&self) -> Result<Vec<String>, StoreError> {
        self.writer
            .write_value(move |tx| promote_recurring_motifs_in_tx(tx, now_ms()))
    }

    /// Atomic per-document Markdown ingestion batch: inserts the root essay block, all child
    /// blocks, `structural.contains` arrows, and L2.5 `autowire` links inside a single SQLCipher
    /// writer transaction (1 `fsync` per document instead of `3 * N` `fsync`s).
    pub fn ingest_markdown_document_atomic(
        &self,
        doc_node: NewNode,
        doc_local_meta: String,
        blocks: Vec<(NewNode, String, i64, usize)>,
    ) -> Result<(String, usize, usize, usize, usize, usize), StoreError> {
        self.writer.write_value(move |tx| {
            let now = now_ms();
            let (root_pubkey, _) = root_seed(tx)?;
            let mut ingested_nodes = 0usize;
            let mut ingested_arrows = 0usize;
            let mut skipped_duplicates = 0usize;
            let mut autowired_memes = 0usize;
            let mut autowired_arrows = 0usize;

            let insert_idem = |tx: &Transaction<'_>,
                               mut input: NewNode,
                               local_meta: &str|
             -> Result<(String, bool), StoreError> {
                input.id.clear();
                let author_role = super::author_role_in_tx(tx, &input.author_pubkey)?;
                let canonical = canonical_heads(&input.heads);
                let base = json!({
                    "head_hash": canonical.head_hash,
                    "heads": canonical.heads,
                });
                let merged_meta = super::merge_meta(base, input.meta_json.as_deref())?;
                let expected_id = signing::compute_node_id(&input, author_role, &merged_meta);
                if node_in_tx(tx, &expected_id)?.is_some() {
                    return Ok((expected_id, false));
                }
                let inserted_id = insert_node_with_local_meta_in_tx(tx, &input, local_meta)?;
                Ok((inserted_id, true))
            };

            let mut inserted_for_autowire = Vec::with_capacity(blocks.len() + 1);
            let (doc_id, doc_inserted) = insert_idem(tx, doc_node, &doc_local_meta)?;
            if doc_inserted {
                ingested_nodes += 1;
                inserted_for_autowire.push(doc_id.clone());
            } else {
                skipped_duplicates += 1;
            }

            for (mut blk_node, blk_local_meta, ts, ordinal) in blocks {
                blk_node.parent_id = Some(doc_id.clone());
                let (blk_id, blk_inserted) = insert_idem(tx, blk_node, &blk_local_meta)?;
                if blk_inserted {
                    ingested_nodes += 1;
                    inserted_for_autowire.push(blk_id.clone());
                } else {
                    skipped_duplicates += 1;
                }

                let rationale = format!("markdown block #{ordinal}");
                let arrow_input = NewArrow {
                    id: String::new(),
                    source_id: doc_id.clone(),
                    target_id: blk_id,
                    role: ArrowRole::Structural,
                    arrow_type: ArrowType::Contains,
                    author_pubkey: root_pubkey.clone(),
                    status: ArrowStatus::Canon,
                    rationale: Some(rationale.clone()),
                    meta_json: None,
                    valid_from: ts,
                    valid_until: None,
                    created_at: ts,
                };
                let merged_arrow_meta = super::merge_meta(json!({ "rationale": rationale }), None)?;
                let expected_aid = signing::compute_arrow_id(&arrow_input, &merged_arrow_meta);
                if arrow_in_tx(tx, &expected_aid)?.is_some() {
                    skipped_duplicates += 1;
                } else {
                    let aid = insert_arrow_returning_id_in_tx(tx, &arrow_input)?;
                    insert_root_attestation_in_tx(tx, &aid, AttestationStanding::Canon, None, ts)?;
                    upsert_witness_if_source_node_in_tx(tx, &doc_id, &aid, true, ts)?;
                    ingested_arrows += 1;
                }
            }

            for auto in
                super::autowire::autowire_nodes_batch_in_tx(tx, &inserted_for_autowire, now)?
            {
                autowired_memes += auto.minted_memes + auto.reused_memes;
                autowired_arrows += auto.created_arrows;
            }

            Ok((
                doc_id,
                ingested_nodes,
                ingested_arrows,
                skipped_duplicates,
                autowired_memes,
                autowired_arrows,
            ))
        })
    }

    /// Content-addressed idempotent node insertion for `stet ingest`: computes the 64-hex RFC 8785
    /// JCS content ID; if already present, returns `(id, false)` without error; otherwise signs
    /// and inserts the node, returning `(id, true)`.
    pub fn insert_content_node_idempotent(
        &self,
        mut input: NewNode,
        local_meta_json: String,
    ) -> Result<(String, bool), StoreError> {
        self.writer.write_value(move |tx| {
            input.id.clear();
            let author_role = super::author_role_in_tx(tx, &input.author_pubkey)?;
            let canonical = canonical_heads(&input.heads);
            let base = json!({
                "head_hash": canonical.head_hash,
                "heads": canonical.heads,
            });
            let merged_meta = super::merge_meta(base, input.meta_json.as_deref())?;
            let expected_id = signing::compute_node_id(&input, author_role, &merged_meta);
            if node_in_tx(tx, &expected_id)?.is_some() {
                return Ok((expected_id, false));
            }
            let inserted_id = insert_node_with_local_meta_in_tx(tx, &input, &local_meta_json)?;
            Ok((inserted_id, true))
        })
    }
}

fn public_arrow_closure(
    arrows: &[Arrow],
    public_nodes: &BTreeMap<String, Node>,
) -> BTreeSet<String> {
    let mut candidates: BTreeMap<String, (String, String)> = arrows
        .iter()
        .map(|a| (a.id.clone(), (a.source_id.clone(), a.target_id.clone())))
        .collect();
    loop {
        let ids: BTreeSet<String> = candidates.keys().cloned().collect();
        let before = candidates.len();
        candidates.retain(|id, (source, target)| {
            id != source
                && id != target
                && (public_nodes.contains_key(source) || ids.contains(source))
                && (public_nodes.contains_key(target) || ids.contains(target))
        });
        if candidates.len() == before {
            break;
        }
    }
    candidates.into_keys().collect()
}

/// Outcome of `import_peer_jsonl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerImportReport {
    pub slice_id: String,
    pub peer_pubkey: Option<String>,
    pub trust: String,
    pub imported_nodes: usize,
    pub imported_arrows: usize,
    pub imported_delegations: usize,
    pub imported_attestations: usize,
    pub skipped_duplicates: usize,
}

pub(crate) fn export_jsonl_in_conn(
    conn: &Connection,
    include_staged: bool,
) -> Result<ExportJsonlOutcome, StoreError> {
    let (author_pubkey, _) = root_seed(conn)?;
    let vis_clause = if include_staged {
        "ev.effective_visibility IN ('public', 'staged')"
    } else {
        "ev.effective_visibility = 'public'"
    };
    let sql = format!(
        "SELECT n.id, n.kind, n.author_pubkey, n.author_role, n.parent_id, n.span_start, \
                n.span_end, n.content, n.visibility, n.publish_after, n.meta_json, n.created_at, \
                n.author_sig, n.local_meta_json \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE {vis_clause} \
           AND COALESCE(json_extract(n.meta_json, '$.snapshot_role'), '') <> 'l2_burst' \
           AND {} \
         ORDER BY n.created_at, n.id",
        super::retrieval::READABLE_PREDICATE
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], row_to_node)?;
    let mut public_nodes: BTreeMap<String, Node> = BTreeMap::new();
    let mut ordered_nodes: Vec<Node> = Vec::new();
    for row in rows {
        let node = row?;
        if node.author_sig.is_some() && node.id == hex::encode(signing::node_digest(&node)) {
            public_nodes.insert(node.id.clone(), node.clone());
            ordered_nodes.push(node);
        }
    }

    let candidate_arrows: Vec<Arrow> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT {ARROW_COLUMNS} FROM arrows a \
             WHERE a.status <> 'pruned' AND a.author_sig IS NOT NULL \
               AND NOT EXISTS (SELECT 1 FROM v8_inbox_markers m WHERE m.arrow_id = a.id) \
             ORDER BY a.created_at, a.id"
        ))?;
        let rows = stmt.query_map([], row_to_arrow)?;
        let mut list = Vec::new();
        for row in rows {
            let mut arrow = row?;
            let current_id = hex::encode(signing::arrow_digest(&arrow));
            if arrow.id == current_id {
                list.push(arrow);
            } else if signing::verify_arrow_signature(&arrow) {
                // Locally mutated edge with valid refreshed signature over its live fields:
                // emit under its canonical content-addressed JCS ID for wire verification.
                arrow.id = current_id;
                list.push(arrow);
            }
        }
        list
    };
    let keep_arrow_ids = public_arrow_closure(&candidate_arrows, &public_nodes);
    let ordered_arrows: Vec<Arrow> = candidate_arrows
        .into_iter()
        .filter(|a| keep_arrow_ids.contains(&a.id))
        .collect();

    let mut public_authors: BTreeSet<String> = BTreeSet::new();
    let mut public_targets: BTreeSet<String> = BTreeSet::new();
    for node in &ordered_nodes {
        public_authors.insert(node.author_pubkey.clone());
        public_targets.insert(node.id.clone());
    }
    for arrow in &ordered_arrows {
        public_authors.insert(arrow.author_pubkey.clone());
        public_targets.insert(arrow.id.clone());
    }

    let delegations: Vec<Delegation> = {
        let mut stmt = conn.prepare(
            "SELECT id, operator_pubkey, child_pubkey, author_role, label, created_at, \
                    expires_at, author_sig \
             FROM delegations ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Delegation {
                id: row.get(0)?,
                operator_pubkey: row.get(1)?,
                child_pubkey: row.get(2)?,
                author_role: AuthorRole::from_stored(&row.get::<_, String>(3)?)
                    .map_err(stored_err)?,
                label: row.get(4)?,
                created_at: row.get(5)?,
                expires_at: row.get(6)?,
                author_sig: hex::encode(row.get::<_, Vec<u8>>(7)?),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|d| public_authors.contains(&d.child_pubkey))
            .collect()
    };

    let attestations: Vec<Attestation> = {
        let mut stmt = conn.prepare(
            "SELECT id, target_id, author_pubkey, standing, valid_until, created_at, author_sig \
             FROM attestations ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Attestation {
                id: row.get(0)?,
                target_id: row.get(1)?,
                author_pubkey: row.get(2)?,
                standing: AttestationStanding::from_stored(&row.get::<_, String>(3)?)
                    .map_err(stored_err)?,
                valid_until: row.get(4)?,
                created_at: row.get(5)?,
                author_sig: hex::encode(row.get::<_, Vec<u8>>(6)?),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|a| public_targets.contains(&a.target_id))
            .collect()
    };

    let mut records: Vec<Value> = Vec::with_capacity(
        delegations.len() + ordered_nodes.len() + ordered_arrows.len() + attestations.len(),
    );
    let mut lines: Vec<String> = Vec::with_capacity(records.capacity());

    for d in &delegations {
        let mut obj = signing::unsigned_delegation_payload(
            &d.operator_pubkey,
            &d.child_pubkey,
            d.author_role,
            &d.label,
            d.created_at,
            d.expires_at,
        );
        if let Value::Object(ref mut map) = obj {
            map.insert("id".into(), Value::String(d.id.clone()));
            map.insert("sig".into(), Value::String(d.author_sig.clone()));
        }
        lines.push(signing::canonicalize_jcs(&obj));
        records.push(obj);
    }

    for n in &ordered_nodes {
        let sig = n.author_sig.clone().unwrap_or_default();
        let mut obj = signing::unsigned_node_payload(
            n.kind,
            &n.author_pubkey,
            n.author_role,
            n.parent_id.as_deref(),
            n.span_start.zip(n.span_end),
            &n.content,
            &n.meta_json,
            n.created_at,
        );
        if let Value::Object(ref mut map) = obj {
            map.insert("id".into(), Value::String(n.id.clone()));
            map.insert("sig".into(), Value::String(sig));
        }
        lines.push(signing::canonicalize_jcs(&obj));
        records.push(obj);
    }

    for a in &ordered_arrows {
        let sig = a.author_sig.clone().unwrap_or_default();
        let mut obj = signing::unsigned_arrow_payload(
            &a.source_id,
            &a.target_id,
            a.role,
            &a.arrow_type,
            &a.author_pubkey,
            a.valid_from,
            &a.meta_json,
            a.created_at,
        );
        if let Value::Object(ref mut map) = obj {
            map.insert("id".into(), Value::String(a.id.clone()));
            map.insert("sig".into(), Value::String(sig));
        }
        lines.push(signing::canonicalize_jcs(&obj));
        records.push(obj);
    }

    for att in &attestations {
        let mut obj = signing::unsigned_attestation_payload(
            &att.target_id,
            &att.author_pubkey,
            att.standing,
            att.valid_until,
            att.created_at,
        );
        if let Value::Object(ref mut map) = obj {
            map.insert("id".into(), Value::String(att.id.clone()));
            map.insert("sig".into(), Value::String(att.author_sig.clone()));
        }
        lines.push(signing::canonicalize_jcs(&obj));
        records.push(obj);
    }

    Ok(ExportJsonlOutcome {
        author_pubkey,
        record_count: records.len(),
        public_node_count: ordered_nodes.len(),
        jsonl: lines.join("\n"),
        records,
    })
}

fn verify_jsonl_stream(jsonl: &str) -> ImportJsonlOutcome {
    let mut peer_pubkey: Option<String> = None;
    let mut verified_count = 0usize;
    let mut invalid_lines = Vec::new();
    let mut nodes = Vec::new();
    let mut arrows = Vec::new();
    let mut delegations = Vec::new();
    let mut attestations = Vec::new();

    for (idx, raw_line) in jsonl.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = match serde_json::from_str(trimmed) {
            Ok(val) => val,
            Err(err) => {
                invalid_lines.push(InvalidJsonlLine {
                    line: line_no,
                    reason: format!("invalid JSON: {err}"),
                });
                continue;
            }
        };
        let Some(obj) = parsed.as_object() else {
            invalid_lines.push(InvalidJsonlLine {
                line: line_no,
                reason: "record must be a JSON object".into(),
            });
            continue;
        };
        if let Err(reason) = verify_one_wire_object(obj) {
            invalid_lines.push(InvalidJsonlLine {
                line: line_no,
                reason,
            });
            continue;
        }

        let record_kind = obj.get("record").and_then(Value::as_str).unwrap_or("");
        match record_kind {
            "delegation" => {
                if peer_pubkey.is_none() {
                    peer_pubkey = obj
                        .get("operator_pubkey")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                delegations.push(parsed);
            }
            "node" => {
                if peer_pubkey.is_none() {
                    peer_pubkey = obj
                        .get("author_pubkey")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                nodes.push(parsed);
            }
            "arrow" => {
                if peer_pubkey.is_none() {
                    peer_pubkey = obj
                        .get("author_pubkey")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                arrows.push(parsed);
            }
            "attestation" => {
                if peer_pubkey.is_none() {
                    peer_pubkey = obj
                        .get("author_pubkey")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                attestations.push(parsed);
            }
            _ => {}
        }
        verified_count += 1;
    }

    ImportJsonlOutcome {
        peer_pubkey,
        verified_count,
        invalid_lines,
        nodes,
        arrows,
        delegations,
        attestations,
        trust: "untrusted_peer".to_owned(),
    }
}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Verify a single `stet-core/v1` wire JSON [`Value`] (`node`, `arrow`, `delegation`, `attestation`).
pub fn verify_wire_record(value: &Value) -> Result<(), String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "record must be a JSON object".to_owned())?;
    verify_one_wire_object(obj)
}

fn verify_one_wire_object(obj: &Map<String, Value>) -> Result<(), String> {
    if obj.get("v").and_then(Value::as_i64) != Some(1) {
        return Err("unsupported or missing protocol version `v` (expected 1)".into());
    }
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| is_lower_hex(s, 64))
        .ok_or_else(|| "id must be 64 lowercase hex characters".to_owned())?;
    let sig = obj
        .get("sig")
        .and_then(Value::as_str)
        .filter(|s| is_lower_hex(s, 128))
        .ok_or_else(|| "sig must be 128 lowercase hex characters".to_owned())?;
    let record = obj
        .get("record")
        .and_then(Value::as_str)
        .ok_or_else(|| "record field is required".to_owned())?;

    let mut unsigned = obj.clone();
    unsigned.remove("id");
    unsigned.remove("sig");

    let require_exact_keys = |expected: &[&str]| -> Result<(), String> {
        for key in unsigned.keys() {
            if !expected.contains(&key.as_str()) {
                return Err(format!("unexpected field `{key}` in `{record}` record"));
            }
        }
        for key in expected {
            if !unsigned.contains_key(*key) {
                return Err(format!(
                    "missing required field `{key}` in `{record}` record"
                ));
            }
        }
        Ok(())
    };

    let (domain_tag, signer_pubkey) = match record {
        "node" => {
            require_exact_keys(&[
                "author_pubkey",
                "author_role",
                "content",
                "created_at",
                "kind",
                "meta",
                "parent_id",
                "record",
                "span",
                "v",
            ])?;
            let pubkey = unsigned
                .get("author_pubkey")
                .and_then(Value::as_str)
                .filter(|s| is_lower_hex(s, 64))
                .ok_or("node.author_pubkey must be 64 lowercase hex")?;
            let kind = unsigned
                .get("kind")
                .and_then(Value::as_str)
                .ok_or("node.kind must be a string")?;
            if NodeKind::parse(kind).is_none() {
                return Err(format!("unknown node kind `{kind}`"));
            }
            let role = unsigned
                .get("author_role")
                .and_then(Value::as_str)
                .ok_or("node.author_role must be a string")?;
            if AuthorRole::parse(role).is_none() {
                return Err(format!("unknown author_role `{role}`"));
            }
            if !unsigned.get("content").is_some_and(Value::is_string) {
                return Err("node.content must be a string".into());
            }
            if !unsigned.get("meta").is_some_and(Value::is_object) {
                return Err("node.meta must be a JSON object".into());
            }
            if unsigned
                .get("created_at")
                .and_then(Value::as_i64)
                .is_none_or(|t| t < 0)
            {
                return Err("node.created_at must be a non-negative integer".into());
            }
            match unsigned.get("parent_id") {
                Some(Value::Null) => {}
                Some(Value::String(s)) if !s.trim().is_empty() => {}
                _ => return Err("node.parent_id must be null or a non-empty string".into()),
            }
            match unsigned.get("span") {
                Some(Value::Null) => {}
                Some(Value::Array(arr)) if arr.len() == 2 => {
                    let s = arr[0].as_i64().ok_or("span[0] must be integer")?;
                    let e = arr[1].as_i64().ok_or("span[1] must be integer")?;
                    if s < 0 || e <= s {
                        return Err("span must satisfy 0 <= start < end".into());
                    }
                }
                _ => return Err("node.span must be null or [start, end]".into()),
            }
            (signing::DOMAIN_NODE_V1, pubkey.to_owned())
        }
        "arrow" => {
            require_exact_keys(&[
                "author_pubkey",
                "created_at",
                "meta",
                "record",
                "role",
                "source_id",
                "target_id",
                "type",
                "v",
                "valid_from",
            ])?;
            let pubkey = unsigned
                .get("author_pubkey")
                .and_then(Value::as_str)
                .filter(|s| is_lower_hex(s, 64))
                .ok_or("arrow.author_pubkey must be 64 lowercase hex")?;
            let role_str = unsigned
                .get("role")
                .and_then(Value::as_str)
                .ok_or("arrow.role must be a string")?;
            let role =
                ArrowRole::parse(role_str).ok_or_else(|| format!("unknown role `{role_str}`"))?;
            let type_str = unsigned
                .get("type")
                .and_then(Value::as_str)
                .ok_or("arrow.type must be a string")?;
            let arrow_type = ArrowType::parse(type_str)
                .ok_or_else(|| format!("unknown arrow type `{type_str}`"))?;
            if arrow_type.role() != Some(role) {
                return Err(format!(
                    "arrow type `{type_str}` not valid under `{role_str}`"
                ));
            }
            for endpoint in ["source_id", "target_id"] {
                if unsigned
                    .get(endpoint)
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
                {
                    return Err(format!("arrow.{endpoint} must be a non-empty string"));
                }
            }
            if !unsigned.get("meta").is_some_and(Value::is_object) {
                return Err("arrow.meta must be a JSON object".into());
            }
            if unsigned.get("valid_from").and_then(Value::as_i64).is_none() {
                return Err("arrow.valid_from must be an integer".into());
            }
            if unsigned
                .get("created_at")
                .and_then(Value::as_i64)
                .is_none_or(|t| t < 0)
            {
                return Err("arrow.created_at must be a non-negative integer".into());
            }
            (signing::DOMAIN_ARROW_V1, pubkey.to_owned())
        }
        "delegation" => {
            require_exact_keys(&[
                "author_role",
                "child_pubkey",
                "created_at",
                "expires_at",
                "label",
                "operator_pubkey",
                "record",
                "v",
            ])?;
            let operator = unsigned
                .get("operator_pubkey")
                .and_then(Value::as_str)
                .filter(|s| is_lower_hex(s, 64))
                .ok_or("delegation.operator_pubkey must be 64 lowercase hex")?;
            if !unsigned
                .get("child_pubkey")
                .and_then(Value::as_str)
                .is_some_and(|s| is_lower_hex(s, 64))
            {
                return Err("delegation.child_pubkey must be 64 lowercase hex".into());
            }
            let role = unsigned
                .get("author_role")
                .and_then(Value::as_str)
                .and_then(AuthorRole::parse)
                .ok_or("delegation.author_role invalid")?;
            if role == AuthorRole::Human {
                return Err("delegation.author_role cannot be `human`".into());
            }
            if unsigned
                .get("label")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty())
            {
                return Err("delegation.label must be a non-empty string".into());
            }
            if unsigned
                .get("created_at")
                .and_then(Value::as_i64)
                .is_none_or(|t| t < 0)
            {
                return Err("delegation.created_at must be a non-negative integer".into());
            }
            match unsigned.get("expires_at") {
                Some(Value::Null) => {}
                Some(v) if v.as_i64().is_some() => {}
                _ => return Err("delegation.expires_at must be null or integer".into()),
            }
            (signing::DOMAIN_DELEGATION_V1, operator.to_owned())
        }
        "attestation" => {
            require_exact_keys(&[
                "author_pubkey",
                "created_at",
                "record",
                "standing",
                "target_id",
                "v",
                "valid_until",
            ])?;
            let pubkey = unsigned
                .get("author_pubkey")
                .and_then(Value::as_str)
                .filter(|s| is_lower_hex(s, 64))
                .ok_or("attestation.author_pubkey must be 64 lowercase hex")?;
            if unsigned
                .get("target_id")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty())
            {
                return Err("attestation.target_id must be a non-empty string".into());
            }
            let standing = unsigned
                .get("standing")
                .and_then(Value::as_str)
                .ok_or("attestation.standing must be a string")?;
            if AttestationStanding::parse(standing).is_none() {
                return Err(format!("unknown attestation standing `{standing}`"));
            }
            if unsigned
                .get("created_at")
                .and_then(Value::as_i64)
                .is_none_or(|t| t < 0)
            {
                return Err("attestation.created_at must be a non-negative integer".into());
            }
            match unsigned.get("valid_until") {
                Some(Value::Null) => {}
                Some(v) if v.as_i64().is_some() => {}
                _ => return Err("attestation.valid_until must be null or integer".into()),
            }
            (signing::DOMAIN_ATTESTATION_V1, pubkey.to_owned())
        }
        other => return Err(format!("unknown record kind `{other}`")),
    };

    let digest = signing::domain_content_id(domain_tag, &Value::Object(unsigned));
    let expected_id = hex::encode(digest);
    if id != expected_id {
        return Err(format!(
            "content-addressed id mismatch: got {id}, expected {expected_id}"
        ));
    }
    if !signing::verify_hex(&signer_pubkey, sig, &digest) {
        return Err(format!(
            "BIP-340 signature verification failed against {signer_pubkey}"
        ));
    }
    Ok(())
}
