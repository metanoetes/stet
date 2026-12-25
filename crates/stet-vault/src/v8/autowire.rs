//! Rust L2.5 Deterministic Self-Wiring (`v8::autowire`), headless `compile_ontology`, and the
//! fail-closed `propose_node` MCP write boundary (`SPEC.md` §3, §10.2, `WP-U3`).
//!
//! Pure extraction (`extract_autowire_signals`, `normalize_meme_label`) takes zero I/O, clock, or
//! model dependencies. Database wiring runs inside the caller's write transaction so `stet ingest`,
//! `import_dsh_turn`, `settle_edition`, and `propose_node` populate `#meme` hubs, `[stet_ref]` /
//! `stet://` citations, and known-meme stem witnesses even when no GUI host is running.

use std::collections::BTreeSet;

use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::lineage::ActiveProfile;
use crate::store::StoreError;

use super::mcp_tools::McpToolError;
use super::model::{
    Arrow, ArrowRole, ArrowStatus, ArrowType, AttestationStanding, AuthorRole, NewArrow, NewNode,
    Node, NodeKind, Visibility,
};
use super::posture::{derived_bot_label, normalize_optional_model_id};
use super::prompt_essay::{
    parse_stet_refs_from_prompt, EngagedEssayRef, PRED_PROMPTS_ON, PRED_QUOTES,
};
use super::protocol::{insert_root_attestation_in_tx, upsert_witness_if_source_node_in_tx};
use super::{
    arrow_in_tx, ensure_derived_actor_in_tx, insert_arrow_returning_id_in_tx,
    insert_node_with_local_meta_in_tx, node_in_tx, now_ms, root_seed, Vault,
};

/// Maximum proposed bot nodes one derived `stet-mcp:<model>` actor may mint per trailing hour.
pub const MAX_PROPOSED_BOT_NODES_PER_HOUR: usize = 20;
const ONE_HOUR_MS: i64 = 60 * 60 * 1_000;
const MAX_EXPLICIT_MEMES_PER_NODE: usize = 12;
const MAX_STEM_MEMES_PER_NODE: usize = 6;
const MAX_PROPOSED_ARROWS_PER_BOT_NODE: usize = 8;

const BLOCKED_META_MEMES: &[&str] = &[
    "assistant",
    "chat",
    "chat turn",
    "code",
    "composition",
    "conversation",
    "draft",
    "edit",
    "essay",
    "file",
    "help",
    "markdown",
    "message",
    "paragraph",
    "prompt",
    "question",
    "reply",
    "request",
    "response",
    "rewrite",
    "stet",
    "summary",
    "tag",
    "tags",
    "text",
    "text edit",
    "turn",
    "typo",
    "update",
    "user",
    "user prompt",
    "user request",
    "writing",
];

/// Normalize a candidate `#meme` label; returns `None` for empty, numeric, overly long, or
/// meta-conversation filler labels.
pub fn normalize_meme_label(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('#').trim();
    let collapsed = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let stripped = collapsed
        .trim_matches(|c: char| {
            matches!(
                c,
                ',' | '.' | ';' | ':' | '!' | '?' | '\'' | '"' | '`' | '(' | ')' | '[' | ']'
            )
        })
        .trim()
        .to_lowercase();
    let char_len = stripped.chars().count();
    if !(2..=56).contains(&char_len) {
        return None;
    }
    if stripped.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if BLOCKED_META_MEMES.contains(&stripped.as_str()) {
        return None;
    }
    Some(stripped)
}

pub(crate) fn stem_word(raw: &str) -> String {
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

fn prose_stems(text: &str) -> BTreeSet<String> {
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
        .filter(|s| s.len() >= 2)
        .collect()
}

/// Strip fenced Markdown code blocks and inline backtick code spans so source code tokens
/// (`#include`, `#[derive]`, `[[attr]]`, `#ff00aa`) never trigger false-positive ontology tags.
pub fn strip_code_regions(markdown: &str) -> String {
    let mut prose_lines = Vec::new();
    let mut in_fence = false;
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            prose_lines.push(line);
        }
    }
    let joined = prose_lines.join("\n");
    let mut out = String::with_capacity(joined.len());
    let mut in_inline = false;
    for ch in joined.chars() {
        if ch == '`' {
            in_inline = !in_inline;
            out.push(' ');
        } else if !in_inline {
            out.push(ch);
        }
    }
    out
}

fn is_hex_color_token(token: &str) -> bool {
    matches!(token.len(), 3 | 6 | 8) && token.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Deterministically extracted L2.5 references from one content payload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AutowireSignals {
    /// Normalized `#hashtag` and `[[Wikilink]]` meme labels in appearance order.
    pub explicit_memes: Vec<String>,
    /// Parsed `[stet_ref doc_id=... block_id=...]` anchors.
    pub stet_refs: Vec<EngagedEssayRef>,
    /// Parsed `stet://<64-hex>` direct node URIs.
    pub stet_uris: Vec<String>,
    /// Stemmed prose vocabulary for matching existing canon `#meme` hubs.
    pub prose_stems: BTreeSet<String>,
}

/// Pure L2.5 signal extraction over `text`.
pub fn extract_autowire_signals(text: &str) -> AutowireSignals {
    let prose = strip_code_regions(text);
    let mut explicit_memes = Vec::new();
    let mut seen_memes = BTreeSet::new();

    // 1. `[[Concept Name]]` or `[[Concept Name|Display]]` wikilinks.
    let mut cursor = prose.as_str();
    while let Some(open) = cursor.find("[[") {
        let after_open = &cursor[open + 2..];
        let Some(close) = after_open.find("]]") else {
            break;
        };
        let raw_inner = &after_open[..close];
        if !raw_inner.contains('\n') {
            let target_part = raw_inner.split('|').next().unwrap_or(raw_inner);
            let target_part = target_part.split('#').next().unwrap_or(target_part);
            if let Some(norm) = normalize_meme_label(target_part) {
                if seen_memes.insert(norm.clone()) {
                    explicit_memes.push(norm);
                }
            }
        }
        cursor = &after_open[close + 2..];
    }

    // 2. `#hashtag` tokens in prose (preceded by start-of-line or whitespace/`(`/`[`, not `##`).
    let chars: Vec<char> = prose.chars().collect();
    let mut idx = 0usize;
    while idx < chars.len() {
        if chars[idx] == '#' {
            let prev_ok = idx == 0
                || chars[idx - 1].is_whitespace()
                || matches!(chars[idx - 1], '(' | '[' | '{' | '"' | '\'');
            let next_alpha = idx + 1 < chars.len() && chars[idx + 1].is_alphabetic();
            if prev_ok && next_alpha {
                let start = idx + 1;
                let mut end = start;
                while end < chars.len()
                    && (chars[end].is_alphanumeric() || chars[end] == '-' || chars[end] == '_')
                {
                    end += 1;
                }
                let raw_tag: String = chars[start..end].iter().collect();
                if !is_hex_color_token(&raw_tag) {
                    let display_candidate = raw_tag.replace('_', " ");
                    if let Some(norm) = normalize_meme_label(&display_candidate) {
                        if seen_memes.insert(norm.clone()) {
                            explicit_memes.push(norm);
                        }
                    }
                }
                idx = end;
                continue;
            }
        }
        idx += 1;
    }

    // 3. `stet://<64-hex>` URIs.
    let mut stet_uris = Vec::new();
    let mut seen_uris = BTreeSet::new();
    let mut uri_cursor = prose.as_str();
    while let Some(pos) = uri_cursor.find("stet://") {
        let after = &uri_cursor[pos + 7..];
        let hex_part: String = after
            .chars()
            .take_while(|c| c.is_ascii_hexdigit())
            .collect();
        if hex_part.len() == 64 {
            let lower = hex_part.to_ascii_lowercase();
            if seen_uris.insert(lower.clone()) {
                stet_uris.push(lower);
            }
        }
        uri_cursor = &after[hex_part.len()..];
    }

    let stet_refs = parse_stet_refs_from_prompt(text);
    let stems = prose_stems(&prose);

    AutowireSignals {
        explicit_memes,
        stet_refs,
        stet_uris,
        prose_stems: stems,
    }
}

/// Summary of L2.5 deterministic edges wired for one node.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutowireReport {
    pub node_id: String,
    pub minted_memes: usize,
    pub reused_memes: usize,
    pub created_arrows: usize,
    pub elevated_to_vault_only: bool,
}

fn ensure_meme_in_tx(
    tx: &Transaction<'_>,
    normalized_label: &str,
    by_human: bool,
    now: i64,
) -> Result<(String, bool), StoreError> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM nodes \
             WHERE kind = 'meme' AND LOWER(TRIM(content)) = ?1 \
               AND COALESCE(json_extract(meta_json, '$.ui_state'), '') <> 'pruned' \
               AND COALESCE(json_extract(local_meta_json, '$.ui_state'), '') <> 'pruned' \
             ORDER BY created_at, id LIMIT 1",
            params![normalized_label],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        return Ok((id, false));
    }
    let author_pubkey = if by_human {
        root_seed(tx)?.0
    } else {
        ensure_derived_actor_in_tx(tx, AuthorRole::Bot, "stet:autowire")?.pubkey
    };
    let id = insert_node_with_local_meta_in_tx(
        tx,
        &NewNode {
            id: String::new(),
            kind: NodeKind::Meme,
            author_pubkey,
            parent_id: None,
            span: None,
            content: normalized_label.to_owned(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: Some(json!({"meme_slug": normalized_label}).to_string()),
            created_at: now,
        },
        "{}",
    )?;
    Ok((id, true))
}

#[allow(clippy::too_many_arguments)]
fn ensure_associative_arrow_in_tx(
    tx: &Transaction<'_>,
    source_id: &str,
    target_id: &str,
    arrow_type: ArrowType,
    by_human_canon: bool,
    actor_label: &str,
    rationale: &str,
    now: i64,
) -> Result<(String, bool), StoreError> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM arrows \
             WHERE source_id = ?1 AND target_id = ?2 \
               AND role = 'associative' AND type = ?3 \
               AND status <> 'pruned' AND valid_until IS NULL \
             ORDER BY CASE status WHEN 'canon' THEN 0 ELSE 1 END, created_at, id LIMIT 1",
            params![source_id, target_id, arrow_type.as_str()],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(aid) = existing {
        upsert_witness_if_source_node_in_tx(tx, source_id, &aid, true, now)?;
        return Ok((aid, false));
    }

    let (author_pubkey, status) = if by_human_canon {
        (root_seed(tx)?.0, ArrowStatus::Canon)
    } else {
        (
            ensure_derived_actor_in_tx(tx, AuthorRole::Bot, actor_label)?.pubkey,
            ArrowStatus::Proposed,
        )
    };
    let aid = insert_arrow_returning_id_in_tx(
        tx,
        &NewArrow {
            id: String::new(),
            source_id: source_id.to_owned(),
            target_id: target_id.to_owned(),
            role: ArrowRole::Associative,
            arrow_type,
            author_pubkey,
            status,
            rationale: Some(rationale.to_owned()),
            meta_json: None,
            valid_from: now,
            valid_until: None,
            created_at: now,
        },
    )?;
    if by_human_canon {
        insert_root_attestation_in_tx(tx, &aid, AttestationStanding::Canon, None, now)?;
    }
    upsert_witness_if_source_node_in_tx(tx, source_id, &aid, true, now)?;
    Ok((aid, true))
}

fn load_canon_memes_with_stems_in_tx(
    tx: &Transaction<'_>,
) -> Result<Vec<(String, BTreeSet<String>)>, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT m.id, m.content \
         FROM nodes m \
         JOIN node_effective_visibility ev ON ev.node_id = m.id \
         WHERE m.kind = 'meme' \
           AND ev.effective_visibility <> 'vault_only' \
           AND COALESCE(json_extract(m.meta_json, '$.ui_state'), '') <> 'pruned' \
           AND COALESCE(json_extract(m.local_meta_json, '$.ui_state'), '') <> 'pruned' \
           AND (SELECT count(*) FROM arrows a \
                WHERE a.target_id = m.id AND a.role = 'associative' \
                  AND a.type = 'tagged_with' AND a.status = 'canon' \
                  AND a.valid_until IS NULL) >= 2 \
         ORDER BY m.created_at, m.id LIMIT 256",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for pair in rows {
        let (meme_id, meme_label) = pair?;
        let stems = prose_stems(&meme_label);
        if !stems.is_empty() {
            out.push((meme_id, stems));
        }
    }
    Ok(out)
}

/// Execute synchronous L2.5 deterministic self-wiring on a batch of `node_ids` inside `tx`,
/// loading the active canon `#meme` stem set once for the entire transaction instead of
/// re-materializing `node_effective_visibility` per paragraph.
pub(crate) fn autowire_nodes_batch_in_tx(
    tx: &Transaction<'_>,
    node_ids: &[String],
    now: i64,
) -> Result<Vec<AutowireReport>, StoreError> {
    if node_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut canon_memes = load_canon_memes_with_stems_in_tx(tx)?;
    let mut reports = Vec::with_capacity(node_ids.len());
    for node_id in node_ids {
        reports.push(autowire_node_with_cache_in_tx(
            tx,
            node_id,
            now,
            &mut canon_memes,
        )?);
    }
    Ok(reports)
}

/// Execute synchronous L2.5 deterministic self-wiring on `node_id` inside `tx` (`WP-U3`).
pub(crate) fn autowire_node_in_tx(
    tx: &Transaction<'_>,
    node_id: &str,
    now: i64,
) -> Result<AutowireReport, StoreError> {
    let mut canon_memes = load_canon_memes_with_stems_in_tx(tx)?;
    autowire_node_with_cache_in_tx(tx, node_id, now, &mut canon_memes)
}

fn autowire_node_with_cache_in_tx(
    tx: &Transaction<'_>,
    node_id: &str,
    now: i64,
    canon_memes: &mut Vec<(String, BTreeSet<String>)>,
) -> Result<AutowireReport, StoreError> {
    let Some(node) = node_in_tx(tx, node_id)? else {
        return Err(StoreError::PostNotFound(node_id.to_owned()));
    };
    let mut report = AutowireReport {
        node_id: node.id.clone(),
        ..AutowireReport::default()
    };
    if matches!(
        node.kind,
        NodeKind::Meme | NodeKind::Motif | NodeKind::ToolRun | NodeKind::Snapshot
    ) {
        return Ok(report);
    }

    let signals = extract_autowire_signals(&node.content);
    let by_human = node.author_role == AuthorRole::Human;
    let witness_ts = if node.created_at > 0 {
        node.created_at
    } else {
        now
    };

    let mut wired_meme_ids = BTreeSet::new();

    // 1. Explicit `#tag` and `[[Wikilink]]` anchors.
    for label in signals
        .explicit_memes
        .iter()
        .take(MAX_EXPLICIT_MEMES_PER_NODE)
    {
        let (meme_id, minted) = ensure_meme_in_tx(tx, label, by_human, now)?;
        if minted {
            report.minted_memes += 1;
        } else {
            report.reused_memes += 1;
        }
        wired_meme_ids.insert(meme_id.clone());
        let (_, created) = ensure_associative_arrow_in_tx(
            tx,
            &node.id,
            &meme_id,
            ArrowType::TaggedWith,
            by_human,
            "stet:autowire",
            "L2.5 explicit tag/wikilink",
            witness_ts,
        )?;
        if created {
            report.created_arrows += 1;
            if by_human
                && canon_memes.len() < 256
                && !canon_memes.iter().any(|(id, _)| id == &meme_id)
            {
                let canon_count: i64 = tx.query_row(
                    "SELECT count(*) FROM arrows \
                     WHERE target_id = ?1 AND role = 'associative' \
                       AND type = 'tagged_with' AND status = 'canon' \
                       AND valid_until IS NULL",
                    params![meme_id],
                    |r| r.get(0),
                )?;
                if canon_count >= 2 {
                    let stems = prose_stems(label);
                    if !stems.is_empty() {
                        canon_memes.push((meme_id.clone(), stems));
                    }
                }
            }
        }
    }

    // 2. Known canon `#meme` stem hits (`canon_hits >= 2` or `>= 2` canon `tagged_with` arrows).
    if !signals.prose_stems.is_empty() {
        let mut stem_matches = 0usize;
        for (meme_id, meme_stems) in canon_memes.iter() {
            if wired_meme_ids.contains(meme_id) {
                continue;
            }
            if meme_stems.iter().all(|s| signals.prose_stems.contains(s)) {
                let (_, created) = ensure_associative_arrow_in_tx(
                    tx,
                    &node.id,
                    meme_id,
                    ArrowType::TaggedWith,
                    false,
                    "stet:autowire",
                    "L2.5 canon meme stem match",
                    witness_ts,
                )?;
                if created {
                    report.created_arrows += 1;
                    report.reused_memes += 1;
                }
                wired_meme_ids.insert(meme_id.clone());
                stem_matches += 1;
                if stem_matches >= MAX_STEM_MEMES_PER_NODE {
                    break;
                }
            }
        }
    }

    // 3. Explicit `[stet_ref ...]` and `stet://<64-hex>` citations (with fail-closed `vault_only` elevation).
    let mut ref_targets: Vec<(String, &'static str)> = Vec::new();
    for r in &signals.stet_refs {
        if !r.doc_id.trim().is_empty() && r.doc_id != node.id {
            ref_targets.push((r.doc_id.clone(), PRED_PROMPTS_ON));
        }
        if let Some(bid) = &r.block_id {
            if !bid.trim().is_empty() && bid != &node.id {
                ref_targets.push((bid.clone(), PRED_QUOTES));
            }
        }
    }
    for uri_id in &signals.stet_uris {
        if uri_id != &node.id {
            ref_targets.push((uri_id.clone(), PRED_QUOTES));
        }
    }

    let mut touches_vault_only = false;
    for (target_id, pred) in ref_targets {
        let target_vis: Option<String> = tx
            .query_row(
                "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
                params![target_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(eff_vis) = target_vis else {
            continue;
        };
        if eff_vis == "vault_only" {
            touches_vault_only = true;
        }
        let arrow_type = ArrowType::parse(pred)
            .ok_or_else(|| StoreError::Internal(format!("bad pred {pred}")))?;
        let (_, created) = ensure_associative_arrow_in_tx(
            tx,
            &node.id,
            &target_id,
            arrow_type,
            by_human,
            "stet:autowire",
            "L2.5 explicit stet citation",
            witness_ts,
        )?;
        if created {
            report.created_arrows += 1;
        }
    }

    if touches_vault_only && node.visibility != Visibility::VaultOnly {
        tx.execute(
            "UPDATE nodes SET visibility = 'vault_only', publish_after = NULL WHERE id = ?1",
            params![node.id],
        )?;
        tx.execute(
            "DELETE FROM nodes_semantic_vec WHERE node_id = ?1",
            params![node.id],
        )?;
        tx.execute(
            "DELETE FROM v8_embedding_meta WHERE node_id = ?1",
            params![node.id],
        )?;
        report.elevated_to_vault_only = true;
    }

    Ok(report)
}

// ---- `propose_node` (`SPEC.md` §10.2 Tool #11) & `stet compile` (`WP-U3`) ------------------

/// One proposed outgoing arrow attached to a [`ProposeNodeRequest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedNodeArrowInput {
    pub target_id: String,
    pub role: ArrowRole,
    #[serde(rename = "type")]
    pub arrow_type: ArrowType,
    pub rationale: String,
}

/// Input to `propose_node` (`SPEC.md` §10.2 Tool #11).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposeNodeRequest {
    pub kind: NodeKind,
    pub content: String,
    pub proposed_arrows: Vec<ProposedNodeArrowInput>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

/// Outcome of `propose_node`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProposeNodeOutcome {
    pub node: Node,
    pub proposed_arrows: Vec<Arrow>,
    pub autowire: AutowireReport,
}

/// Input to `compile_ontology` (`stet compile [--llm] [--limit <N>] [--align]`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompileOntologyRequest {
    /// Also run the 3-signal `align_memes` sleep cycle + noise decay.
    #[serde(default)]
    pub align: bool,
    /// Dry-run alignment preview only (when `align` is `true`).
    #[serde(default)]
    pub dry_run: bool,
    /// Also run batched LLM semantic `#meme` + `formula` + associative arrow compilation via the `compile` role slot.
    #[serde(default)]
    pub llm: bool,
    /// Maximum uncompiled nodes to pass to the `compile` LLM (default `24`, cap `200`).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Outcome of `compile_ontology`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompileOntologyOutcome {
    pub scanned_nodes: usize,
    pub minted_memes: usize,
    pub created_arrows: usize,
    pub promoted_motifs: Vec<String>,
    pub alignment: Option<super::sleep::AlignMemesOutcome>,
    #[serde(default)]
    pub llm_compiled_nodes: usize,
    #[serde(default)]
    pub llm_batches: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_skipped_reason: Option<String>,
}

fn is_readable_target_in_tx(tx: &Transaction<'_>, id: &str) -> Result<bool, StoreError> {
    let node_vis: Option<(String, String, String, i64)> = tx
        .query_row(
            "SELECT ev.effective_visibility, \
                    COALESCE(json_extract(n.meta_json, '$.ui_state'), ''), \
                    COALESCE(json_extract(n.local_meta_json, '$.ui_state'), ''), \
                    EXISTS (SELECT 1 FROM arrows pa WHERE pa.source_id = n.id \
                            AND pa.role = 'causal' AND pa.type = 'replies_to' \
                            AND pa.status = 'pruned') \
             FROM nodes n JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    if let Some((vis, meta_ui, local_ui, pruned_reply)) = node_vis {
        return Ok(vis != "vault_only"
            && meta_ui != "pruned"
            && local_ui != "pruned"
            && pruned_reply == 0);
    }

    // Check if `id` is an arrow whose endpoints are readable.
    let arrow_eps: Option<(String, String, String)> = tx
        .query_row(
            "SELECT source_id, target_id, status FROM arrows WHERE id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((src, dst, status)) = arrow_eps {
        if status == "pruned" || src == id || dst == id {
            return Ok(false);
        }
        return Ok(is_readable_target_in_tx(tx, &src)? && is_readable_target_in_tx(tx, &dst)?);
    }
    Ok(false)
}

impl Vault {
    /// Run L2.5 deterministic self-wiring on an existing node.
    pub fn autowire_node(&self, node_id: &str) -> Result<AutowireReport, StoreError> {
        let id = node_id.trim().to_owned();
        if id.is_empty() {
            return Err(StoreError::InvalidInput("node_id must not be empty".into()));
        }
        self.writer
            .write_value(move |tx| autowire_node_in_tx(tx, &id, now_ms()))
    }

    /// Headless ontology compilation pass (`stet compile [--align]`, `WP-U3`): runs deterministic
    /// L2.5 self-wiring over readable macro nodes, promotes recurring `motif`s, and optionally
    /// executes the 3-signal `align_memes` sleep cycle.
    pub fn compile_ontology(
        &self,
        request: CompileOntologyRequest,
    ) -> Result<CompileOntologyOutcome, StoreError> {
        let (scanned_nodes, mut minted_memes, mut created_arrows, mut promoted_motifs) =
            self.writer.write_value(move |tx| {
                let now = now_ms();
                let ids: Vec<String> = if request.dry_run {
                    Vec::new()
                } else {
                    let mut stmt = tx.prepare(
                        "SELECT n.id FROM nodes n \
                         JOIN node_effective_visibility ev ON ev.node_id = n.id \
                         WHERE ev.effective_visibility <> 'vault_only' \
                           AND n.kind IN ('turn_user','turn_assistant','block','span','trace_gloss') \
                           AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
                           AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                         ORDER BY n.created_at, n.id",
                    )?;
                    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };
                let mut minted = 0usize;
                let mut arrows = 0usize;
                for rep in autowire_nodes_batch_in_tx(tx, &ids, now)? {
                    minted += rep.minted_memes;
                    arrows += rep.created_arrows;
                }
                let motifs = if request.dry_run {
                    Vec::new()
                } else {
                    super::protocol::promote_recurring_motifs_in_tx(tx, now)?
                };
                Ok((ids.len(), minted, arrows, motifs))
            })?;

        let llm_summary = if request.llm {
            let s = self.run_llm_ontology_pass(request.limit.unwrap_or(24), request.dry_run)?;
            minted_memes += s.minted_memes;
            created_arrows += s.created_arrows;
            if s.created_arrows > 0 && !request.dry_run {
                let extra_motifs = self.writer.write_value(|tx| {
                    super::protocol::promote_recurring_motifs_in_tx(tx, now_ms())
                })?;
                for mid in extra_motifs {
                    if !promoted_motifs.contains(&mid) {
                        promoted_motifs.push(mid);
                    }
                }
            }
            s
        } else {
            super::routing::LlmCompileSummary::default()
        };

        let alignment = if request.align {
            Some(self.align_memes(super::sleep::AlignMemesRequest {
                similarity_threshold: None,
                noise_min_age_ms: None,
                auto_fold: Some(true),
                dry_run: request.dry_run,
            })?)
        } else {
            None
        };

        Ok(CompileOntologyOutcome {
            scanned_nodes,
            minted_memes,
            created_arrows,
            promoted_motifs,
            alignment,
            llm_compiled_nodes: llm_summary.compiled_nodes,
            llm_batches: llm_summary.batches,
            llm_model: llm_summary.model,
            llm_skipped_reason: llm_summary.skipped_reason,
        })
    }

    /// Append an immutable `bot`-signed observation or synthesis node (`stet-mcp:<model>`) wired
    /// strictly via `status = 'proposed'` arrows to readable targets (`SPEC.md` §10.2 Tool #11).
    pub fn propose_node(
        &self,
        request: ProposeNodeRequest,
    ) -> Result<ProposeNodeOutcome, McpToolError> {
        if !matches!(request.kind, NodeKind::TurnAssistant | NodeKind::Block) {
            return Err(StoreError::InvalidInput(
                "propose_node kind must be `turn_assistant` or `block`".into(),
            )
            .into());
        }
        let content = request.content.trim().to_owned();
        if content.is_empty() || content.chars().count() > 16_384 {
            return Err(StoreError::InvalidInput(
                "propose_node content must be 1..=16384 non-whitespace characters".into(),
            )
            .into());
        }
        if request.proposed_arrows.is_empty()
            || request.proposed_arrows.len() > MAX_PROPOSED_ARROWS_PER_BOT_NODE
        {
            return Err(StoreError::InvalidInput(format!(
                "proposed_arrows must contain 1..={MAX_PROPOSED_ARROWS_PER_BOT_NODE} entries"
            ))
            .into());
        }
        for item in &request.proposed_arrows {
            if !matches!(
                item.role,
                ArrowRole::Causal | ArrowRole::Compilation | ArrowRole::Associative
            ) {
                return Err(StoreError::InvalidInput(
                    "propose_node arrow role must be `causal`, `compilation`, or `associative`"
                        .into(),
                )
                .into());
            }
            if item.arrow_type.role() != Some(item.role) {
                return Err(StoreError::InvalidInput(format!(
                    "arrow type `{}` does not match role `{}`",
                    item.arrow_type.as_str(),
                    item.role.as_str()
                ))
                .into());
            }
            if item.target_id.trim().is_empty() || item.rationale.trim().is_empty() {
                return Err(StoreError::InvalidInput(
                    "proposed_arrows entries require non-empty target_id and rationale".into(),
                )
                .into());
            }
        }
        let clean_model = normalize_optional_model_id(request.model.as_deref())?;
        let bot_label = derived_bot_label("stet-mcp", clean_model.as_deref())?;
        let parent_id = request
            .parent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let arrow_inputs = request.proposed_arrows;
        let kind = request.kind;

        let outer = self.writer.write_value(
            move |tx| -> Result<Result<ProposeNodeOutcome, McpToolError>, StoreError> {
                let now = now_ms();

                // 1. Fail-closed readability check on `parent_id` and every `target_id`.
                if let Some(pid) = &parent_id {
                    if !is_readable_target_in_tx(tx, pid)? {
                        return Ok(Err(McpToolError::Store(StoreError::PostNotFound(
                            pid.clone(),
                        ))));
                    }
                }
                for item in &arrow_inputs {
                    let tid = item.target_id.trim();
                    if !is_readable_target_in_tx(tx, tid)? {
                        return Ok(Err(McpToolError::Store(StoreError::PostNotFound(
                            tid.to_owned(),
                        ))));
                    }
                }

                // 2. Enforce per-model posture policy & trailing-hour bot node cap (`20/hr`).
                let bot = ensure_derived_actor_in_tx(tx, AuthorRole::Bot, &bot_label)?;
                let hourly_cap = if let Some(ref m_id) = clean_model {
                    let eff = super::posture::resolve_effective_model_policy_in(
                        tx,
                        ActiveProfile::Revising,
                        m_id,
                    )?;
                    if eff.effective_profile == "summoned" {
                        if eff.auto_adapted {
                            0usize
                        } else {
                            5usize
                        }
                    } else {
                        MAX_PROPOSED_BOT_NODES_PER_HOUR
                    }
                } else {
                    MAX_PROPOSED_BOT_NODES_PER_HOUR
                };
                let recent_count: i64 = tx.query_row(
                    "SELECT count(*) FROM nodes \
                 WHERE author_pubkey = ?1 AND created_at >= ?2 \
                   AND COALESCE(json_extract(meta_json, '$.ui_state'), '') <> 'pruned' \
                   AND COALESCE(json_extract(local_meta_json, '$.ui_state'), '') <> 'pruned'",
                    params![bot.pubkey, now.saturating_sub(ONE_HOUR_MS)],
                    |r| r.get(0),
                )?;
                if recent_count.max(0) as usize >= hourly_cap {
                    return Ok(Err(McpToolError::OverBudget {
                        node_id: bot_label.clone(),
                        open: recent_count.max(0) as usize,
                        max: hourly_cap,
                    }));
                }

                // 3. Idempotently mint the `bot`-signed `staged` node.
                let local_meta = json!({
                    "board": "mcp",
                    "proposed_by": bot_label,
                })
                .to_string();
                let mut new_node = NewNode {
                    id: String::new(),
                    kind,
                    author_pubkey: bot.pubkey.clone(),
                    parent_id,
                    span: None,
                    content,
                    visibility: Visibility::Staged,
                    publish_after: None,
                    heads: Vec::new(),
                    meta_json: Some(
                        json!({
                            "origin": "stet-mcp",
                            "proposed_by": bot_label,
                        })
                        .to_string(),
                    ),
                    created_at: now,
                };
                let canonical = super::model::canonical_heads(&new_node.heads);
                let merged_meta = super::merge_meta(
                    json!({"head_hash": canonical.head_hash, "heads": canonical.heads}),
                    new_node.meta_json.as_deref(),
                )?;
                let expected_id =
                    super::signing::compute_node_id(&new_node, AuthorRole::Bot, &merged_meta);
                let node_id = if node_in_tx(tx, &expected_id)?.is_some() {
                    expected_id
                } else {
                    new_node.id.clear();
                    insert_node_with_local_meta_in_tx(tx, &new_node, &local_meta)?
                };

                // 4. Mint all `proposed` outgoing arrows + witness rows.
                let mut out_arrows = Vec::with_capacity(arrow_inputs.len());
                for item in &arrow_inputs {
                    let tid = item.target_id.trim().to_owned();
                    if tid == node_id {
                        return Err(StoreError::InvalidInput(
                            "proposed arrow cannot point to its own node".into(),
                        ));
                    }
                    let existing_aid: Option<String> = tx
                        .query_row(
                            "SELECT id FROM arrows \
                         WHERE source_id = ?1 AND target_id = ?2 AND role = ?3 AND type = ?4 \
                           AND status <> 'pruned' AND valid_until IS NULL \
                         ORDER BY created_at, id LIMIT 1",
                            params![node_id, tid, item.role.as_str(), item.arrow_type.as_str()],
                            |r| r.get(0),
                        )
                        .optional()?;
                    let aid = match existing_aid {
                        Some(id) => id,
                        None => insert_arrow_returning_id_in_tx(
                            tx,
                            &NewArrow {
                                id: String::new(),
                                source_id: node_id.clone(),
                                target_id: tid,
                                role: item.role,
                                arrow_type: item.arrow_type.clone(),
                                author_pubkey: bot.pubkey.clone(),
                                status: ArrowStatus::Proposed,
                                rationale: Some(item.rationale.trim().to_owned()),
                                meta_json: None,
                                valid_from: now,
                                valid_until: None,
                                created_at: now,
                            },
                        )?,
                    };
                    upsert_witness_if_source_node_in_tx(tx, &node_id, &aid, true, now)?;
                    if let Some(a) = arrow_in_tx(tx, &aid)? {
                        out_arrows.push(a);
                    }
                }

                // 5. Run L2.5 deterministic autowire (any `#tag` / `[[wikilink]]` on a `bot` node
                //    automatically receives `status = 'proposed'`, never `canon`).
                let autowire = autowire_node_in_tx(tx, &node_id, now)?;
                let node = node_in_tx(tx, &node_id)?
                    .ok_or_else(|| StoreError::Internal("proposed bot node vanished".into()))?;
                Ok(Ok(ProposeNodeOutcome {
                    node,
                    proposed_arrows: out_arrows,
                    autowire,
                }))
            },
        )?;

        outer
    }
}
