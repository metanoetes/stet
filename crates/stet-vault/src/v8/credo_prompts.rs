//! Deterministic Mermaid Credo DAG compilation, read-only Hermes prompt backfill, batched
//! `TurnUser` prompt-quote ingestion, and MCP-ready Layer 2 meme-web / chronology queries.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::StoreError;

use super::model::{
    canonical_heads, ArrowRole, ArrowStatus, ArrowType, AttestationStanding, AuthorRole, NewArrow,
    NewNode, Node, NodeKind, Visibility,
};
use super::protocol::{
    insert_root_attestation_in_tx, merge_meme_quote_glosses_in_tx,
    upsert_witness_if_source_node_in_tx, MemeQuoteGloss,
};
use super::routing::{
    format_epoch_ms_iso_date, format_provenance_pair, is_arrow_pruned_in_conn,
    is_node_hidden_or_pruned_in_conn, resolve_block_provenance_in_conn,
    resolve_essay_authored_at_in_conn, resolve_essay_provenance_in_conn, ChronologyAuditReport,
    ChronologyFinding, EssayArgumentMap, EssayMemeItem, MemeArgumentWeb, MemeRelationItem,
    QuoteProvenance, WebMemeEdge, WebMemeNode,
};
use super::signing;
use super::{
    arrow_in_tx, ensure_derived_actor_in_tx, insert_arrow_returning_id_in_tx,
    insert_node_with_local_meta_in_tx, node_in_tx, now_ms, root_seed, row_to_node, Vault,
    NODE_COLUMNS,
};

// ---- Deterministic Mermaid Flowchart Credo Parser -------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MermaidCredoNode {
    pub code: String,
    pub proposition: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citations: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MermaidCredoEdge {
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedMermaidCredo {
    pub nodes: Vec<MermaidCredoNode>,
    pub edges: Vec<MermaidCredoEdge>,
    pub root_codes: Vec<String>,
}

/// Extract the first fenced ```` ```mermaid ```` block whose header begins with `flowchart` or
/// `graph`, if present.
pub fn extract_mermaid_flowchart_block(markdown: &str) -> Option<String> {
    let mut in_mermaid = false;
    let mut buf = Vec::new();
    for line in markdown.lines() {
        let trimmed = line.trim();
        if !in_mermaid {
            if let Some(rest) = trimmed.strip_prefix("```") {
                if rest.trim().eq_ignore_ascii_case("mermaid") {
                    in_mermaid = true;
                    buf.clear();
                }
            }
        } else if trimmed.starts_with("```") {
            let body = buf.join("\n");
            let first_non_empty = body
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with("%%"))
                .unwrap_or("");
            let lower = first_non_empty.to_ascii_lowercase();
            if lower.starts_with("flowchart") || lower.starts_with("graph") {
                return Some(body);
            }
            in_mermaid = false;
            buf.clear();
        } else {
            buf.push(line);
        }
    }
    None
}

/// Return `true` when YAML frontmatter declares `type: credo` (case-insensitive).
pub fn is_credo_frontmatter(markdown: &str) -> bool {
    let trimmed = markdown.trim_start();
    let Some(after_open) = trimmed.strip_prefix("---") else {
        return false;
    };
    let Some(end_idx) = after_open.find("\n---") else {
        return false;
    };
    let yaml = &after_open[..end_idx];
    for line in yaml.lines() {
        let lt = line.trim();
        if lt
            .as_bytes()
            .get(..5)
            .is_some_and(|h| h.eq_ignore_ascii_case(b"type:"))
        {
            let val = lt[5..]
                .trim()
                .trim_matches(|c: char| c == '"' || c == '\'')
                .trim();
            if val.eq_ignore_ascii_case("credo") {
                return true;
            }
        }
    }
    false
}

/// Split a single Mermaid line on the first top-level arrow operator (`-->`, `-.->`, `==>`, `---`)
/// outside quoted node labels, returning `(left, optional_edge_label, right)`.
fn split_mermaid_arrow(line: &str) -> Option<(String, Option<String>, String)> {
    let mut in_quote = false;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quote {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quote = !in_quote;
            continue;
        }
        if !in_quote {
            let rest = &line[i..];
            let op_len = if rest.starts_with("-.->") {
                Some(4)
            } else if rest.starts_with("-->") || rest.starts_with("==>") || rest.starts_with("---")
            {
                Some(3)
            } else {
                None
            };
            if let Some(olen) = op_len {
                let left = line[..i].trim().to_owned();
                let mut right_str = line[i + olen..].trim();
                let mut edge_label = None;
                if let Some(after_pipe) = right_str.strip_prefix('|') {
                    if let Some(end_pipe) = after_pipe.find('|') {
                        let lbl = after_pipe[..end_pipe].trim();
                        if !lbl.is_empty() {
                            edge_label = Some(lbl.to_owned());
                        }
                        right_str = after_pipe[end_pipe + 1..].trim();
                    }
                }
                if !left.is_empty() && !right_str.is_empty() {
                    return Some((left, edge_label, right_str.to_owned()));
                }
            }
        }
    }
    None
}

type ParsedMermaidToken = (String, Option<(String, Option<String>)>);

/// Parse one Mermaid node token such as `R["Jesus is Lord\nRom 10:9"]` or bare `Heart` into
/// `(code, Option<(proposition, Option<citations>)>)`.
fn parse_mermaid_node_token(token: &str) -> Option<ParsedMermaidToken> {
    let trimmed = token.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        return None;
    }
    let code_end = trimmed
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(trimmed.len());
    let code = trimmed[..code_end].trim();
    if code.is_empty() {
        return None;
    }
    let rest = trimmed[code_end..].trim();
    if rest.is_empty() {
        return Some((code.to_owned(), None));
    }

    // Extract label inside `["..."]`, `("...")`, `{"..."}`, or `[...]`
    let inner = if let Some(q1) = rest.find('"') {
        let after = &rest[q1 + 1..];
        let mut out = String::new();
        let mut chars = after.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(&nxt) = chars.peek() {
                    match nxt {
                        'n' => {
                            chars.next();
                            out.push('\n');
                            continue;
                        }
                        '"' | '\\' => {
                            chars.next();
                            out.push(nxt);
                            continue;
                        }
                        _ => {}
                    }
                }
                out.push(c);
            } else if c == '"' {
                break;
            } else {
                out.push(c);
            }
        }
        out
    } else if let Some(open) = rest.strip_prefix('[') {
        open.trim_end_matches(']').replace("\\n", "\n")
    } else if let Some(open) = rest.strip_prefix('(') {
        open.trim_end_matches(')').replace("\\n", "\n")
    } else {
        return Some((code.to_owned(), None));
    };

    let normalized = inner
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("<br>", "\n");
    let lines: Vec<&str> = normalized
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let proposition = lines.first().copied()?.to_owned();
    let citations = if lines.len() > 1 {
        Some(lines[1..].join("; "))
    } else {
        None
    };
    Some((code.to_owned(), Some((proposition, citations))))
}

/// Deterministically parse a Mermaid `flowchart` / `graph` block (or Markdown containing one) into
/// standalone propositions, scriptural/source citations, and deduplicated directed edges.
pub fn parse_mermaid_credo(input: &str) -> Option<ParsedMermaidCredo> {
    let fenced = extract_mermaid_flowchart_block(input);
    let body = match fenced {
        Some(b) => b,
        None => {
            let first = input
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with("%%"))
                .unwrap_or("")
                .to_ascii_lowercase();
            if !(first.starts_with("flowchart") || first.starts_with("graph")) {
                return None;
            }
            input.to_owned()
        }
    };
    let mut node_order: Vec<String> = Vec::new();
    let mut node_map: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
    let mut edges: Vec<MermaidCredoEdge> = Vec::new();
    let mut seen_edges: BTreeSet<(String, String)> = BTreeSet::new();

    let mut register_token = |tok: &str| -> Option<String> {
        let (code, maybe_label) = parse_mermaid_node_token(tok)?;
        if !node_order.contains(&code) {
            node_order.push(code.clone());
        }
        if let Some((prop, cites)) = maybe_label {
            node_map.insert(code.clone(), (prop, cites));
        }
        Some(code)
    };

    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        let low = line.to_ascii_lowercase();
        if low.starts_with("flowchart ")
            || low == "flowchart"
            || low.starts_with("graph ")
            || low == "graph"
            || low.starts_with("subgraph ")
            || low == "end"
            || low.starts_with("classdef ")
            || low.starts_with("class ")
            || low.starts_with("style ")
            || low.starts_with("linkstyle ")
            || low.starts_with("click ")
        {
            continue;
        }

        if let Some((left, edge_label, right)) = split_mermaid_arrow(line) {
            // Support chained edges `A --> B --> C` as well as standard `A --> B`.
            let Some(mut prev_code) = register_token(&left) else {
                continue;
            };
            let mut cur_label = edge_label;
            let mut rem = right;
            loop {
                if let Some((mid, next_label, tail)) = split_mermaid_arrow(&rem) {
                    if let Some(mid_code) = register_token(&mid) {
                        if prev_code != mid_code
                            && seen_edges.insert((prev_code.clone(), mid_code.clone()))
                        {
                            edges.push(MermaidCredoEdge {
                                from: prev_code.clone(),
                                to: mid_code.clone(),
                                label: cur_label.take(),
                            });
                        }
                        prev_code = mid_code;
                    }
                    cur_label = next_label;
                    rem = tail;
                } else {
                    if let Some(dst_code) = register_token(&rem) {
                        if prev_code != dst_code
                            && seen_edges.insert((prev_code.clone(), dst_code.clone()))
                        {
                            edges.push(MermaidCredoEdge {
                                from: prev_code,
                                to: dst_code,
                                label: cur_label,
                            });
                        }
                    }
                    break;
                }
            }
        } else {
            let _ = register_token(line);
        }
    }

    let mut nodes: Vec<MermaidCredoNode> = Vec::new();
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
    for code in &node_order {
        let (proposition, citations) = node_map
            .get(code)
            .cloned()
            .unwrap_or_else(|| (code.clone(), None));
        in_degree.insert(code.clone(), 0);
        nodes.push(MermaidCredoNode {
            code: code.clone(),
            proposition,
            citations,
        });
    }
    if nodes.is_empty() || (edges.is_empty() && node_map.is_empty()) {
        return None;
    }
    for e in &edges {
        if let Some(deg) = in_degree.get_mut(&e.to) {
            *deg += 1;
        }
    }
    let mut root_codes: Vec<String> = node_order
        .iter()
        .filter(|c| in_degree.get(*c).copied().unwrap_or(0) == 0)
        .cloned()
        .collect();
    if root_codes.is_empty() {
        root_codes.push(nodes[0].code.clone());
    }

    Some(ParsedMermaidCredo {
        nodes,
        edges,
        root_codes,
    })
}

/// Outcome of deterministically ingesting a Mermaid Credo DAG into SQLCipher.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MermaidCredoIngestOutcome {
    pub doc_id: String,
    pub ingested_nodes: usize,
    pub ingested_arrows: usize,
    pub skipped_duplicates: usize,
    pub minted_memes: usize,
    pub reused_memes: usize,
    pub entailment_arrows: usize,
}

// ---- Read-Only Hermes Prompt Reader & Batched Turn Ingest -----------------------------------

/// One raw user prompt read directly (read-only) from `~/.hermes/state.db`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HermesPromptRow {
    pub message_id: i64,
    pub session_id: String,
    pub content: String,
    pub timestamp_ms: i64,
}

/// Read all active `role = 'user'` messages from a Hermes `state.db` SQLite file in strict
/// read-only mode (`SQLITE_OPEN_READ_ONLY`, never locking or writing to Hermes).
pub fn read_hermes_user_prompts_readonly(
    db_path: &Path,
) -> Result<Vec<HermesPromptRow>, StoreError> {
    if !db_path.is_file() {
        return Err(StoreError::InvalidInput(format!(
            "Hermes state database not found at {}",
            db_path.display()
        )));
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.pragma_update(None, "query_only", "ON")?;
    let mut stmt = conn.prepare(
        "SELECT id, session_id, content, timestamp \
         FROM messages \
         WHERE role = 'user' \
           AND COALESCE(active, 1) = 1 \
           AND content IS NOT NULL \
           AND length(trim(content)) > 0 \
         ORDER BY timestamp ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        let raw_ts: f64 = r.get(3)?;
        let ts_ms = if raw_ts < 100_000_000_000.0 {
            (raw_ts * 1000.0).round() as i64
        } else {
            raw_ts.round() as i64
        };
        Ok(HermesPromptRow {
            message_id: r.get(0)?,
            session_id: r.get(1)?,
            content: r.get(2)?,
            timestamp_ms: ts_ms.max(0),
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// `(root_node_ids, ingested_nodes, ingested_arrows, skipped_duplicates, autowired_memes, autowired_arrows)`.
pub type TurnsBatchIngestSummary = (Vec<String>, usize, usize, usize, usize, usize);

/// One prepared turn item for atomic batched ingestion.
#[derive(Clone, Debug)]
pub struct PreparedTurnNode {
    pub node: NewNode,
    pub local_meta_json: String,
    pub replies_to_prev_in_session: bool,
    pub session_key: String,
}

// ---- MCP / Daemon Layer 2 Query Structs (`get_meme_web`, `get_chronology_findings`) ---------

/// One captured human `TurnUser` prompt quote surfaced alongside Layer 2 `#meme` nodes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptQuoteHit {
    pub node_id: String,
    pub content: String,
    pub created_at: i64,
    pub date_iso: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub author_label: String,
    pub traced: bool,
}

/// Request payload for `get_meme_web` RPC / MCP tool.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemeWebQueryRequest {
    #[serde(default)]
    pub essay_filters: Vec<String>,
    #[serde(default)]
    pub grounding: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub include_prompt_quotes: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Filtered, MCP-sized view of the Layer 2 pure-`#meme` web plus matching human prompt quotes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemeWebQueryResponse {
    pub essays: Vec<super::routing::WebEssaySummary>,
    pub total_memes: usize,
    pub total_edges: usize,
    pub shared_meme_count: usize,
    pub memes: Vec<WebMemeNode>,
    pub edges: Vec<WebMemeEdge>,
    pub chronology_findings: Vec<ChronologyFinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompt_quotes: Vec<PromptQuoteHit>,
    /// Unread/surfaced salient crawler findings anchored to the returned `#meme`s.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subconscious_inbox: Vec<super::memome::RegionInboxItem>,
}

/// Request payload for `get_chronology_findings` RPC / MCP tool.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChronologyFindingsRequest {
    #[serde(default)]
    pub essay: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub provenance_pair: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Chronological contradiction, mind-change (`supersedes`), and refinement ledger across readable essays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChronologyFindingsResponse {
    pub total_findings: usize,
    pub contradiction_count: usize,
    pub supersession_count: usize,
    pub refinement_count: usize,
    pub findings: Vec<ChronologyFinding>,
}

fn insert_node_idem_in_tx(
    tx: &Transaction<'_>,
    mut input: NewNode,
    local_meta: &str,
) -> Result<(String, bool), StoreError> {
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
}

fn insert_arrow_idem_in_tx(
    tx: &Transaction<'_>,
    mut input: NewArrow,
) -> Result<(String, bool), StoreError> {
    input.id.clear();
    let base = match &input.rationale {
        Some(r) => json!({ "rationale": r }),
        None => json!({}),
    };
    let merged_meta = super::merge_meta(base, input.meta_json.as_deref())?;
    let expected_id = signing::compute_arrow_id(&input, &merged_meta);
    if arrow_in_tx(tx, &expected_id)?.is_some() {
        return Ok((expected_id, false));
    }
    let inserted_id = insert_arrow_returning_id_in_tx(tx, &input)?;
    Ok((inserted_id, true))
}

fn ensure_credo_meme_in_tx(
    tx: &Transaction<'_>,
    normalized_label: &str,
    visibility: Visibility,
    by_human: bool,
    root_pubkey: &str,
    now: i64,
) -> Result<(String, bool), StoreError> {
    if visibility == Visibility::VaultOnly {
        let existing: Option<String> = tx
            .query_row(
                "SELECT n.id FROM nodes n \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE n.kind = 'meme' AND LOWER(TRIM(n.content)) = ?1 \
                   AND n.visibility = 'vault_only' \
                   AND ev.effective_visibility = 'vault_only' \
                   AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
                   AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                 ORDER BY n.created_at, n.id LIMIT 1",
                params![normalized_label],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            return Ok((id, false));
        }
        return insert_node_idem_in_tx(
            tx,
            NewNode {
                id: String::new(),
                kind: NodeKind::Meme,
                author_pubkey: root_pubkey.to_owned(),
                parent_id: None,
                span: None,
                content: normalized_label.to_owned(),
                visibility: Visibility::VaultOnly,
                publish_after: None,
                heads: Vec::new(),
                meta_json: Some(
                    json!({
                        "meme_slug": normalized_label,
                        "credo_scope": "vault_only",
                    })
                    .to_string(),
                ),
                created_at: now,
            },
            "{}",
        );
    }

    let existing: Option<String> = tx
        .query_row(
            "SELECT n.id FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.kind = 'meme' AND LOWER(TRIM(n.content)) = ?1 \
               AND ev.effective_visibility <> 'vault_only' \
               AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
               AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
             ORDER BY n.created_at, n.id LIMIT 1",
            params![normalized_label],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        return Ok((id, false));
    }
    let author_pubkey = if by_human {
        root_pubkey.to_owned()
    } else {
        ensure_derived_actor_in_tx(tx, AuthorRole::Bot, "stet:autowire")?.pubkey
    };
    insert_node_idem_in_tx(
        tx,
        NewNode {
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
    )
}

/// Default character threshold separating `micro` from `substantive` prompts at read, embedding,
/// and Taste Profile analysis time. Capture itself is lossless (`min_chars = 0`).
pub const MICRO_PROMPT_MAX_CHARS: usize = 10;

/// Return `true` when `text` is a short/operational prompt (`< 10` chars, single-token `/cmd`, or
/// routine ack like `"go"`, `"ok"`, `"proceed"`, `"commit"`).
///
/// This classifier is used for **read-time and index-time gating** (Author Taste Profile, neural
/// embedding backfill, and default unqueried prompt-quote lists) — never to drop human utterances
/// at capture time.
pub fn is_micro_prompt_text(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.chars().count() < MICRO_PROMPT_MAX_CHARS {
        return true;
    }
    if trimmed.starts_with('/') && !trimmed.contains(' ') {
        return true;
    }
    let low = trimmed
        .to_ascii_lowercase()
        .trim_end_matches(['.', '!', '?'])
        .to_owned();
    matches!(
        low.as_str(),
        "ok" | "okay"
            | "yes"
            | "no"
            | "y"
            | "n"
            | "sure"
            | "proceed"
            | "continue"
            | "go"
            | "status"
            | "stuats"
            | "commit"
            | "commit, then proceed"
            | "thanks"
            | "thank you"
            | "done"
            | "k"
            | "kk"
            | "yep"
            | "nope"
            | "approved"
            | "lgtm"
            | "prcoeed"
            | "all 3"
            | "actually 3"
            | "act ually 3"
    )
}

/// Canonical `local_meta_json.prompt_signal` label (`"micro"` or `"substantive"`).
pub fn prompt_signal_class(text: &str) -> &'static str {
    if is_micro_prompt_text(text) {
        "micro"
    } else {
        "substantive"
    }
}

/// Return `true` when a node's `meta_json` records non-trivial composition friction or revision
/// (e.g., typing and deleting text before settling on a short prompt).
pub fn meta_has_prompt_friction(meta_json: &str) -> bool {
    let Ok(val) = serde_json::from_str::<Value>(meta_json) else {
        return false;
    };
    let deleted = val
        .get("trace_stats")
        .and_then(|s| s.get("deleted_chars"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let high_friction = val
        .get("trace_stats")
        .and_then(|s| s.get("high_friction_bursts"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let revision_count = val
        .get("trace")
        .and_then(|t| t.get("revision_count"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    deleted >= 6 || high_friction >= 1 || revision_count >= 1
}

/// Return `true` when a `TurnUser` node is a low-entropy micro prompt without composition friction.
pub fn is_micro_turn_node(content: &str, meta_json: &str, local_meta_json: &str) -> bool {
    if meta_has_prompt_friction(meta_json) {
        return false;
    }
    if let Ok(val) = serde_json::from_str::<Value>(local_meta_json) {
        if let Some(sig) = val.get("prompt_signal").and_then(Value::as_str) {
            return sig == "micro";
        }
    }
    is_micro_prompt_text(content)
}

pub(crate) fn query_matching_prompt_quotes_in_conn(
    conn: &Connection,
    query: Option<&str>,
    limit: usize,
) -> Result<Vec<PromptQuoteHit>, StoreError> {
    let cap = limit.clamp(1, 40);
    let query_trimmed = query.map(str::trim).filter(|s| !s.is_empty());
    let mut terms: Vec<String> = query_trimmed
        .unwrap_or("")
        .split(|c: char| !c.is_alphanumeric())
        .map(|s| s.trim().to_lowercase())
        .filter(|s| s.chars().count() >= 2)
        .collect();
    if terms.is_empty() {
        if let Some(q) = query_trimmed {
            terms.push(q.to_lowercase());
        }
    }

    let rows: Vec<Node> = if query_trimmed.is_none() {
        // Browsing recent prompt quotes without a search query: exclude low-entropy micro acks in
        // SQL so they never crowd out substantive or high-friction prompts from the 400-row window.
        let sql = format!(
            "SELECT {NODE_COLUMNS} FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.kind = 'turn_user' \
               AND n.author_role = 'human' \
               AND {} \
               AND ( \
                 (COALESCE(json_extract(n.local_meta_json, '$.prompt_signal'), '') <> 'micro' \
                  AND length(trim(n.content)) >= {MICRO_PROMPT_MAX_CHARS}) \
                 OR COALESCE(json_extract(n.meta_json, '$.trace_stats.deleted_chars'), 0) >= 6 \
                 OR COALESCE(json_extract(n.meta_json, '$.trace_stats.high_friction_bursts'), 0) >= 1 \
                 OR COALESCE(json_extract(n.meta_json, '$.trace.revision_count'), 0) >= 1 \
               ) \
             ORDER BY n.created_at DESC, n.id DESC LIMIT 400",
            super::retrieval::READABLE_PREDICATE
        );
        let mut stmt = conn.prepare(&sql)?;
        let out = stmt
            .query_map([], row_to_node)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out
    } else if !terms.is_empty() && terms.len() <= 16 && terms.iter().all(|t| t.is_ascii()) {
        // Push ASCII substring filtering down into SQL BEFORE LIMIT so high-volume short prompts
        // (`"go"`, `"ok"`, etc.) can never evict older matching prompts from the recall window,
        // while still allowing exact queries against short prompts (`"stop"`, `"revert"`, etc.).
        let predicates: Vec<String> = (1..=terms.len())
            .map(|idx| format!("instr(lower(n.content), ?{idx}) > 0"))
            .collect();
        let sql = format!(
            "SELECT {NODE_COLUMNS} FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.kind = 'turn_user' \
               AND n.author_role = 'human' \
               AND {} \
               AND ({}) \
             ORDER BY n.created_at DESC, n.id DESC LIMIT 400",
            super::retrieval::READABLE_PREDICATE,
            predicates.join(" OR ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let out = stmt
            .query_map(rusqlite::params_from_iter(terms.iter()), row_to_node)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out
    } else {
        // Fallback for non-ASCII or very long queries: scan a generous window and fold Unicode in Rust.
        let sql = format!(
            "SELECT {NODE_COLUMNS} FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.kind = 'turn_user' \
               AND n.author_role = 'human' \
               AND {} \
             ORDER BY n.created_at DESC, n.id DESC LIMIT 4000",
            super::retrieval::READABLE_PREDICATE
        );
        let mut stmt = conn.prepare(&sql)?;
        let out = stmt
            .query_map([], row_to_node)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out
    };

    let mut scored: Vec<(usize, bool, i64, PromptQuoteHit)> = Vec::new();
    for node in rows {
        let is_micro = is_micro_turn_node(&node.content, &node.meta_json, &node.local_meta_json);
        if query_trimmed.is_none() && is_micro {
            continue;
        }
        let low = node.content.to_lowercase();
        let hits = if query_trimmed.is_none() {
            1
        } else {
            terms.iter().filter(|t| low.contains(t.as_str())).count()
        };
        if hits == 0 {
            continue;
        }
        let prov = resolve_block_provenance_in_conn(conn, &node, None);
        let meta_val = serde_json::from_str::<Value>(&node.meta_json).ok();
        let host = meta_val
            .as_ref()
            .and_then(|v| v.get("host").and_then(Value::as_str))
            .map(ToOwned::to_owned);
        let session_id = meta_val
            .as_ref()
            .and_then(|v| v.get("session_id").and_then(Value::as_str))
            .map(ToOwned::to_owned);
        scored.push((
            hits,
            !is_micro,
            node.created_at,
            PromptQuoteHit {
                node_id: node.id,
                content: node.content,
                created_at: node.created_at,
                date_iso: format_epoch_ms_iso_date(node.created_at),
                host,
                session_id,
                author_label: prov.author_label,
                traced: prov.traced,
            },
        ));
    }
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.2.cmp(&a.2))
    });
    Ok(scored.into_iter().take(cap).map(|(_, _, _, h)| h).collect())
}

impl Vault {
    /// Atomically compile a parsed Mermaid Credo flowchart DAG into verbatim human-signed blocks,
    /// standalone `#meme` nodes, `stet:thesis_of` root links, `stet:entails` directed arrows, and
    /// an immediately queryable `EssayArgumentMap` (zero LLM call, zero truncation).
    #[allow(clippy::too_many_arguments)]
    pub fn ingest_mermaid_credo_atomic(
        &self,
        source_ref: String,
        display_title: String,
        raw_markdown: String,
        authored_at: i64,
        date_source: String,
        visibility: Visibility,
        doc_author_pubkey: String,
        essay_prov: QuoteProvenance,
        parsed: ParsedMermaidCredo,
    ) -> Result<MermaidCredoIngestOutcome, StoreError> {
        self.writer.write_value(move |tx| {
            let now = now_ms();
            let (root_pubkey, _) = root_seed(tx)?;
            let mut ingested_nodes = 0usize;
            let mut ingested_arrows = 0usize;
            let mut skipped_duplicates = 0usize;
            let mut minted_memes = 0usize;
            let mut reused_memes = 0usize;
            let mut entailment_arrows = 0usize;

            let doc_meta = json!({
                "source_ref": source_ref,
                "ingest_format": "mermaid",
                "node_count": parsed.nodes.len(),
                "edge_count": parsed.edges.len(),
                "date_source": date_source,
                "provenance_role": essay_prov.author_role,
                "provenance_label": essay_prov.author_label,
                "provenance_source": "mermaid_credo",
            })
            .to_string();
            let doc_summary = format!(
                "# {}\n\nMermaid Credo DAG ({} propositions, {} entailments).",
                display_title,
                parsed.nodes.len(),
                parsed.edges.len()
            );
            let doc_local_init = json!({
                "ui_state": "canon",
                "essay": true,
                "credo": true,
                "title": display_title,
                "authored_at": authored_at,
                "date_source": date_source,
                "provenance_role": essay_prov.author_role,
                "provenance_label": essay_prov.author_label,
                "provenance_source": "mermaid_credo",
                "raw_source_chars": raw_markdown.chars().count(),
            })
            .to_string();

            let (doc_id, doc_inserted) = insert_node_idem_in_tx(
                tx,
                NewNode {
                    id: String::new(),
                    kind: NodeKind::Block,
                    author_pubkey: doc_author_pubkey.clone(),
                    parent_id: None,
                    span: None,
                    content: doc_summary,
                    visibility,
                    publish_after: None,
                    heads: vec![],
                    meta_json: Some(doc_meta),
                    created_at: authored_at,
                },
                &doc_local_init,
            )?;
            if doc_inserted {
                ingested_nodes += 1;
            } else {
                skipped_duplicates += 1;
            }

            let by_human = essay_prov.author_role == "human";
            let mut code_to_meme: BTreeMap<String, (String, String, String)> = BTreeMap::new();
            let mut essay_memes: Vec<EssayMemeItem> = Vec::with_capacity(parsed.nodes.len());
            let mut thesis_meme_ids: Vec<String> = Vec::new();
            let mut relations: Vec<MemeRelationItem> = Vec::new();

            for (idx, mnode) in parsed.nodes.iter().enumerate() {
                let ts = authored_at + (idx as i64) + 1;
                let block_text = match &mnode.citations {
                    Some(cites) => format!("{}\n{}", mnode.proposition, cites),
                    None => mnode.proposition.clone(),
                };
                let blk_meta = json!({
                    "source_ref": source_ref,
                    "ordinal": idx,
                    "markdown_kind": "credo_node",
                    "credo_code": mnode.code,
                    "citations": mnode.citations,
                    "provenance_role": essay_prov.author_role,
                    "provenance_label": essay_prov.author_label,
                    "provenance_source": "mermaid_credo",
                })
                .to_string();

                let (blk_id, blk_inserted) = insert_node_idem_in_tx(
                    tx,
                    NewNode {
                        id: String::new(),
                        kind: NodeKind::Block,
                        author_pubkey: doc_author_pubkey.clone(),
                        parent_id: Some(doc_id.clone()),
                        span: None,
                        content: block_text.clone(),
                        visibility,
                        publish_after: None,
                        heads: vec![],
                        meta_json: Some(blk_meta),
                        created_at: ts,
                    },
                    r#"{"ui_state":"canon"}"#,
                )?;
                if blk_inserted {
                    ingested_nodes += 1;
                } else {
                    skipped_duplicates += 1;
                }

                // `structural.contains` from Credo root -> proposition block
                let (c_aid, c_ins) = insert_arrow_idem_in_tx(
                    tx,
                    NewArrow {
                        id: String::new(),
                        source_id: doc_id.clone(),
                        target_id: blk_id.clone(),
                        role: ArrowRole::Structural,
                        arrow_type: ArrowType::Contains,
                        author_pubkey: root_pubkey.clone(),
                        status: ArrowStatus::Canon,
                        rationale: Some(format!("credo node {}", mnode.code)),
                        meta_json: None,
                        valid_from: ts,
                        valid_until: None,
                        created_at: ts,
                    },
                )?;
                if c_ins {
                    insert_root_attestation_in_tx(
                        tx,
                        &c_aid,
                        AttestationStanding::Canon,
                        None,
                        ts,
                    )?;
                    upsert_witness_if_source_node_in_tx(tx, &doc_id, &c_aid, true, ts)?;
                    ingested_arrows += 1;
                } else {
                    skipped_duplicates += 1;
                }

                // Standalone `#meme` node for the Credo proposition (strictly visibility-scoped so
                // `vault_only` Credos never mint or mutate `public` `#meme` hubs).
                let meme_label = mnode.proposition.trim().to_lowercase();
                let (meme_id, newly_minted) = ensure_credo_meme_in_tx(
                    tx,
                    &meme_label,
                    visibility,
                    by_human,
                    &root_pubkey,
                    ts,
                )?;
                if newly_minted {
                    minted_memes += 1;
                } else {
                    reused_memes += 1;
                }

                let citation_gloss = mnode
                    .citations
                    .as_deref()
                    .map(|c| format!("Credo proposition [{}] citing {c}", mnode.code))
                    .unwrap_or_else(|| format!("Credo proposition [{}]", mnode.code));
                let formula = mnode
                    .citations
                    .as_deref()
                    .map(|c| format!("{} — {}", mnode.code, c));
                let gloss = MemeQuoteGloss {
                    block_id: blk_id.clone(),
                    essay: Some(display_title.clone()),
                    authored_at: Some(authored_at),
                    author_role: Some(essay_prov.author_role.clone()),
                    author_label: Some(essay_prov.author_label.clone()),
                    traced: Some(essay_prov.traced),
                    provenance_source: Some("mermaid_credo".to_owned()),
                    quote: mnode.proposition.clone(),
                    translation: citation_gloss.clone(),
                };
                merge_meme_quote_glosses_in_tx(
                    tx,
                    &meme_id,
                    Some(&mnode.proposition),
                    formula.as_deref(),
                    &[gloss],
                )?;

                // `associative.tagged_with` block -> meme
                let (t_aid, t_ins) = insert_arrow_idem_in_tx(
                    tx,
                    NewArrow {
                        id: String::new(),
                        source_id: blk_id.clone(),
                        target_id: meme_id.clone(),
                        role: ArrowRole::Associative,
                        arrow_type: ArrowType::TaggedWith,
                        author_pubkey: root_pubkey.clone(),
                        status: ArrowStatus::Canon,
                        rationale: Some(format!("credo proposition [{}]", mnode.code)),
                        meta_json: None,
                        valid_from: ts,
                        valid_until: None,
                        created_at: ts,
                    },
                )?;
                if t_ins {
                    insert_root_attestation_in_tx(
                        tx,
                        &t_aid,
                        AttestationStanding::Canon,
                        None,
                        ts,
                    )?;
                    upsert_witness_if_source_node_in_tx(tx, &blk_id, &t_aid, true, ts)?;
                    ingested_arrows += 1;
                } else {
                    skipped_duplicates += 1;
                }

                // Root nodes (`in_degree == 0`, e.g. `R`: "Jesus is Lord") get `stet:thesis_of`
                if parsed.root_codes.contains(&mnode.code) {
                    if !thesis_meme_ids.contains(&meme_id) {
                        thesis_meme_ids.push(meme_id.clone());
                    }
                    let thesis_rationale =
                        format!("Root credo axiom [{}] of \"{}\"", mnode.code, display_title);
                    let (th_aid, th_ins) = insert_arrow_idem_in_tx(
                        tx,
                        NewArrow {
                            id: String::new(),
                            source_id: meme_id.clone(),
                            target_id: doc_id.clone(),
                            role: ArrowRole::Associative,
                            arrow_type: ArrowType::parse("stet:thesis_of")
                                .expect("valid stet:thesis_of arrow type"),
                            author_pubkey: root_pubkey.clone(),
                            status: ArrowStatus::Canon,
                            rationale: Some(thesis_rationale.clone()),
                            meta_json: Some(json!({"essay": display_title}).to_string()),
                            valid_from: ts,
                            valid_until: None,
                            created_at: ts,
                        },
                    )?;
                    if th_ins {
                        insert_root_attestation_in_tx(
                            tx,
                            &th_aid,
                            AttestationStanding::Canon,
                            None,
                            ts,
                        )?;
                        upsert_witness_if_source_node_in_tx(tx, &blk_id, &th_aid, true, ts)?;
                        ingested_arrows += 1;
                    } else {
                        skipped_duplicates += 1;
                    }
                    relations.push(MemeRelationItem {
                        source_meme_id: meme_id.clone(),
                        source_label: meme_label.clone(),
                        target_id: doc_id.clone(),
                        target_label: display_title.clone(),
                        relation: "stet:thesis_of".to_owned(),
                        rationale: thesis_rationale,
                        witness_block_id: Some(blk_id.clone()),
                    });
                }

                code_to_meme.insert(
                    mnode.code.clone(),
                    (meme_id.clone(), meme_label.clone(), blk_id.clone()),
                );
                essay_memes.push(EssayMemeItem {
                    meme_id,
                    label: meme_label,
                    statement: mnode.proposition.clone(),
                    reused: !newly_minted,
                    block_id: blk_id,
                    section: Some(mnode.code.clone()),
                    quote: mnode.proposition.clone(),
                    translation: citation_gloss,
                    formula,
                    author_role: Some(essay_prov.author_role.clone()),
                    author_label: Some(essay_prov.author_label.clone()),
                    traced: Some(essay_prov.traced),
                });
            }

            // Persist all directed Mermaid edges as `stet:entails` canon arrows.
            for (eidx, edge) in parsed.edges.iter().enumerate() {
                let (Some((src_id, src_lbl, src_blk)), Some((dst_id, dst_lbl, _))) =
                    (code_to_meme.get(&edge.from), code_to_meme.get(&edge.to))
                else {
                    continue;
                };
                if src_id == dst_id {
                    continue;
                }
                let ts = authored_at + (parsed.nodes.len() as i64) + (eidx as i64) + 1;
                let rationale = match &edge.label {
                    Some(lbl) => format!("Credo [{} -> {}] ({lbl})", edge.from, edge.to),
                    None => format!(
                        "Credo entailment [{} -> {}]: \"{}\" -> \"{}\"",
                        edge.from, edge.to, src_lbl, dst_lbl
                    ),
                };
                let (e_aid, e_ins) = insert_arrow_idem_in_tx(
                    tx,
                    NewArrow {
                        id: String::new(),
                        source_id: src_id.clone(),
                        target_id: dst_id.clone(),
                        role: ArrowRole::Associative,
                        arrow_type: ArrowType::parse("stet:entails")
                            .expect("valid stet:entails arrow type"),
                        author_pubkey: root_pubkey.clone(),
                        status: ArrowStatus::Canon,
                        rationale: Some(rationale.clone()),
                        meta_json: Some(
                            json!({
                                "essay": display_title,
                                "credo_edge": format!("{} -> {}", edge.from, edge.to),
                            })
                            .to_string(),
                        ),
                        valid_from: ts,
                        valid_until: None,
                        created_at: ts,
                    },
                )?;
                if e_ins {
                    insert_root_attestation_in_tx(
                        tx,
                        &e_aid,
                        AttestationStanding::Canon,
                        None,
                        ts,
                    )?;
                    upsert_witness_if_source_node_in_tx(tx, src_blk, &e_aid, true, ts)?;
                    ingested_arrows += 1;
                    entailment_arrows += 1;
                } else {
                    skipped_duplicates += 1;
                }
                relations.push(MemeRelationItem {
                    source_meme_id: src_id.clone(),
                    source_label: src_lbl.clone(),
                    target_id: dst_id.clone(),
                    target_label: dst_lbl.clone(),
                    relation: "stet:entails".to_owned(),
                    rationale,
                    witness_block_id: Some(src_blk.clone()),
                });
            }

            let arg_map = EssayArgumentMap {
                doc_id: doc_id.clone(),
                title: display_title.clone(),
                authored_at,
                date_iso: format_epoch_ms_iso_date(authored_at),
                author_role: essay_prov.author_role.clone(),
                author_label: essay_prov.author_label.clone(),
                traced: essay_prov.traced,
                provenance_source: "mermaid_credo".to_owned(),
                model: "deterministic:mermaid".to_owned(),
                analyzed_at: now,
                thesis_meme_ids,
                memes: essay_memes,
                relations,
                reused_memes,
                minted_memes,
                persisted_arrows: ingested_arrows,
                chronology_audit: None,
            };
            let current_local: String = tx
                .query_row(
                    "SELECT local_meta_json FROM nodes WHERE id = ?1",
                    params![doc_id],
                    |r| r.get(0),
                )
                .unwrap_or_else(|_| "{}".to_owned());
            let mut lm_obj = serde_json::from_str::<Value>(&current_local)
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            lm_obj.insert(
                "argument_map".to_owned(),
                serde_json::to_value(&arg_map).unwrap_or(Value::Null),
            );
            tx.execute(
                "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                params![Value::Object(lm_obj).to_string(), doc_id],
            )?;

            Ok(MermaidCredoIngestOutcome {
                doc_id,
                ingested_nodes,
                ingested_arrows,
                skipped_duplicates,
                minted_memes,
                reused_memes,
                entailment_arrows,
            })
        })
    }

    /// Atomically ingest a batch of prepared turn nodes (`TurnUser` / `TurnAssistant`), sequential
    /// `causal.replies_to` arrows per session, and L2.5 `autowire` links in one SQLCipher
    /// transaction.
    pub fn ingest_turns_batch_atomic(
        &self,
        items: Vec<PreparedTurnNode>,
    ) -> Result<TurnsBatchIngestSummary, StoreError> {
        self.writer.write_value(move |tx| {
            let now = now_ms();
            let (root_pubkey, _) = root_seed(tx)?;
            let mut ingested_nodes = 0usize;
            let mut ingested_arrows = 0usize;
            let mut skipped_duplicates = 0usize;
            let mut autowired_memes = 0usize;
            let mut autowired_arrows = 0usize;
            let mut root_ids = Vec::new();
            let mut inserted_ids = Vec::new();
            let mut session_tails: BTreeMap<String, String> = BTreeMap::new();

            for mut item in items {
                let prev_tail = session_tails.get(&item.session_key).cloned();
                if item.node.parent_id.is_none() && item.replies_to_prev_in_session {
                    item.node.parent_id = prev_tail.clone();
                }
                let ts = item.node.created_at;
                // Automatically bind any pending `stet sensor` keystroke-timing trace (`stet.trace.v1`)
                // onto live human prompt captures before signing the immutable `TurnUser` node.
                if item.node.kind == NodeKind::TurnUser {
                    let meta_val = item
                        .node
                        .meta_json
                        .as_deref()
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
                    let is_prompt_capture = meta_val
                        .as_ref()
                        .and_then(|v| v.get("provenance_source").and_then(Value::as_str))
                        == Some("prompt_capture");
                    let already_traced = meta_val
                        .as_ref()
                        .and_then(|v| v.get("trace_root_hash").and_then(Value::as_str))
                        .is_some_and(|s| !s.is_empty());
                    if is_prompt_capture && !already_traced {
                        let prompt_host = meta_val
                            .as_ref()
                            .and_then(|v| v.get("host").and_then(Value::as_str));
                        let prompt_chars = item.node.content.chars().count();
                        if let Some(consumed) =
                            super::sensor_trace::consume_matching_sensor_trace_in_tx(
                                tx,
                                prompt_host,
                                ts,
                                prompt_chars,
                            )?
                        {
                            item.node.meta_json =
                                Some(super::sensor_trace::attach_sensor_trace_to_meta_json(
                                    item.node.meta_json.as_deref(),
                                    &consumed,
                                )?);
                        }
                    }
                }
                let item_vis = item.node.visibility;
                let (nid, inserted) = insert_node_idem_in_tx(tx, item.node, &item.local_meta_json)?;
                if root_ids.is_empty() {
                    root_ids.push(nid.clone());
                }
                if inserted {
                    ingested_nodes += 1;
                    if item_vis != Visibility::VaultOnly {
                        let eff_vis: Option<String> = tx
                            .query_row(
                                "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
                                params![nid],
                                |r| r.get(0),
                            )
                            .optional()?;
                        if eff_vis.as_deref() != Some("vault_only") {
                            inserted_ids.push(nid.clone());
                        }
                    }
                } else {
                    skipped_duplicates += 1;
                }
                if item.replies_to_prev_in_session {
                    if let Some(prev) = prev_tail {
                        let (_, a_ins) = insert_arrow_idem_in_tx(
                            tx,
                            NewArrow {
                                id: String::new(),
                                source_id: nid.clone(),
                                target_id: prev,
                                role: ArrowRole::Causal,
                                arrow_type: ArrowType::RepliesTo,
                                author_pubkey: root_pubkey.clone(),
                                status: ArrowStatus::Canon,
                                rationale: Some("sequential harness turn".into()),
                                meta_json: None,
                                valid_from: ts,
                                valid_until: None,
                                created_at: ts,
                            },
                        )?;
                        if a_ins {
                            ingested_arrows += 1;
                        } else {
                            skipped_duplicates += 1;
                        }
                    }
                }
                session_tails.insert(item.session_key, nid);
            }

            for auto in super::autowire::autowire_nodes_batch_in_tx(tx, &inserted_ids, now)? {
                autowired_memes += auto.minted_memes + auto.reused_memes;
                autowired_arrows += auto.created_arrows;
            }

            Ok((
                root_ids,
                ingested_nodes,
                ingested_arrows,
                skipped_duplicates,
                autowired_memes,
                autowired_arrows,
            ))
        })
    }

    /// MCP / daemon query wrapper over [`Vault::export_meme_argument_web`] with grounding,
    /// keyword, and size filters plus optional matching human `TurnUser` prompt quotes.
    pub fn query_meme_web(
        &self,
        req: MemeWebQueryRequest,
    ) -> Result<MemeWebQueryResponse, StoreError> {
        let grounding_filter = req
            .grounding
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        if let Some(ref g) = grounding_filter {
            if ![
                "human_traced",
                "human_voiced",
                "coauthored",
                "model_only",
                "external_only",
                "unverified",
            ]
            .contains(&g.as_str())
            {
                return Err(StoreError::InvalidInput(format!(
                    "invalid grounding filter `{g}` (expected human_traced|human_voiced|coauthored|model_only|external_only|unverified)"
                )));
            }
        }
        let query_str = req
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let limit = req.limit.unwrap_or(50).clamp(1, 200);
        let include_prompts = req
            .include_prompt_quotes
            .unwrap_or_else(|| query_str.is_some());

        let web: MemeArgumentWeb = self.export_meme_argument_web(&req.essay_filters)?;
        let q_terms: Vec<String> = query_str
            .as_deref()
            .unwrap_or("")
            .split(|c: char| !c.is_alphanumeric())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s.len() >= 2)
            .collect();

        let mut filtered_memes: Vec<WebMemeNode> = web
            .memes
            .into_iter()
            .filter(|m| {
                if let Some(ref g) = grounding_filter {
                    if m.grounding != *g {
                        return false;
                    }
                }
                if !q_terms.is_empty() {
                    let mut hay = format!(
                        "{} {} {}",
                        m.label,
                        m.definition.as_deref().unwrap_or(""),
                        m.formula.as_deref().unwrap_or("")
                    )
                    .to_ascii_lowercase();
                    for q in &m.quotes {
                        hay.push(' ');
                        hay.push_str(&q.quote.to_ascii_lowercase());
                    }
                    if !q_terms.iter().any(|t| hay.contains(t.as_str())) {
                        return false;
                    }
                }
                true
            })
            .collect();
        let total_memes = filtered_memes.len();
        filtered_memes.truncate(limit);

        let kept_ids: BTreeSet<String> = filtered_memes.iter().map(|m| m.id.clone()).collect();
        let mut filtered_edges: Vec<WebMemeEdge> = web
            .edges
            .into_iter()
            .filter(|e| kept_ids.contains(&e.source_id) && kept_ids.contains(&e.target_id))
            .collect();
        let total_edges = filtered_edges.len();
        filtered_edges.truncate(limit.saturating_mul(3).min(300));

        let findings: Vec<ChronologyFinding> = if query_str.is_none() && grounding_filter.is_none()
        {
            web.chronology_findings
        } else {
            web.chronology_findings
                .into_iter()
                .filter(|f| {
                    kept_ids.contains(&f.newer_meme_id) || kept_ids.contains(&f.older_meme_id)
                })
                .collect()
        };

        let prompt_quotes = if include_prompts {
            let q_clone = query_str.clone();
            self.read_only(move |conn| {
                query_matching_prompt_quotes_in_conn(conn, q_clone.as_deref(), 12)
            })?
        } else {
            Vec::new()
        };

        let shared_meme_count = filtered_memes
            .iter()
            .filter(|m| m.essays.len() >= 2)
            .count();
        let returned_meme_ids: BTreeSet<String> =
            filtered_memes.iter().map(|m| m.id.clone()).collect();
        let subconscious_inbox = self.read_only(move |conn| {
            super::memome::surface_region_inbox_in_conn(conn, &returned_meme_ids, 10)
        })?;

        Ok(MemeWebQueryResponse {
            essays: web.essays,
            total_memes,
            total_edges,
            shared_meme_count,
            memes: filtered_memes,
            edges: filtered_edges,
            chronology_findings: findings,
            prompt_quotes,
            subconscious_inbox,
        })
    }

    /// List all stored chronological contradictions, mind-changes (`supersedes`), and refinements
    /// across readable (non-`vault_only`, non-pruned) essays with fresh speaker provenance pairs.
    pub fn list_chronology_findings(
        &self,
        req: ChronologyFindingsRequest,
    ) -> Result<ChronologyFindingsResponse, StoreError> {
        let essay_filter = req
            .essay
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let kind_filter = req
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        if let Some(ref k) = kind_filter {
            if !["contradiction", "supersession", "refinement"].contains(&k.as_str()) {
                return Err(StoreError::InvalidInput(format!(
                    "invalid kind `{k}` (expected contradiction|supersession|refinement)"
                )));
            }
        }
        let pair_filter = req
            .provenance_pair
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let limit = req.limit.unwrap_or(50).clamp(1, 200);

        self.read_only(move |conn| {
            let root_sql = format!(
                "SELECT {NODE_COLUMNS} FROM nodes n \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE n.kind = 'block' AND n.parent_id IS NULL \
                   AND {} \
                 ORDER BY n.created_at ASC, n.id ASC",
                super::retrieval::READABLE_PREDICATE
            );
            let mut stmt = conn.prepare(&root_sql)?;
            let roots: Vec<Node> = stmt
                .query_map([], row_to_node)?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            let mut prov_by_title: BTreeMap<String, QuoteProvenance> = BTreeMap::new();
            let mut essay_meta: Vec<(Node, String, i64, QuoteProvenance)> = Vec::new();
            for r in roots {
                let title = serde_json::from_str::<Value>(&r.local_meta_json)
                    .ok()
                    .and_then(|v| {
                        v.get("title")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                    })
                    .unwrap_or_else(|| {
                        r.content
                            .lines()
                            .next()
                            .unwrap_or("Untitled Essay")
                            .trim_start_matches('#')
                            .trim()
                            .to_owned()
                    });
                let (authored_at, _) = resolve_essay_authored_at_in_conn(conn, &r);
                let prov = resolve_essay_provenance_in_conn(conn, &r);
                prov_by_title.insert(title.clone(), prov.clone());
                essay_meta.push((r, title, authored_at, prov));
            }

            let mut findings: Vec<ChronologyFinding> = Vec::new();
            let mut seen: BTreeSet<(String, String, String)> = BTreeSet::new();

            for (root, title, _, newer_prov) in &essay_meta {
                let Some(audit) = serde_json::from_str::<Value>(&root.local_meta_json)
                    .ok()
                    .and_then(|v| v.get("chronology_audit").cloned())
                    .and_then(|a| serde_json::from_value::<ChronologyAuditReport>(a).ok())
                else {
                    continue;
                };
                for mut f in audit
                    .contradictions
                    .into_iter()
                    .chain(audit.supersessions)
                    .chain(audit.refinements)
                {
                    let Some(older_p) = prov_by_title.get(&f.older_essay) else {
                        continue;
                    };
                    if let Some(ref aid) = f.arrow_id {
                        if is_arrow_pruned_in_conn(conn, aid)? {
                            continue;
                        }
                    }
                    if is_node_hidden_or_pruned_in_conn(conn, &f.newer_meme_id)?
                        || is_node_hidden_or_pruned_in_conn(conn, &f.older_meme_id)?
                    {
                        continue;
                    }
                    if !seen.insert((
                        f.newer_meme_id.clone(),
                        f.older_meme_id.clone(),
                        f.relation.clone(),
                    )) {
                        continue;
                    }
                    // Refresh provenance live so historical findings reflect updated tags.
                    let n_role = newer_prov.author_role.clone();
                    let n_lbl = newer_prov.author_label.clone();
                    let o_role = older_p.author_role.clone();
                    let o_lbl = older_p.author_label.clone();
                    let pair = format_provenance_pair(&n_role, &o_role);
                    f.newer_author_role = Some(n_role);
                    f.newer_author_label = Some(n_lbl);
                    f.older_author_role = Some(o_role);
                    f.older_author_label = Some(o_lbl);
                    f.provenance_pair = Some(pair.clone());

                    if let Some(ref ef) = essay_filter {
                        let t_low = title.to_ascii_lowercase();
                        let n_low = f.newer_essay.to_ascii_lowercase();
                        let o_low = f.older_essay.to_ascii_lowercase();
                        if !t_low.contains(ef)
                            && !n_low.contains(ef)
                            && !o_low.contains(ef)
                            && !root.id.starts_with(ef)
                        {
                            continue;
                        }
                    }
                    if let Some(ref kf) = kind_filter {
                        if f.kind != *kf {
                            continue;
                        }
                    }
                    if let Some(ref pf) = pair_filter {
                        if !pair.to_ascii_lowercase().contains(pf) {
                            continue;
                        }
                    }
                    findings.push(f);
                }
            }

            findings.sort_by(|a, b| {
                let rank = |k: &str| match k {
                    "contradiction" => 0,
                    "supersession" => 1,
                    _ => 2,
                };
                rank(&a.kind)
                    .cmp(&rank(&b.kind))
                    .then_with(|| b.newer_authored_at.cmp(&a.newer_authored_at))
                    .then_with(|| a.newer_meme_label.cmp(&b.newer_meme_label))
            });

            let total_findings = findings.len();
            let contradiction_count = findings
                .iter()
                .filter(|f| f.kind == "contradiction")
                .count();
            let supersession_count = findings.iter().filter(|f| f.kind == "supersession").count();
            let refinement_count = findings.iter().filter(|f| f.kind == "refinement").count();
            findings.truncate(limit);

            Ok(ChronologyFindingsResponse {
                total_findings,
                contradiction_count,
                supersession_count,
                refinement_count,
                findings,
            })
        })
    }
}
