//! Deterministic Pre-Settle & Auto-Publish Gate (`preview_settle_edition` & `publish_after` Hold,
//! `SPEC.md` §6.2, `WP-U5`).
//!
//! Runs purely in Rust (zero LLM, zero network) before `settle_edition` and before background
//! `staged -> public` promotion at `publish_after`:
//! 1. **Attribution Disclosure:** Enumerates `live_projections` blocks still in `agent_blocks` that
//!    will settle under `human_accepted_ai` (`stet:composition:<model>`) instead of `human` `traced`.
//! 2. **Pinned `taste_rules` Lint:** Deterministic checks for machine-verifiable active rules
//!    (em-dashes, semicolons, sentence word caps, and quoted banned/required phrases).
//! 3. **Active Canon Contradiction Check:** Surfaces unretired canon blocks colliding on `#meme`s
//!    that carry active `associative.contradicts` arrows.
//! 4. **Private Anchor Hold (`vault_only_collision_hold`, Fail-Closed):** Flags `[stet_ref]`,
//!    `stet://`, `#tag`, or `[[wikilink]]` anchors whose only prior witnesses are `vault_only`, and
//!    holds automatic `publish_after -> public` promotion until explicit human confirmation.

use std::collections::BTreeSet;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::StoreError;

use super::autowire::{extract_autowire_signals, strip_code_regions};
use super::model::{LiveProjection, ProjectionKind, Visibility};
use super::prompt_essay::read_agent_provenance_map;
use super::protocol::read_agent_blocks_from_local_meta;
use super::{stored_err, Vault};

/// Input to `preview_settle_edition` (`SPEC.md` §6.2).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewSettleRequest {
    pub doc_id: String,
}

/// One unreclaimed foreground AI block in `live_projections`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingAgentBlock {
    pub block_id: String,
    pub ordinal: i64,
    pub actor_label: String,
    pub model: Option<String>,
    pub excerpt: String,
}

/// One deterministic violation of an active pinned `taste_rules` row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasteRuleViolation {
    pub rule_id: String,
    pub polarity: String,
    pub instruction: String,
    pub block_id: String,
    pub detail: String,
}

/// One active `associative.contradicts` collision touching a shared `#meme` hub.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonCollisionWarning {
    pub block_id: String,
    pub meme_id: String,
    pub meme_label: String,
    pub arrow_id: String,
    pub conflicting_node_id: String,
    pub conflicting_excerpt: String,
}

/// Local-only warning when a non-`vault_only` draft references an anchor witnessed exclusively in
/// `vault_only` nodes (never exposed over `stet-mcp`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultOnlyCollision {
    pub block_id: String,
    pub anchor_kind: String,
    pub anchor_label: String,
}

/// Result of `preview_settle_edition` (`SPEC.md` §6.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewSettleOutcome {
    pub doc_id: String,
    pub effective_visibility: Visibility,
    pub off_the_record: bool,
    pub total_live_blocks: usize,
    pub human_traced_blocks: usize,
    pub agent_blocks_pending: Vec<PendingAgentBlock>,
    pub rule_violations: Vec<TasteRuleViolation>,
    pub canon_collisions: Vec<CanonCollisionWarning>,
    pub vault_only_collisions: Vec<VaultOnlyCollision>,
    pub blocking_public_hold: bool,
}

fn short_excerpt(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let prefix: String = trimmed.chars().take(max_chars).collect();
    format!("{prefix}…")
}

fn extract_quoted_phrases(instruction: &str) -> Vec<String> {
    let mut out = Vec::new();
    for quote in ['"', '\'', '“'] {
        let close = if quote == '“' { '”' } else { quote };
        let mut rest = instruction;
        while let Some(start) = rest.find(quote) {
            let after = &rest[start + quote.len_utf8()..];
            let Some(end) = after.find(close) else {
                break;
            };
            let phrase = after[..end].trim().to_lowercase();
            if phrase.len() >= 2 && !out.contains(&phrase) {
                out.push(phrase);
            }
            rest = &after[end + close.len_utf8()..];
        }
    }
    out
}

fn parse_max_words_cap(lower_instruction: &str) -> Option<usize> {
    // Match explicit patterns like "max 20 words", "under 25 words", "<= 18 words", or default 30
    // when the rule specifies "short sentences".
    let tokens: Vec<&str> = lower_instruction.split_whitespace().collect();
    for win in tokens.windows(2) {
        if win[1].starts_with("word") {
            let digits: String = win[0].chars().filter(char::is_ascii_digit).collect();
            if let Ok(n) = digits.parse::<usize>() {
                if (3..=200).contains(&n) {
                    return Some(n);
                }
            }
        }
    }
    if lower_instruction.contains("short sentence") {
        return Some(28);
    }
    None
}

/// Deterministic zero-LLM lint of one prose block against one pinned `taste_rules` row.
pub fn evaluate_pinned_rule_on_block(
    rule_id: &str,
    polarity: &str,
    instruction: &str,
    block_id: &str,
    content: &str,
) -> Vec<TasteRuleViolation> {
    let prose = strip_code_regions(content);
    if prose.trim().is_empty() {
        return Vec::new();
    }
    let lower_instr = instruction.trim().to_lowercase();
    let lower_pol = polarity.trim().to_lowercase();
    let is_negative_rule = matches!(lower_pol.as_str(), "avoid" | "negative" | "ban" | "never")
        || lower_instr.contains("avoid ")
        || lower_instr.contains("no ")
        || lower_instr.contains("never ")
        || lower_instr.contains("ban ")
        || lower_instr.contains("do not ")
        || lower_instr.contains("don't ");

    let mut out = Vec::new();

    // 1. Em-dash check (`—` or `--`).
    if is_negative_rule
        && (lower_instr.contains("em dash")
            || lower_instr.contains("em-dash")
            || lower_instr.contains('—'))
        && (prose.contains('—') || prose.contains(" -- "))
    {
        out.push(TasteRuleViolation {
            rule_id: rule_id.to_owned(),
            polarity: polarity.to_owned(),
            instruction: instruction.to_owned(),
            block_id: block_id.to_owned(),
            detail: "contains em-dash (`—` / `--`)".into(),
        });
    }

    // 2. Semicolon check (`;`).
    if is_negative_rule && lower_instr.contains("semicolon") && prose.contains(';') {
        out.push(TasteRuleViolation {
            rule_id: rule_id.to_owned(),
            polarity: polarity.to_owned(),
            instruction: instruction.to_owned(),
            block_id: block_id.to_owned(),
            detail: "contains semicolon (`;`)".into(),
        });
    }

    // 3. Sentence word-count ceiling.
    if !is_negative_rule || lower_instr.contains("short sentence") || lower_instr.contains("max ") {
        if let Some(max_words) = parse_max_words_cap(&lower_instr) {
            for sentence in prose.split(['.', '!', '?']) {
                let count = sentence.split_whitespace().count();
                if count > max_words {
                    out.push(TasteRuleViolation {
                        rule_id: rule_id.to_owned(),
                        polarity: polarity.to_owned(),
                        instruction: instruction.to_owned(),
                        block_id: block_id.to_owned(),
                        detail: format!(
                            "sentence has {count} words (pinned rule ceiling: {max_words})"
                        ),
                    });
                    break;
                }
            }
        }
    }

    // 4. Quoted banned phrase check.
    if is_negative_rule {
        let lower_prose = prose.to_lowercase();
        for phrase in extract_quoted_phrases(instruction) {
            if lower_prose.contains(&phrase) {
                out.push(TasteRuleViolation {
                    rule_id: rule_id.to_owned(),
                    polarity: polarity.to_owned(),
                    instruction: instruction.to_owned(),
                    block_id: block_id.to_owned(),
                    detail: format!("contains banned phrase `{phrase}`"),
                });
            }
        }
    }

    out
}

/// Detect any `[stet_ref]`, `stet://`, `#tag`, or `[[wikilink]]` anchors in `content` that collide
/// exclusively with `vault_only` nodes/witnesses.
pub(crate) fn detect_vault_only_collisions_in_conn(
    conn: &Connection,
    block_id: &str,
    content: &str,
) -> Result<Vec<VaultOnlyCollision>, StoreError> {
    let signals = extract_autowire_signals(content);
    let mut collisions = Vec::new();
    let mut seen = BTreeSet::new();

    let mut direct_ids = Vec::new();
    for r in &signals.stet_refs {
        if !r.doc_id.trim().is_empty() {
            direct_ids.push(r.doc_id.clone());
        }
        if let Some(bid) = &r.block_id {
            if !bid.trim().is_empty() {
                direct_ids.push(bid.clone());
            }
        }
    }
    direct_ids.extend(signals.stet_uris.iter().cloned());

    for tid in direct_ids {
        if tid == block_id || !seen.insert(format!("ref:{tid}")) {
            continue;
        }
        let vis: Option<String> = conn
            .query_row(
                "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
                params![tid],
                |r| r.get(0),
            )
            .optional()?;
        if vis.as_deref() == Some("vault_only") {
            collisions.push(VaultOnlyCollision {
                block_id: block_id.to_owned(),
                anchor_kind: "node_ref".into(),
                anchor_label: tid,
            });
        }
    }

    let mut vault_only_text_memes: Option<BTreeSet<String>> = None;

    for label in &signals.explicit_memes {
        if !seen.insert(format!("meme:{label}")) {
            continue;
        }
        let meme_row: Option<(String, String)> = conn
            .query_row(
                "SELECT m.id, ev.effective_visibility \
                 FROM nodes m \
                 JOIN node_effective_visibility ev ON ev.node_id = m.id \
                 WHERE m.kind = 'meme' AND LOWER(TRIM(m.content)) = ?1 \
                   AND COALESCE(json_extract(m.meta_json, '$.ui_state'), '') <> 'pruned' \
                   AND COALESCE(json_extract(m.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                 ORDER BY m.created_at, m.id LIMIT 1",
                params![label],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        let (mut private_cnt, public_cnt): (i64, i64) = match meme_row {
            Some((mid, meme_vis)) => {
                // Exclude the candidate node itself (`a.source_id <> ?2`) and require a genuine
                // `public` witness (`ev.effective_visibility = 'public'`) so an autowired `staged`
                // node can never count as its own public witness and bypass `vault_only_collision_hold`.
                let (mut p_cnt, pub_cnt): (i64, i64) = conn.query_row(
                    "SELECT \
                       COALESCE(SUM(CASE WHEN ev.effective_visibility = 'vault_only' THEN 1 ELSE 0 END), 0), \
                       COALESCE(SUM(CASE WHEN ev.effective_visibility = 'public' THEN 1 ELSE 0 END), 0) \
                     FROM arrows a \
                     JOIN node_effective_visibility ev ON ev.node_id = a.source_id \
                     WHERE a.target_id = ?1 AND a.source_id <> ?2 \
                       AND a.role = 'associative' AND a.type = 'tagged_with' \
                       AND a.status <> 'pruned' AND a.valid_until IS NULL",
                    params![mid, block_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                if meme_vis == "vault_only" {
                    p_cnt += 1;
                }
                (p_cnt, pub_cnt)
            }
            None => (0, 0),
        };

        // Because `vault_only` nodes do not mint public `#meme` hubs during L2.5 autowire, also
        // check explicit `#tag` / `[[wikilink]]` anchors directly in unpruned `vault_only` content
        // nodes whenever no `public` witness exists.
        if public_cnt == 0 && private_cnt == 0 {
            if vault_only_text_memes.is_none() {
                let mut extracted = BTreeSet::new();
                let mut stmt = conn.prepare(
                    "SELECT n.content \
                     FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.id <> ?1 \
                       AND ev.effective_visibility = 'vault_only' \
                       AND n.kind IN ('turn_user','turn_assistant','block','span','trace_gloss') \
                       AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
                       AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                       AND (instr(n.content, '#') > 0 OR instr(n.content, '[[') > 0)",
                )?;
                let rows = stmt.query_map(params![block_id], |r| r.get::<_, String>(0))?;
                for row in rows {
                    let priv_content = row?;
                    for tag in extract_autowire_signals(&priv_content).explicit_memes {
                        extracted.insert(tag);
                    }
                }
                vault_only_text_memes = Some(extracted);
            }
            if vault_only_text_memes
                .as_ref()
                .is_some_and(|set| set.contains(label))
            {
                private_cnt = 1;
            }
        }

        if private_cnt > 0 && public_cnt == 0 {
            collisions.push(VaultOnlyCollision {
                block_id: block_id.to_owned(),
                anchor_kind: "vault_only_meme".into(),
                anchor_label: label.clone(),
            });
        }
    }

    Ok(collisions)
}

/// True when a `staged` node due for `publish_after -> public` promotion carries an unacknowledged
/// `vault_only` anchor collision and must be held in `staged` (`SPEC.md` §6.2).
pub(crate) fn should_hold_staged_promotion_in_tx(
    tx: &Transaction<'_>,
    node_id: &str,
    content: &str,
    local_meta_json: &str,
) -> Result<bool, StoreError> {
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(local_meta_json) {
        if map.get("allow_public_override").and_then(Value::as_bool) == Some(true) {
            return Ok(false);
        }
    }
    let collisions = detect_vault_only_collisions_in_conn(tx, node_id, content)?;
    if collisions.is_empty() {
        return Ok(false);
    }
    let mut map = serde_json::from_str::<Value>(local_meta_json)
        .ok()
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();
    map.insert("vault_only_collision_hold".into(), Value::Bool(true));
    map.insert("vault_only_collision_count".into(), json!(collisions.len()));
    let updated_local = serde_json::to_string(&Value::Object(map))
        .map_err(|e| StoreError::Internal(e.to_string()))?;
    tx.execute(
        "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
        params![updated_local, node_id],
    )?;
    Ok(true)
}

impl Vault {
    /// Deterministic pre-flight inspection before `settle_edition` (`SPEC.md` §6.2, `WP-U5`).
    pub fn preview_settle_edition(
        &self,
        request: PreviewSettleRequest,
    ) -> Result<PreviewSettleOutcome, StoreError> {
        let doc_id = request.doc_id.trim().to_owned();
        if doc_id.is_empty() {
            return Err(StoreError::InvalidInput("doc_id must not be empty".into()));
        }
        self.read_only(move |conn| {
            let doc_row: Option<(String, String)> = conn
                .query_row(
                    "SELECT n.local_meta_json, ev.effective_visibility \
                     FROM nodes n JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.id = ?1",
                    params![doc_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((doc_local_meta, eff_vis_raw)) = doc_row else {
                return Err(StoreError::PostNotFound(doc_id));
            };
            let effective_visibility = Visibility::from_stored(&eff_vis_raw)?;
            let off_the_record = super::privacy::is_off_the_record_local_meta(&doc_local_meta);
            let agent_blocks = read_agent_blocks_from_local_meta(&doc_local_meta);
            let agent_provenance = read_agent_provenance_map(&doc_local_meta);

            let live_blocks: Vec<LiveProjection> = {
                let mut stmt = conn.prepare(
                    "SELECT doc_id, block_id, ordinal, kind, content, head_hash, updated_at \
                     FROM live_projections WHERE doc_id = ?1 ORDER BY ordinal, block_id",
                )?;
                let rows = stmt.query_map(params![doc_id], |r| {
                    Ok(LiveProjection {
                        doc_id: r.get(0)?,
                        block_id: r.get(1)?,
                        ordinal: r.get(2)?,
                        kind: ProjectionKind::from_stored(&r.get::<_, String>(3)?)
                            .map_err(stored_err)?,
                        content: r.get(4)?,
                        head_hash: r.get(5)?,
                        updated_at: r.get(6)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };

            let mut agent_blocks_pending = Vec::new();
            let mut human_traced_blocks = 0usize;
            for blk in &live_blocks {
                if agent_blocks.contains(&blk.block_id) {
                    let prov = agent_provenance.get(&blk.block_id);
                    let model = prov.and_then(|p| p.model.clone());
                    let actor_label = match &model {
                        Some(m) => format!("stet:composition:{m}"),
                        None => "stet:composition".to_owned(),
                    };
                    agent_blocks_pending.push(PendingAgentBlock {
                        block_id: blk.block_id.clone(),
                        ordinal: blk.ordinal,
                        actor_label,
                        model,
                        excerpt: short_excerpt(&blk.content, 160),
                    });
                } else {
                    human_traced_blocks += 1;
                }
            }

            // Active pinned `taste_rules` lint.
            let has_rules: i64 = conn.query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'taste_rules'",
                [],
                |r| r.get(0),
            )?;
            let rules: Vec<(String, String, String)> = if has_rules > 0 {
                let mut stmt = conn.prepare(
                    "SELECT rule_id, polarity, instruction FROM taste_rules \
                     WHERE active = 1 AND (scope = 'global' OR (scope = 'document' AND scope_ref = ?1)) \
                     ORDER BY created_at, rule_id",
                )?;
                let rows = stmt.query_map(params![doc_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            } else {
                Vec::new()
            };

            let mut rule_violations = Vec::new();
            for blk in &live_blocks {
                for (rid, pol, instr) in &rules {
                    rule_violations.extend(evaluate_pinned_rule_on_block(
                        rid,
                        pol,
                        instr,
                        &blk.block_id,
                        &blk.content,
                    ));
                }
            }

            // Active canon contradiction check across shared `#meme` hubs.
            let mut canon_collisions = Vec::new();
            let mut seen_collisions = BTreeSet::new();
            for blk in &live_blocks {
                let signals = extract_autowire_signals(&blk.content);
                for label in &signals.explicit_memes {
                    let meme_row: Option<(String, String)> = conn
                        .query_row(
                            "SELECT n.id, n.content FROM nodes n \
                             JOIN node_effective_visibility ev ON ev.node_id = n.id \
                             WHERE n.kind = 'meme' AND LOWER(TRIM(n.content)) = ?1 \
                               AND ev.effective_visibility <> 'vault_only' \
                             ORDER BY n.created_at, n.id LIMIT 1",
                            params![label],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    let Some((meme_id, meme_label)) = meme_row else {
                        continue;
                    };
                    let mut stmt = conn.prepare(
                        "SELECT c.id, other.id, other.content \
                         FROM arrows tag \
                         JOIN arrows c ON (c.source_id = tag.source_id OR c.target_id = tag.source_id) \
                         JOIN nodes other ON other.id = CASE \
                           WHEN c.source_id = tag.source_id THEN c.target_id \
                           ELSE c.source_id END \
                         JOIN node_effective_visibility ev ON ev.node_id = other.id \
                         WHERE tag.target_id = ?1 AND tag.role = 'associative' AND tag.type = 'tagged_with' \
                           AND tag.status <> 'pruned' AND tag.valid_until IS NULL \
                           AND c.role = 'associative' AND c.type = 'contradicts' \
                           AND c.status <> 'pruned' AND c.valid_until IS NULL \
                           AND COALESCE(other.parent_id, other.id) <> ?2 \
                           AND ev.effective_visibility <> 'vault_only' \
                         ORDER BY c.created_at DESC LIMIT 4",
                    )?;
                    let rows = stmt.query_map(params![meme_id, doc_id], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })?;
                    for row in rows {
                        let (aid, other_id, other_content) = row?;
                        if seen_collisions.insert((blk.block_id.clone(), aid.clone())) {
                            canon_collisions.push(CanonCollisionWarning {
                                block_id: blk.block_id.clone(),
                                meme_id: meme_id.clone(),
                                meme_label: meme_label.clone(),
                                arrow_id: aid,
                                conflicting_node_id: other_id,
                                conflicting_excerpt: short_excerpt(&other_content, 160),
                            });
                        }
                    }
                }
            }

            // Fail-closed private anchor guard when document is not `vault_only`.
            let mut vault_only_collisions = Vec::new();
            if effective_visibility != Visibility::VaultOnly {
                for blk in &live_blocks {
                    vault_only_collisions.extend(detect_vault_only_collisions_in_conn(
                        conn,
                        &blk.block_id,
                        &blk.content,
                    )?);
                }
            }
            let blocking_public_hold =
                effective_visibility != Visibility::VaultOnly && !vault_only_collisions.is_empty();

            Ok(PreviewSettleOutcome {
                doc_id,
                effective_visibility,
                off_the_record,
                total_live_blocks: live_blocks.len(),
                human_traced_blocks,
                agent_blocks_pending,
                rule_violations,
                canon_collisions,
                vault_only_collisions,
                blocking_public_hold,
            })
        })
    }

    /// Explicit human confirmation releasing a `vault_only_collision_hold` on a `staged` node so
    /// subsequent `promote_due_staged_nodes` calls may promote it to `public`.
    pub fn approve_public_promotion_override(&self, node_id: &str) -> Result<(), StoreError> {
        let id = node_id.trim().to_owned();
        if id.is_empty() {
            return Err(StoreError::InvalidInput("node_id must not be empty".into()));
        }
        let _ = self.update_local_meta(
            &id,
            json!({
                "allow_public_override": true,
                "vault_only_collision_hold": false,
            }),
        )?;
        Ok(())
    }
}
