//! Rust L2.5 Deterministic Self-Wiring (`v8::autowire`), headless `compile_ontology`, and the
//! fail-closed `propose_node` MCP write boundary (`SPEC.md` §3, §10.2, `WP-U3`).
//!
//! Pure extraction (`extract_autowire_signals`, `normalize_meme_label`) takes zero I/O, clock, or
//! model dependencies. Database wiring runs inside the caller's write transaction so `stet ingest`,
//! `import_dsh_turn`, `settle_edition`, and `propose_node` populate `#meme` hubs, `[stet_ref]` /
//! `stet://` citations, and known-meme stem witnesses even when no GUI host is running.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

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
const MAX_CACHED_CANON_MEMES: usize = 512;
const MAX_STEM_AUTOWIRE_HUB_DEGREE: i64 = 64;

const STOPWORD_MEME_LABELS: &[&str] = &[
    "about",
    "after",
    "all",
    "also",
    "and",
    "any",
    "are",
    "because",
    "been",
    "before",
    "between",
    "both",
    "but",
    "can",
    "could",
    "did",
    "does",
    "draft",
    "drafts",
    "each",
    "either",
    "file",
    "files",
    "for",
    "from",
    "had",
    "has",
    "have",
    "her",
    "here",
    "hers",
    "him",
    "his",
    "how",
    "idea",
    "ideas",
    "if",
    "into",
    "is",
    "item",
    "items",
    "its",
    "just",
    "link",
    "links",
    "may",
    "might",
    "misc",
    "more",
    "most",
    "must",
    "neither",
    "nor",
    "not",
    "note",
    "notes",
    "now",
    "off",
    "once",
    "only",
    "our",
    "ours",
    "out",
    "over",
    "own",
    "page",
    "pages",
    "part",
    "parts",
    "plan",
    "plans",
    "question",
    "questions",
    "review",
    "same",
    "she",
    "should",
    "some",
    "status",
    "still",
    "such",
    "summary",
    "test",
    "tests",
    "than",
    "that",
    "the",
    "their",
    "theirs",
    "them",
    "then",
    "there",
    "these",
    "they",
    "this",
    "those",
    "through",
    "todo",
    "todos",
    "too",
    "under",
    "until",
    "update",
    "updates",
    "very",
    "was",
    "were",
    "what",
    "when",
    "where",
    "whether",
    "which",
    "while",
    "who",
    "whom",
    "whose",
    "why",
    "will",
    "wip",
    "with",
    "would",
    "you",
    "your",
    "yours",
];

/// Return `true` when `label` is a stopword, generic meta-tag, single short token (`< 3` chars),
/// or opaque date-prefixed filename meme that must never trigger L2.5 stem autowiring.
pub fn is_stopword_meme_label(label: &str) -> bool {
    let trimmed = label.trim().trim_start_matches('#').trim();
    if trimmed.is_empty() || super::routing::is_opaque_filename_meme(trimmed) {
        return true;
    }
    let tokens: Vec<String> = trimmed
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|tok| !tok.is_empty())
        .collect();
    if tokens.is_empty() {
        return true;
    }
    let normalized = tokens.join(" ");
    if BLOCKED_META_MEMES.contains(&normalized.as_str()) {
        return true;
    }
    if tokens.len() == 1 {
        let tok = &tokens[0];
        return tok.chars().count() < 3 || STOPWORD_MEME_LABELS.contains(&tok.as_str());
    }
    // Reject multi-word phrases consisting solely of short tokens or stopwords (e.g. "how to",
    // "how-to", "to-do", "in-the").
    tokens
        .iter()
        .all(|tok| tok.chars().count() < 3 || STOPWORD_MEME_LABELS.contains(&tok.as_str()))
}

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
    let trimmed = raw.trim().trim_start_matches('#').trim().replace('_', " ");
    let collapsed = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut s = collapsed
        .trim_matches(|c: char| {
            matches!(
                c,
                ',' | '.' | ';' | ':' | '!' | '?' | '\'' | '"' | '`' | '\\'
            )
        })
        .trim()
        .to_lowercase();
    // Strip outer wrapping parens/brackets `(foo)` or `[foo]`, or dangling unmatched edge parens,
    // while keeping balanced suffix parens like `consciousness — narrative (essay)` intact.
    loop {
        let wrapped_parens = s.starts_with('(')
            && s.ends_with(')')
            && s.chars().filter(|&c| c == '(').count() == 1
            && s.chars().filter(|&c| c == ')').count() == 1;
        let wrapped_brackets = s.starts_with('[')
            && s.ends_with(']')
            && s.chars().filter(|&c| c == '[').count() == 1
            && s.chars().filter(|&c| c == ']').count() == 1;
        if wrapped_parens || wrapped_brackets {
            s = s[1..s.len() - 1].trim().to_owned();
            continue;
        }
        let open_p = s.chars().filter(|&c| c == '(').count();
        let close_p = s.chars().filter(|&c| c == ')').count();
        if s.starts_with('(') && open_p > close_p {
            s = s.trim_start_matches('(').trim().to_owned();
            continue;
        }
        if s.ends_with(')') && close_p > open_p {
            s = s.trim_end_matches(')').trim().to_owned();
            continue;
        }
        break;
    }
    let stripped = s;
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

pub(crate) fn ensure_meme_in_tx(
    tx: &Transaction<'_>,
    normalized_label: &str,
    by_human: bool,
    now: i64,
) -> Result<(String, bool), StoreError> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT m.id FROM nodes m \
             JOIN node_effective_visibility ev ON ev.node_id = m.id \
             WHERE m.kind = 'meme' AND LOWER(TRIM(m.content)) = ?1 \
               AND ev.effective_visibility <> 'vault_only' \
               AND COALESCE(json_extract(m.meta_json, '$.ui_state'), '') <> 'pruned' \
               AND COALESCE(json_extract(m.local_meta_json, '$.ui_state'), '') <> 'pruned' \
             ORDER BY m.created_at, m.id LIMIT 1",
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
    // Follow active `associative.aliases` folds so re-running `stet compile` after `align_memes`
    // routes directly to the canonical `#meme` hub instead of re-minting retired duplicate tags.
    let resolved_target: String = if arrow_type == ArrowType::TaggedWith {
        tx.query_row(
            "SELECT target_id FROM arrows \
             WHERE source_id = ?1 AND role = 'associative' AND type = 'aliases' \
               AND status = 'canon' AND valid_until IS NULL \
             ORDER BY created_at, id LIMIT 1",
            params![target_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| target_id.to_owned())
    } else {
        target_id.to_owned()
    };

    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM arrows \
             WHERE source_id = ?1 AND target_id = ?2 \
               AND role = 'associative' AND type = ?3 \
               AND status <> 'pruned' AND valid_until IS NULL \
             ORDER BY CASE status WHEN 'canon' THEN 0 ELSE 1 END, created_at, id LIMIT 1",
            params![source_id, resolved_target, arrow_type.as_str()],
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
    let candidate = NewArrow {
        id: String::new(),
        source_id: source_id.to_owned(),
        target_id: resolved_target,
        role: ArrowRole::Associative,
        arrow_type,
        author_pubkey,
        status,
        rationale: Some(rationale.to_owned()),
        meta_json: None,
        valid_from: now,
        valid_until: None,
        created_at: now,
    };
    let merged_meta = super::merge_meta(json!({ "rationale": rationale }), None)?;
    let expected_aid = super::signing::compute_arrow_id(&candidate, &merged_meta);
    if arrow_in_tx(tx, &expected_aid)?.is_some() {
        return Ok((expected_aid, false));
    }
    let aid = insert_arrow_returning_id_in_tx(tx, &candidate)?;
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
        "SELECT m.id, m.content, count(a.id) AS canon_count, max(a.created_at) AS last_witness_at \
         FROM nodes m \
         JOIN node_effective_visibility ev ON ev.node_id = m.id \
         JOIN arrows a ON a.target_id = m.id \
           AND a.role = 'associative' \
           AND a.type = 'tagged_with' \
           AND a.status = 'canon' \
           AND a.valid_until IS NULL \
         WHERE m.kind = 'meme' \
           AND ev.effective_visibility <> 'vault_only' \
           AND COALESCE(json_extract(m.meta_json, '$.ui_state'), '') <> 'pruned' \
           AND COALESCE(json_extract(m.local_meta_json, '$.ui_state'), '') <> 'pruned' \
         GROUP BY m.id, m.content, m.created_at \
         HAVING count(a.id) BETWEEN 2 AND ?1 \
         ORDER BY canon_count DESC, last_witness_at DESC, m.created_at DESC, m.id DESC \
         LIMIT 1024",
    )?;
    let rows = stmt.query_map(params![MAX_STEM_AUTOWIRE_HUB_DEGREE], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut out = Vec::new();
    for pair in rows {
        let (meme_id, meme_label) = pair?;
        if is_stopword_meme_label(&meme_label) {
            continue;
        }
        let stems = prose_stems(&meme_label);
        if !stems.is_empty() {
            out.push((meme_id, stems));
            if out.len() >= MAX_CACHED_CANON_MEMES {
                break;
            }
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

fn is_quarantined_context_assistant_in_tx(
    tx: &Transaction<'_>,
    node: &Node,
) -> Result<bool, StoreError> {
    if node.kind != NodeKind::TurnAssistant
        || !super::credo_prompts::is_context_only_local_meta(&node.local_meta_json)
    {
        return Ok(false);
    }
    Ok(!super::retrieval::has_active_human_preference_target_in_conn(tx, &node.id)?)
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

    // Quarantine guard: unendorsed `context_only` `TurnAssistant` turns never mint `#meme` hubs
    // or `tagged_with` arrows unless targeted by an active human-signed `canon` preference arrow.
    if is_quarantined_context_assistant_in_tx(tx, &node)? {
        return Ok(report);
    }

    // Fail-closed privacy guard: never mint `Visibility::Public` `#meme` hubs or bot stem-match
    // arrows for nodes that are already `vault_only` (own or inherited) or `off_the_record`.
    let self_eff_vis: Option<String> = tx
        .query_row(
            "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
            params![node.id],
            |r| r.get(0),
        )
        .optional()?;
    let parent_off_the_record = match &node.parent_id {
        Some(pid) => tx
            .query_row(
                "SELECT local_meta_json FROM nodes WHERE id = ?1",
                params![pid],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .is_some_and(|lm| super::privacy::is_off_the_record_local_meta(&lm)),
        None => false,
    };
    if node.visibility == Visibility::VaultOnly
        || self_eff_vis.as_deref() == Some("vault_only")
        || super::privacy::is_off_the_record_local_meta(&node.local_meta_json)
        || parent_off_the_record
    {
        return Ok(report);
    }

    let signals = extract_autowire_signals(&node.content);
    let by_human = node.author_role == AuthorRole::Human;
    let witness_ts = if node.created_at > 0 {
        node.created_at
    } else {
        now
    };

    // 1. Explicit `[stet_ref ...]` and `stet://<64-hex>` citations FIRST (fail-closed `vault_only`
    //    elevation before minting any `#meme` hubs or wiring bot stem matches).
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
        if !by_human {
            // Bot-authored nodes (`propose_node`) must silently ignore non-readable (`vault_only`,
            // pruned, or nonexistent) targets so embedded `stet://` URIs cannot act as an
            // existence oracle or wire arrows onto pruned/private nodes.
            if !is_readable_target_in_tx(tx, &target_id)? {
                continue;
            }
        } else {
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

    if touches_vault_only {
        if node.visibility != Visibility::VaultOnly {
            tx.execute(
                "UPDATE nodes SET visibility = 'vault_only', publish_after = NULL WHERE id = ?1",
                params![node.id],
            )?;
            super::schema::propagate_effective_visibility_upward_in_tx(tx, &node.id, 4)?;
            super::memome::silence_crawler_findings_for_private_anchors_in_tx(tx)?;
            report.elevated_to_vault_only = true;
        }
        // Skip `#meme` minting and bot stem matching so `#tag`s on a node citing a `vault_only`
        // target never mint public `#meme` hubs or trigger `StoreError::VaultOnly`.
        return Ok(report);
    }

    let mut wired_meme_ids = BTreeSet::new();

    // 2. Explicit `#tag` and `[[Wikilink]]` anchors.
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
                && canon_memes.len() < MAX_CACHED_CANON_MEMES
                && !is_stopword_meme_label(label)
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
                if (2..=MAX_STEM_AUTOWIRE_HUB_DEGREE).contains(&canon_count) {
                    let stems = prose_stems(label);
                    if !stems.is_empty() {
                        canon_memes.push((meme_id.clone(), stems));
                    }
                }
            }
        }
    }

    // 3. Known canon `#meme` stem hits (`canon_hits >= 2` or `>= 2` canon `tagged_with` arrows).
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

/// Input to `compile_ontology` (`stet compile [--llm] [--force] [--limit <N>] [--align]`).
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
    /// Synthesize quote-grounded `#meme` definitions, 1-to-1 direct-quote AI translations,
    /// distinctive formulas, and cross-register equivalent-formulation (`aliases`) arrows via the
    /// `compile` role slot.
    #[serde(default)]
    pub synthesize_memes: bool,
    /// Recompile eligible blocks / memes via the `compile` LLM even if already recorded in `v8_compile_meta`.
    #[serde(default)]
    pub force: bool,
    /// Maximum uncompiled nodes or memes to pass to the `compile` LLM (default `24` for `--llm`, `200` for `--synthesize-memes`).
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
    #[serde(default)]
    pub synthesized_memes: usize,
    #[serde(default)]
    pub equivalence_arrows: usize,
}

fn doc_lookup_slug(raw: &str) -> String {
    let trimmed = raw.trim();
    let no_ext = trimmed
        .strip_suffix(".md")
        .or_else(|| trimmed.strip_suffix(".MD"))
        .unwrap_or(trimmed);
    let expanded = no_ext.replace('&', " and ");
    expanded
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
        .collect::<Vec<_>>()
        .join(" ")
}

fn extract_raw_wikilink_targets(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = text;
    while let Some(open) = cursor.find("[[") {
        let after_open = &cursor[open + 2..];
        let Some(close) = after_open.find("]]") else {
            break;
        };
        let inner = &after_open[..close];
        if !inner.contains('\n') {
            let before_pipe = inner.split('|').next().unwrap_or(inner);
            let before_hash = before_pipe.split('#').next().unwrap_or(before_pipe).trim();
            if !before_hash.is_empty() {
                out.push(before_hash.to_owned());
            }
        }
        cursor = &after_open[close + 2..];
    }
    out
}

fn parse_versioned_essay_stem(raw: &str) -> Option<(String, u32)> {
    let clean = raw
        .trim()
        .strip_suffix(".md")
        .or_else(|| raw.trim().strip_suffix(".MD"))
        .unwrap_or(raw.trim());
    let tokens: Vec<&str> = clean.split_whitespace().collect();
    for (idx, tok) in tokens.iter().enumerate() {
        if idx == 0 {
            continue;
        }
        let stripped =
            tok.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '-' | '—' | ':'));
        let Some(num_part) = stripped
            .strip_prefix('v')
            .or_else(|| stripped.strip_prefix('V'))
        else {
            continue;
        };
        let digits: String = num_part
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            continue;
        }
        let after_digits = &num_part[digits.len()..];
        if !after_digits.is_empty() && !after_digits.starts_with('.') {
            continue;
        }
        if let Ok(ver) = digits.parse::<u32>() {
            if (1..=999).contains(&ver) {
                let base = doc_lookup_slug(&tokens[..idx].join(" "));
                if base.len() >= 4 {
                    return Some((base, ver));
                }
            }
        }
    }
    None
}

fn register_doc_slug(map: &mut BTreeMap<String, Option<String>>, slug: String, doc_id: &str) {
    if slug.len() < 2 {
        return;
    }
    match map.get(&slug) {
        None => {
            map.insert(slug, Some(doc_id.to_owned()));
        }
        Some(Some(existing)) if existing != doc_id => {
            map.insert(slug, None);
        }
        _ => {}
    }
}

fn resolve_doc_target(
    raw_link: &str,
    slug_map: &BTreeMap<String, Option<String>>,
) -> Option<String> {
    let trimmed = raw_link.trim().trim_matches('\\');
    if trimmed.contains('/') {
        let parts: Vec<String> = trimmed
            .split('/')
            .map(doc_lookup_slug)
            .filter(|s| !s.is_empty())
            .collect();
        if parts.len() >= 2 {
            let tail2 = format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1]);
            if let Some(Some(id)) = slug_map.get(&tail2) {
                return Some(id.clone());
            }
        }
    }
    let flat = doc_lookup_slug(trimmed);
    slug_map.get(&flat).and_then(|v| v.clone())
}

fn has_any_epistemic_arrow_in_tx(
    tx: &Transaction<'_>,
    a_id: &str,
    b_id: &str,
) -> Result<bool, StoreError> {
    let found: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM arrows \
             WHERE ((source_id = ?1 AND target_id = ?2) OR (source_id = ?2 AND target_id = ?1)) \
               AND role = 'associative' \
               AND type IN ('supersedes','synthesizes','supports','contradicts','abstracts','stet:cites') \
               AND status <> 'pruned' AND valid_until IS NULL \
             LIMIT 1",
            params![a_id, b_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Deterministically wire cross-document Essay-to-Essay ontological arrows (`supersedes`,
/// `synthesizes`, `supports`, `stet:cites`) from YAML frontmatter declarations (`synthesis_of:`,
/// `supersedes:`, `lineage:`), version series (`v1 -> v7 -> v8 -> v10`), deprecation banners
/// (`Current statement: [[Newer]]`), progression chains (`[[A]] → [[B]]`), and `[[Essay]]` links.
fn wire_cross_document_ontology_in_tx(tx: &Transaction<'_>, now: i64) -> Result<usize, StoreError> {
    #[derive(Clone)]
    struct RootDocInfo {
        id: String,
        by_human: bool,
        bare_slug: String,
        version_key: Option<(String, u32)>,
        lines: Vec<String>,
    }

    let rows: Vec<(String, Option<String>, String, String, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT n.id, n.parent_id, n.author_role, n.content, n.meta_json, n.local_meta_json \
             FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.kind = 'block' \
               AND ev.effective_visibility <> 'vault_only' \
               AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
               AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
             ORDER BY n.created_at ASC, n.id ASC",
        )?;
        let mapped = stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut children_by_parent: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut raw_roots = Vec::new();
    for (id, parent_id, role, content, meta_json, local_meta_json) in rows {
        if let Some(pid) = parent_id {
            children_by_parent.entry(pid).or_default().push(content);
        } else {
            raw_roots.push((id, role == "human", content, meta_json, local_meta_json));
        }
    }
    if raw_roots.len() < 2 {
        return Ok(0);
    }

    let mut slug_map: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut phrase_candidates: Vec<(String, String)> = Vec::new();
    let mut roots: Vec<RootDocInfo> = Vec::with_capacity(raw_roots.len());

    for (id, by_human, content, meta_json, local_meta_json) in raw_roots {
        let meta_val: Value = serde_json::from_str(&meta_json).unwrap_or(Value::Null);
        let local_val: Value = serde_json::from_str(&local_meta_json).unwrap_or(Value::Null);
        let source_ref = meta_val
            .get("source_ref")
            .and_then(Value::as_str)
            .unwrap_or("");
        let path_part = source_ref
            .rsplit_once(':')
            .map(|(_, p)| p)
            .unwrap_or(source_ref);

        let file_stem = std::path::Path::new(path_part)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .trim();
        let parent_folder = std::path::Path::new(path_part)
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .trim();

        let local_title = local_val
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();

        let primary_label = if !file_stem.is_empty() && file_stem != "stdin" {
            file_stem.to_owned()
        } else if !local_title.is_empty() {
            local_title.to_owned()
        } else {
            content
                .lines()
                .next()
                .unwrap_or("")
                .trim_start_matches('#')
                .trim()
                .to_owned()
        };

        let bare_slug = doc_lookup_slug(&primary_label);
        register_doc_slug(&mut slug_map, bare_slug.clone(), &id);
        if !parent_folder.is_empty() && !bare_slug.is_empty() {
            let folder_slug = format!("{}/{}", doc_lookup_slug(parent_folder), bare_slug);
            register_doc_slug(&mut slug_map, folder_slug, &id);
        }
        if !local_title.is_empty() {
            let title_slug = doc_lookup_slug(local_title);
            register_doc_slug(&mut slug_map, title_slug.clone(), &id);
            if let Some(without_the) = title_slug.strip_prefix("the ") {
                if without_the.len() >= 10 {
                    register_doc_slug(&mut slug_map, without_the.to_owned(), &id);
                }
            }
        }
        if let Some(without_the) = bare_slug.strip_prefix("the ") {
            if without_the.len() >= 10 {
                register_doc_slug(&mut slug_map, without_the.to_owned(), &id);
            }
        }

        let version_key = parse_versioned_essay_stem(&primary_label)
            .or_else(|| parse_versioned_essay_stem(local_title));

        let mut all_text = content.clone();
        if let Some(kids) = children_by_parent.remove(&id) {
            for k in kids {
                all_text.push('\n');
                all_text.push_str(&k);
            }
        }
        let prose = strip_code_regions(&all_text);
        let lines: Vec<String> = prose
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();

        roots.push(RootDocInfo {
            id,
            by_human,
            bare_slug,
            version_key,
            lines,
        });
    }

    for (slug, maybe_id) in &slug_map {
        if !slug.contains('/') && slug.contains(' ') && slug.len() >= 10 && slug != "open questions"
        {
            if let Some(id) = maybe_id {
                phrase_candidates.push((format!(" {slug} "), id.clone()));
            }
        }
    }

    let mut created_arrows = 0usize;
    let cites_type = ArrowType::parse("stet:cites")
        .ok_or_else(|| StoreError::Internal("stet:cites must parse".into()))?;

    // 1. Versioned essay series (`v1 -> v7 -> v8 -> v10` => `v10 supersedes v8 supersedes v7 supersedes v1`).
    let mut by_series: BTreeMap<String, Vec<(u32, String)>> = BTreeMap::new();
    for doc in &roots {
        if let Some((ref base, ver)) = doc.version_key {
            by_series
                .entry(base.clone())
                .or_default()
                .push((ver, doc.id.clone()));
        }
    }
    for (base, mut versions) in by_series {
        versions.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        versions.dedup_by(|a, b| a.0 == b.0);
        for pair in versions.windows(2) {
            let (old_v, ref old_id) = pair[0];
            let (new_v, ref new_id) = pair[1];
            if new_id != old_id {
                let rationale = format!("version series `{base}` v{new_v} supersedes v{old_v}");
                let (_, created) = ensure_associative_arrow_in_tx(
                    tx,
                    new_id,
                    old_id,
                    ArrowType::Supersedes,
                    false,
                    "stet:autowire",
                    &rationale,
                    now,
                )?;
                if created {
                    created_arrows += 1;
                }
            }
        }
    }

    // 2. Frontmatter & prose cross-document lineage declarations.
    for doc in &roots {
        let mut seen_cites = BTreeSet::new();
        for line in &doc.lines {
            let lower = line.to_ascii_lowercase();
            let raw_links = extract_raw_wikilink_targets(line);
            let resolved_links: Vec<String> = raw_links
                .iter()
                .filter_map(|r| resolve_doc_target(r, &slug_map))
                .filter(|tid| tid != &doc.id)
                .collect();

            // Rule A: YAML `synthesis_of:` / `synthesizes:`
            if lower.starts_with("synthesis_of:") || lower.starts_with("synthesizes:") {
                for tid in &resolved_links {
                    let (_, created) = ensure_associative_arrow_in_tx(
                        tx,
                        &doc.id,
                        tid,
                        ArrowType::Synthesizes,
                        doc.by_human,
                        "stet:autowire",
                        "frontmatter synthesis_of declaration",
                        now,
                    )?;
                    if created {
                        created_arrows += 1;
                    }
                }
                continue;
            }

            // Rule B: Header / status `reconciles ...` or `integrating ...`
            if doc.bare_slug != "index"
                && line.len() <= 360
                && (lower.contains("reconciles ")
                    || lower.contains("—integrating ")
                    || lower.contains(" integrating "))
            {
                let mut synth_targets: BTreeSet<String> = resolved_links.iter().cloned().collect();
                let padded_line = format!(" {} ", doc_lookup_slug(line));
                for (needle, tid) in &phrase_candidates {
                    if tid != &doc.id && padded_line.contains(needle) {
                        synth_targets.insert(tid.clone());
                    }
                }
                for tid in synth_targets {
                    let (_, created) = ensure_associative_arrow_in_tx(
                        tx,
                        &doc.id,
                        &tid,
                        ArrowType::Synthesizes,
                        false,
                        "stet:autowire",
                        "explicit reconciliation / synthesis statement",
                        now,
                    )?;
                    if created {
                        created_arrows += 1;
                    }
                }
            }

            // Rule C: Explicit `supersedes` / `revision of` / `absorbed into` / `Current statement`
            if lower.starts_with("supersedes:")
                || (lower.starts_with("lineage:")
                    && (lower.contains("revision of") || lower.contains("supersedes")))
            {
                let head_part = line
                    .split_once("see ")
                    .or_else(|| line.split_once("See "))
                    .map(|(h, _)| h)
                    .unwrap_or(line);
                for raw in extract_raw_wikilink_targets(head_part) {
                    if let Some(tid) = resolve_doc_target(&raw, &slug_map) {
                        if tid != doc.id {
                            let (_, created) = ensure_associative_arrow_in_tx(
                                tx,
                                &doc.id,
                                &tid,
                                ArrowType::Supersedes,
                                false,
                                "stet:autowire",
                                "frontmatter lineage supersession",
                                now,
                            )?;
                            if created {
                                created_arrows += 1;
                            }
                        }
                    }
                }
                continue;
            }

            if lower.contains("current statement") || lower.contains("superseded by") {
                for tid in &resolved_links {
                    let (_, created) = ensure_associative_arrow_in_tx(
                        tx,
                        tid,
                        &doc.id,
                        ArrowType::Supersedes,
                        false,
                        "stet:autowire",
                        "older note points to current superseding statement",
                        now,
                    )?;
                    if created {
                        created_arrows += 1;
                    }
                }
                continue;
            }

            if lower.contains("absorbed into this version") || lower.contains("supersedes [[") {
                for tid in &resolved_links {
                    let (_, created) = ensure_associative_arrow_in_tx(
                        tx,
                        &doc.id,
                        tid,
                        ArrowType::Supersedes,
                        false,
                        "stet:autowire",
                        "explicit supersession / absorption in prose",
                        now,
                    )?;
                    if created {
                        created_arrows += 1;
                    }
                }
                continue;
            }

            if lower.contains(" vs [[")
                && lower.contains("was superseded")
                && resolved_links.len() >= 2
                && resolved_links[0] != resolved_links[1]
            {
                let (_, created) = ensure_associative_arrow_in_tx(
                    tx,
                    &resolved_links[1],
                    &resolved_links[0],
                    ArrowType::Supersedes,
                    false,
                    "stet:autowire",
                    "audit note records earlier draft superseded",
                    now,
                )?;
                if created {
                    created_arrows += 1;
                }
                continue;
            }

            // Rule D: Explicit progression chain `[[A]] → [[B]]`
            if resolved_links.len() >= 2 && (line.contains("]] → [[") || line.contains("]] -> [["))
            {
                for pair in resolved_links.windows(2) {
                    if pair[0] != pair[1] {
                        let (_, created) = ensure_associative_arrow_in_tx(
                            tx,
                            &pair[0],
                            &pair[1],
                            ArrowType::Supports,
                            false,
                            "stet:autowire",
                            "explicit developmental progression chain (A → B)",
                            now,
                        )?;
                        if created {
                            created_arrows += 1;
                        }
                    }
                }
                continue;
            }

            // Rule E: General cross-essay `stet:cites` wikilink
            if doc.bare_slug != "index" {
                for tid in resolved_links {
                    seen_cites.insert(tid);
                }
            }
        }

        for tid in seen_cites {
            if !has_any_epistemic_arrow_in_tx(tx, &doc.id, &tid)? {
                let (_, created) = ensure_associative_arrow_in_tx(
                    tx,
                    &doc.id,
                    &tid,
                    cites_type.clone(),
                    false,
                    "stet:autowire",
                    "cross-essay wikilink citation",
                    now,
                )?;
                if created {
                    created_arrows += 1;
                }
            }
        }
    }

    Ok(created_arrows)
}

pub(crate) fn is_readable_target_in_tx(tx: &Transaction<'_>, id: &str) -> Result<bool, StoreError> {
    let node_vis: Option<(String, String, String, i64, i64)> = tx
        .query_row(
            "SELECT ev.effective_visibility, \
                    COALESCE(json_extract(n.meta_json, '$.ui_state'), ''), \
                    COALESCE(json_extract(n.local_meta_json, '$.ui_state'), ''), \
                    (COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) <> 0), \
                    EXISTS (SELECT 1 FROM arrows pa WHERE pa.source_id = n.id \
                            AND pa.role = 'causal' AND pa.type = 'replies_to' \
                            AND pa.status = 'pruned' \
                            AND (pa.author_pubkey = n.author_pubkey \
                                 OR pa.author_pubkey IN (SELECT pubkey FROM actors WHERE author_role = 'human'))) \
             FROM nodes n JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    if let Some((vis, meta_ui, local_ui, is_otr, pruned_reply)) = node_vis {
        return Ok(vis != "vault_only"
            && meta_ui != "pruned"
            && local_ui != "pruned"
            && is_otr == 0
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
                    let not_quarantined_pred =
                        super::retrieval::NOT_QUARANTINED_CONTEXT_ASSISTANT_PREDICATE;
                    let sql = format!(
                        "SELECT n.id FROM nodes n \
                         JOIN node_effective_visibility ev ON ev.node_id = n.id \
                         WHERE ev.effective_visibility <> 'vault_only' \
                           AND n.kind IN ('turn_user','turn_assistant','block','span','trace_gloss') \
                           AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
                           AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                           AND {not_quarantined_pred} \
                         ORDER BY n.created_at, n.id"
                    );
                    let mut stmt = tx.prepare(&sql)?;
                    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };
                let mut minted = 0usize;
                let mut arrows = 0usize;
                for rep in autowire_nodes_batch_in_tx(tx, &ids, now)? {
                    minted += rep.minted_memes;
                    arrows += rep.created_arrows;
                }
                if !request.dry_run {
                    arrows += wire_cross_document_ontology_in_tx(tx, now)?;
                }
                let motifs = if request.dry_run {
                    Vec::new()
                } else {
                    super::protocol::promote_recurring_motifs_in_tx(tx, now)?
                };
                Ok((ids.len(), minted, arrows, motifs))
            })?;

        let mut llm_summary = if request.llm {
            let s = self.run_llm_ontology_pass(
                request.limit.unwrap_or(24),
                request.dry_run,
                request.force,
            )?;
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

        let synth_summary = if request.synthesize_memes {
            let s = self.run_meme_synthesis_pass(
                request.limit.unwrap_or(200),
                request.dry_run,
                request.force,
            )?;
            created_arrows += s.equivalence_arrows;
            llm_summary.batches += s.batches;
            if llm_summary.model.is_none() {
                llm_summary.model = s.model.clone();
            }
            if llm_summary.skipped_reason.is_none() && !request.llm {
                llm_summary.skipped_reason = s.skipped_reason.clone();
            }
            s
        } else {
            super::routing::MemeSynthesisSummary::default()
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
            synthesized_memes: synth_summary.synthesized_memes,
            equivalence_arrows: synth_summary.equivalence_arrows,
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

                // 2. Enforce per-model posture policy AND global trailing-hour MCP bot node cap (`20/hr`).
                let bot = ensure_derived_actor_in_tx(tx, AuthorRole::Bot, &bot_label)?;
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
                        MAX_PROPOSED_BOT_NODES_PER_HOUR
                    }
                };
                let hourly_cap = if let Some(ref m_id) = clean_model {
                    let eff = super::posture::resolve_effective_model_policy_in(
                        tx,
                        ActiveProfile::Revising,
                        m_id,
                    )?;
                    cap_for_eff(&eff)
                } else {
                    // Unlabelled `model: None` callers must not bypass restrictive
                    // `model_posture_policies` OR empirically `auto_adapted` skeptical models
                    // from `compute_ai_posture_by_model_in`.
                    let mut cap = MAX_PROPOSED_BOT_NODES_PER_HOUR;
                    for eff in super::posture::resolve_all_effective_model_policies_in(
                        tx,
                        ActiveProfile::Revising,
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
                let model_pubkeys = super::posture::matching_bot_actor_pubkeys_in(
                    tx,
                    &bot.pubkey,
                    clean_model.as_deref(),
                )?;
                let since = now.saturating_sub(ONE_HOUR_MS);
                let mut recent_count = 0i64;
                for pk in &model_pubkeys {
                    let n: i64 = tx.query_row(
                        "SELECT count(*) FROM nodes \
                         WHERE author_pubkey = ?1 AND created_at >= ?2 \
                           AND COALESCE(json_extract(meta_json, '$.ui_state'), '') <> 'pruned' \
                           AND COALESCE(json_extract(local_meta_json, '$.ui_state'), '') <> 'pruned'",
                        params![pk, since],
                        |r| r.get(0),
                    )?;
                    recent_count += n.max(0);
                }
                if recent_count as usize >= hourly_cap {
                    return Ok(Err(McpToolError::OverBudget {
                        node_id: bot_label.clone(),
                        open: recent_count as usize,
                        max: hourly_cap,
                    }));
                }

                // Global trailing-hour cap across ALL MCP bot actors so rotating arbitrary `model`
                // strings cannot bypass the `20/hr` ceiling.
                let global_recent_count: i64 = tx.query_row(
                    "SELECT count(*) FROM nodes \
                     WHERE author_pubkey IN (SELECT pubkey FROM actors WHERE author_role = 'bot') \
                       AND COALESCE(json_extract(meta_json, '$.origin'), '') = 'stet-mcp' \
                       AND created_at >= ?1 \
                       AND COALESCE(json_extract(meta_json, '$.ui_state'), '') <> 'pruned' \
                       AND COALESCE(json_extract(local_meta_json, '$.ui_state'), '') <> 'pruned'",
                    params![since],
                    |r| r.get(0),
                )?;
                if global_recent_count.max(0) as usize >= MAX_PROPOSED_BOT_NODES_PER_HOUR {
                    return Ok(Err(McpToolError::OverBudget {
                        node_id: "stet-mcp".to_owned(),
                        open: global_recent_count.max(0) as usize,
                        max: MAX_PROPOSED_BOT_NODES_PER_HOUR,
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
