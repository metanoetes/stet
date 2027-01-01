//! Deterministic Mermaid Credo DAG compilation, read-only Hermes prompt backfill, batched
//! `TurnUser` prompt-quote ingestion, and MCP-ready Layer 2 meme-web / chronology queries.

use std::collections::{btree_map::Entry, BTreeMap, BTreeSet};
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

fn expected_node_id_in_tx(tx: &Transaction<'_>, input: &NewNode) -> Result<String, StoreError> {
    let author_role = super::author_role_in_tx(tx, &input.author_pubkey)?;
    let canonical = canonical_heads(&input.heads);
    let base = json!({
        "head_hash": canonical.head_hash,
        "heads": canonical.heads,
    });
    let merged_meta = super::merge_meta(base, input.meta_json.as_deref())?;
    Ok(signing::compute_node_id(input, author_role, &merged_meta))
}

fn insert_node_idem_in_tx(
    tx: &Transaction<'_>,
    mut input: NewNode,
    local_meta: &str,
) -> Result<(String, bool), StoreError> {
    input.id.clear();
    let expected_id = expected_node_id_in_tx(tx, &input)?;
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

/// Return `true` when `local_meta_json` parses as a JSON object with `"context_only"` equal to
/// `true` or integer `1` (quarantined dialogue-context `TurnAssistant` node).
pub fn is_context_only_local_meta(local_meta_json: &str) -> bool {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(local_meta_json) else {
        return false;
    };
    match map.get("context_only") {
        Some(Value::Bool(true)) => true,
        Some(Value::Number(n)) => n.as_i64() == Some(1) || n.as_u64() == Some(1),
        _ => false,
    }
}

/// Return `true` when `text` is a pure operational status-polling or brief gratitude turn
/// (`"status"`, `"status?"`, `"eta"`, `"eta?"`, `"report"`, `"check"`, `"ping"`, `"?"`,
/// `"thanks"`, `"thank you"`, etc.) that does not need preceding assistant dialogue context
/// captured alongside it.
pub fn is_ops_polling_prompt(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.chars().count() > 40 {
        return false;
    }
    if trimmed
        .chars()
        .all(|c| c.is_whitespace() || c.is_ascii_punctuation())
    {
        return true;
    }
    let without_trailing =
        trimmed.trim_end_matches(|c: char| matches!(c, '?' | '.' | '!' | ',') || c.is_whitespace());
    let norm = normalize_micro_stance_text(without_trailing);
    matches!(
        norm.as_str(),
        "status"
            | "stuats"
            | "status update"
            | "check status"
            | "eta"
            | "report"
            | "check"
            | "check in"
            | "checkin"
            | "ping"
            | "progress"
            | "update"
            | "updates"
            | "any update"
            | "any updates"
            | "done"
            | "done yet"
            | "still running"
            | "thanks"
            | "thank you"
            | "thx"
            | "ty"
    )
}

/// Concise stance expressed by a human micro-turn replying to a preceding assistant proposal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MicroTurnStance {
    Endorse,
    Reject,
}

impl MicroTurnStance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Endorse => "endorse",
            Self::Reject => "reject",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "endorse" => Some(Self::Endorse),
            "reject" => Some(Self::Reject),
            _ => None,
        }
    }
}

fn normalize_micro_stance_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut first = true;
    for word in raw.split_whitespace() {
        if !first {
            out.push(' ');
        }
        first = false;
        for ch in word.chars() {
            let mapped = if ch == '\u{2019}' { '\'' } else { ch };
            for lc in mapped.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out.trim_end_matches(|c: char| matches!(c, '.' | '!' | ',') || c.is_whitespace())
        .to_owned()
}

/// Deterministically classify a short (`<= 80` char) human micro-turn as an explicit endorsement
/// or rejection of a preceding assistant proposal, returning `None` for open questions,
/// status/operational commands, and substantive prompts.
pub fn classify_micro_turn_stance(text: &str) -> Option<MicroTurnStance> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 80 {
        return None;
    }

    if trimmed.contains('?') {
        if !trimmed.ends_with('?') {
            return None;
        }
        let without_q = trimmed
            .trim_end_matches(|c: char| matches!(c, '?' | '.' | '!' | ',') || c.is_whitespace());
        let q_norm = normalize_micro_stance_text(without_q);
        if matches!(
            q_norm.as_str(),
            "can we proceed with 1"
                | "can we proceed with 2"
                | "can we proceed with 3"
                | "can we proceed with a"
                | "can we proceed with b"
                | "can we proceed with c"
                | "can we proceed with both"
                | "can we do 1"
                | "can we do 2"
                | "can we do 3"
                | "can we do a"
                | "can we do b"
                | "can we do both"
                | "let's do 1"
                | "lets do 1"
                | "let's do 2"
                | "lets do 2"
                | "let's do 3"
                | "lets do 3"
                | "let's do a"
                | "lets do a"
                | "let's do b"
                | "lets do b"
                | "let's do it"
                | "lets do it"
                | "let's do that"
                | "lets do that"
                | "let's do both"
                | "lets do both"
        ) {
            return Some(MicroTurnStance::Endorse);
        }
        return None;
    }

    let norm = normalize_micro_stance_text(trimmed);
    if matches!(
        norm.as_str(),
        "yes"
            | "yeah"
            | "yep"
            | "yup"
            | "y"
            | "ok"
            | "okay"
            | "sure"
            | "agreed"
            | "agree"
            | "i agree"
            | "proceed"
            | "prcoeed"
            | "continue"
            | "go"
            | "go ahead"
            | "go for it"
            | "do it"
            | "run it"
            | "ship it"
            | "lgtm"
            | "approved"
            | "approve"
            | "sounds good"
            | "looks good"
            | "make it so"
            | "sgtm"
            | "go with your rec"
            | "go with you r rec"
            | "go with your recommendation"
            | "follow your rec"
            | "follow your recommendation"
            | "yes please"
            | "yes, please"
            | "yes do it"
            | "yes, do it"
            | "yes proceed"
            | "yes, proceed"
            | "ok proceed"
            | "ok, proceed"
            | "sure proceed"
            | "sure, proceed"
            | "yep do it"
            | "yep, do it"
            | "let's do it"
            | "lets do it"
            | "let's do that"
            | "lets do that"
            | "do that"
            | "parallelize"
            | "both"
            | "yes both"
            | "yes, both"
            | "do both"
            | "run both"
            | "all"
            | "all of them"
            | "all 2"
            | "all 3"
            | "all 4"
            | "1"
            | "2"
            | "3"
            | "4"
            | "a"
            | "b"
            | "c"
            | "option 1"
            | "option 2"
            | "option 3"
            | "option a"
            | "option b"
            | "option c"
            | "do 1"
            | "do 2"
            | "do 3"
            | "do a"
            | "do b"
            | "pick 1"
            | "pick 2"
            | "pick 3"
            | "pick a"
            | "pick b"
            | "let's do 1"
            | "lets do 1"
            | "let's do 2"
            | "lets do 2"
            | "let's do 3"
            | "lets do 3"
            | "let's do a"
            | "lets do a"
            | "let's do b"
            | "lets do b"
            | "let's do both"
            | "lets do both"
            | "actually 1"
            | "actually 2"
            | "actually 3"
            | "act ually 3"
            | "proceed with 1"
            | "proceed with 2"
            | "proceed with 3"
            | "proceed with a"
            | "proceed with b"
            | "proceed with both"
            | "can we proceed with 1"
            | "can we proceed with 2"
            | "can we proceed with 3"
            | "can we proceed with a"
            | "can we proceed with b"
            | "can we proceed with both"
            | "can we do 1"
            | "can we do 2"
            | "can we do both"
    ) {
        return Some(MicroTurnStance::Endorse);
    }

    if matches!(
        norm.as_str(),
        "no" | "nope"
            | "nah"
            | "n"
            | "drop it"
            | "drop"
            | "drop that"
            | "cancel"
            | "cancel it"
            | "skip"
            | "skip it"
            | "skip that"
            | "never mind"
            | "nevermind"
            | "nvm"
            | "stop"
            | "abort"
            | "revert"
            | "revert it"
            | "don't"
            | "dont"
            | "don't do that"
            | "dont do that"
            | "don't do it"
            | "dont do it"
            | "pass"
            | "no thanks"
            | "no, thanks"
            | "no, drop it"
            | "no drop it"
            | "no, skip it"
            | "no skip it"
            | "reject"
            | "reject it"
            | "scratch that"
            | "forget it"
    ) {
        return Some(MicroTurnStance::Reject);
    }

    None
}

const ASSISTANT_WRAPPER_PREFIXES: &[&str] = &[
    "<SYSTEM_MESSAGE>",
    "<CONTEXT_SUMMARY>",
    "[OUT-OF-BAND",
    "<permissions",
    "<recommended_plugins",
    "Command exited with",
    "<environment_context>",
    "<system-reminder>",
    "<task-notification>",
    "<codex_delegation>",
];

fn opening_fence_info(line: &str) -> Option<(usize, String)> {
    let trimmed = line.trim_start();
    let ticks = trimmed.bytes().take_while(|&b| b == b'`').count();
    if ticks >= 3 {
        let info = trimmed[ticks..]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(|c: char| matches!(c, '.' | '{' | '}'))
            .to_ascii_lowercase();
        Some((ticks, info))
    } else {
        None
    }
}

fn is_prose_fence(lang_tag: &str, body_lines: &[&str]) -> bool {
    if matches!(
        lang_tag,
        "text"
            | "txt"
            | "plain"
            | "plaintext"
            | "markdown"
            | "md"
            | "prose"
            | "email"
            | "mail"
            | "message"
            | "dm"
            | "draft"
            | "letter"
            | "quote"
            | "tweet"
            | "post"
            | "copy"
    ) {
        return true;
    }
    if matches!(
        lang_tag,
        "rust"
            | "rs"
            | "python"
            | "py"
            | "ts"
            | "tsx"
            | "typescript"
            | "js"
            | "jsx"
            | "javascript"
            | "mjs"
            | "cjs"
            | "json"
            | "jsonc"
            | "jsonl"
            | "ndjson"
            | "yaml"
            | "yml"
            | "toml"
            | "sql"
            | "bash"
            | "sh"
            | "zsh"
            | "fish"
            | "shell"
            | "console"
            | "terminal"
            | "diff"
            | "patch"
            | "c"
            | "cpp"
            | "cc"
            | "cxx"
            | "h"
            | "hpp"
            | "go"
            | "java"
            | "kt"
            | "kotlin"
            | "swift"
            | "rb"
            | "ruby"
            | "php"
            | "css"
            | "scss"
            | "less"
            | "html"
            | "htm"
            | "xml"
            | "svg"
            | "hcl"
            | "tf"
            | "terraform"
            | "dockerfile"
            | "docker"
            | "makefile"
            | "make"
            | "cmake"
            | "ini"
            | "cfg"
            | "conf"
            | "proto"
            | "protobuf"
            | "graphql"
            | "gql"
            | "lua"
            | "zig"
            | "nix"
            | "clojure"
            | "clj"
            | "cljs"
            | "edn"
            | "elisp"
            | "lisp"
            | "scheme"
            | "ocaml"
            | "ml"
            | "haskell"
            | "hs"
            | "scala"
            | "r"
            | "matlab"
            | "cuda"
            | "cu"
            | "ptx"
            | "asm"
            | "s"
            | "log"
            | "csv"
            | "tsv"
            | "env"
            | "dotenv"
            | "regex"
            | "mermaid"
            | "latex"
            | "tex"
            | "bib"
            | "http"
    ) {
        return false;
    }

    let non_empty: Vec<&str> = body_lines
        .iter()
        .copied()
        .filter(|l| !l.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return false;
    }
    let code_lines = non_empty
        .iter()
        .filter(|l| is_assistant_code_or_log_line(l))
        .count();
    if code_lines * 100 >= non_empty.len() * 35 {
        return false;
    }
    let prose_words: usize = non_empty
        .iter()
        .flat_map(|l| l.split_whitespace())
        .filter(|tok| {
            let cleaned = tok.trim_matches(|c: char| !c.is_alphanumeric());
            cleaned.chars().count() >= 2 && cleaned.chars().any(char::is_alphabetic)
        })
        .count();
    prose_words >= 8
}

fn is_closing_fence(line: &str, open_ticks: usize) -> bool {
    let trimmed = line.trim_start();
    let ticks = trimmed.bytes().take_while(|&b| b == b'`').count();
    ticks >= open_ticks && trimmed[ticks..].trim().is_empty()
}

fn is_markdown_list_item(trimmed: &str) -> bool {
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
        return true;
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let rest = &trimmed[digits..];
        if rest.starts_with(". ") || rest.starts_with(") ") {
            return true;
        }
    }
    false
}

fn strip_inline_backtick_spans(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_tick = false;
    for ch in line.chars() {
        if ch == '`' {
            in_tick = !in_tick;
            continue;
        }
        if !in_tick {
            out.push(ch);
        }
    }
    out
}

fn is_assistant_code_or_log_line(raw_line: &str) -> bool {
    let t = raw_line.trim();
    if t.is_empty() {
        return false;
    }
    if (raw_line.starts_with("    ") || raw_line.starts_with('\t')) && !is_markdown_list_item(t) {
        return true;
    }
    if t.starts_with("$ ")
        || t.starts_with(">>> ")
        || t.starts_with("diff --git")
        || t.starts_with("@@ ")
        || t.starts_with("+++ ")
        || t.starts_with("--- ")
        || t.starts_with("--> ")
        || t.starts_with("Traceback (most recent")
        || t.starts_with("error[E")
        || t.starts_with("error:")
        || t.starts_with("warning:")
        || t.starts_with("ERROR ")
        || t.starts_with("WARN ")
        || t.starts_with("INFO ")
        || t.starts_with("DEBUG ")
        || t.starts_with("FATAL ")
        || t.starts_with("PANIC")
        || t.starts_with("thread '")
        || t.starts_with("stack backtrace:")
        || t.starts_with("note: run with")
        || t.starts_with("Command exited with")
        || t.starts_with("exit status:")
        || t.starts_with("test result:")
        || t.starts_with("//")
        || t.starts_with("/*")
        || t.starts_with("*/")
        || t.starts_with("import ")
        || t.starts_with("export ")
        || t.starts_with("const ")
        || t.starts_with("let ")
        || t.starts_with("var ")
        || t.starts_with("fn ")
        || t.starts_with("pub fn ")
        || t.starts_with("pub struct ")
        || t.starts_with("pub enum ")
        || t.starts_with("struct ")
        || t.starts_with("enum ")
        || t.starts_with("impl ")
        || t.starts_with("def ")
        || t.starts_with("class ")
        || t.starts_with("use ")
        || t.starts_with("#include")
        || t.starts_with("SELECT ")
        || t.starts_with("INSERT ")
        || t.starts_with("UPDATE ")
        || t.starts_with("DELETE ")
        || t.starts_with("CREATE TABLE")
    {
        return true;
    }
    if t == "|" || (t.starts_with("| ") && !t.ends_with('|')) {
        return true;
    }
    let lead_digits = t.bytes().take_while(u8::is_ascii_digit).count();
    if lead_digits > 0 && t[lead_digits..].trim_start().starts_with('|') {
        return true;
    }
    if t.starts_with('[')
        && (t.contains(" ERROR ")
            || t.contains(" WARN ")
            || t.contains(" INFO ")
            || t.contains(" DEBUG ")
            || t.contains("ERROR]")
            || t.contains("WARN]"))
    {
        return true;
    }
    if (t.starts_with("from ") && t.contains(" import "))
        || (t.starts_with("at ") && (t.contains('(') || t.contains(':')))
        || (t.starts_with("return ") && (t.ends_with(';') || t.contains('(')))
    {
        return true;
    }
    if t.ends_with(';')
        || t.ends_with('{')
        || t.ends_with('}')
        || matches!(t, "}," | "]," | "{" | "}" | "[" | "]")
    {
        return true;
    }
    if t.starts_with('"') && t.contains("\":") {
        return true;
    }
    let unquoted = strip_inline_backtick_spans(t);
    if unquoted.contains("::")
        || unquoted.contains("=>")
        || unquoted.contains("===")
        || unquoted.contains("!=")
        || unquoted.contains("&&")
        || unquoted.contains("||")
    {
        return true;
    }
    let mut code_syms = 0usize;
    let mut total = 0usize;
    for ch in unquoted.chars() {
        if !ch.is_whitespace() {
            total += 1;
            if matches!(
                ch,
                '{' | '}' | '[' | ']' | ';' | '=' | '<' | '>' | '|' | '\\' | '^' | '~'
            ) {
                code_syms += 1;
            }
        }
    }
    total >= 8 && code_syms * 100 >= total * 22
}

/// Return `true` when an assistant reply contains a substantive prose proposal worth anchoring
/// behind a human micro-endorsement or micro-rejection (filtering out short acks, harness/system
/// wrappers, pure code fences, and raw code/log dumps).
pub fn is_substantive_assistant_proposal(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.chars().count() < 60 {
        return false;
    }
    if ASSISTANT_WRAPPER_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return false;
    }

    let mut in_fence: Option<(usize, String)> = None;
    let mut fence_body: Vec<&str> = Vec::new();
    let mut prose_lines: Vec<&str> = Vec::new();
    for line in trimmed.lines() {
        if let Some((ticks, ref lang)) = in_fence {
            if is_closing_fence(line, ticks) {
                if is_prose_fence(lang, &fence_body) {
                    prose_lines.extend(fence_body.iter().copied());
                }
                fence_body.clear();
                in_fence = None;
            } else {
                fence_body.push(line);
            }
        } else if let Some(info) = opening_fence_info(line) {
            in_fence = Some(info);
            fence_body.clear();
        } else {
            prose_lines.push(line);
        }
    }
    if let Some((_, ref lang)) = in_fence {
        if is_prose_fence(lang, &fence_body) {
            prose_lines.extend(fence_body.iter().copied());
        }
    }

    let prose = prose_lines.join("\n");
    let prose_trimmed = prose.trim();
    if prose_trimmed.chars().count() < 60 {
        return false;
    }

    let prose_words = prose_trimmed
        .split_whitespace()
        .filter(|tok| {
            let cleaned = tok.trim_matches(|c: char| !c.is_alphanumeric());
            cleaned.chars().count() >= 2 && cleaned.chars().any(char::is_alphabetic)
        })
        .count();
    if prose_words < 12 {
        return false;
    }

    let non_empty: Vec<&str> = prose_lines
        .into_iter()
        .filter(|l| !l.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return false;
    }
    let code_lines = non_empty
        .iter()
        .filter(|l| is_assistant_code_or_log_line(l))
        .count();
    if code_lines * 100 >= non_empty.len() * 55 {
        return false;
    }

    true
}

/// Compact a substantive assistant proposal for storage/display: replaces fenced *code* blocks
/// longer than 8 body lines with `[code block omitted]` while preserving prose fences (`text`,
/// `markdown`, `plain`, `prose`, and natural-language unlabeled blocks), collapses runs of 3+
/// newlines down to 2, and truncates UTF-8-safely at `max_chars.max(64)` characters on a clean
/// boundary when possible.
pub fn compact_assistant_proposal_excerpt(text: &str, max_chars: usize) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out_lines: Vec<String> = Vec::new();
    let mut in_fence: Option<(usize, String)> = None;
    let mut fence_buf: Vec<&str> = Vec::new();

    for line in normalized.lines() {
        if let Some((ticks, ref lang)) = in_fence {
            fence_buf.push(line);
            if is_closing_fence(line, ticks) {
                let body = if fence_buf.len() >= 2 {
                    &fence_buf[1..fence_buf.len() - 1]
                } else {
                    &[]
                };
                if body.len() > 8 && !is_prose_fence(lang, body) {
                    out_lines.push("[code block omitted]".to_owned());
                } else {
                    for fl in &fence_buf {
                        out_lines.push((*fl).to_owned());
                    }
                }
                fence_buf.clear();
                in_fence = None;
            }
        } else if let Some(info) = opening_fence_info(line) {
            in_fence = Some(info);
            fence_buf.clear();
            fence_buf.push(line);
        } else {
            out_lines.push(line.to_owned());
        }
    }
    if let Some((_, ref lang)) = in_fence {
        let body = if !fence_buf.is_empty() {
            &fence_buf[1..]
        } else {
            &[]
        };
        if body.len() > 8 && !is_prose_fence(lang, body) {
            out_lines.push("[code block omitted]".to_owned());
        } else {
            for fl in &fence_buf {
                out_lines.push((*fl).to_owned());
            }
        }
    }

    let mut collapsed_lines: Vec<String> = Vec::with_capacity(out_lines.len());
    let mut consecutive_blank = 0usize;
    for line in out_lines {
        if line.trim().is_empty() {
            consecutive_blank += 1;
            if consecutive_blank <= 1 {
                collapsed_lines.push(String::new());
            }
        } else {
            consecutive_blank = 0;
            collapsed_lines.push(line);
        }
    }

    let compacted = collapsed_lines.join("\n").trim().to_owned();
    let limit = max_chars.max(64);
    if compacted.chars().count() <= limit {
        return compacted;
    }

    let budget = limit.saturating_sub(1);
    let cut_byte = compacted
        .char_indices()
        .nth(budget)
        .map(|(idx, _)| idx)
        .unwrap_or(compacted.len());
    let prefix = &compacted[..cut_byte];
    let clean_prefix = match prefix.rfind(char::is_whitespace) {
        Some(ws_idx) if prefix[..ws_idx].chars().count() >= budget / 2 => {
            prefix[..ws_idx].trim_end()
        }
        _ => prefix.trim_end(),
    };
    let mut result = String::with_capacity(clean_prefix.len() + '…'.len_utf8());
    result.push_str(clean_prefix);
    result.push('…');
    result
}

/// Time window (`15 min`) for matching a live single-turn human micro-stance onto an immediately
/// preceding `TurnAssistant` already in SQLite when `effective_in_batch_prev` is `None`.
const MICRO_STANCE_ASSISTANT_FALLBACK_WINDOW_MS: i64 = 15 * 60 * 1_000;

fn extract_micro_stance_from_local_meta(local_meta_json: &str) -> Option<MicroTurnStance> {
    serde_json::from_str::<Value>(local_meta_json)
        .ok()
        .and_then(|v| {
            v.get("micro_stance")
                .and_then(Value::as_str)
                .and_then(MicroTurnStance::parse)
        })
}

fn truncate_micro_trigger_excerpt(text: &str, max_chars: usize) -> String {
    let mut collapsed = String::with_capacity(text.len());
    let mut first = true;
    for word in text.split_whitespace() {
        if !first {
            collapsed.push(' ');
        }
        first = false;
        collapsed.push_str(word);
    }
    if max_chars == 0 || collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let budget = max_chars.saturating_sub(1);
    let cut_byte = collapsed
        .char_indices()
        .nth(budget)
        .map(|(idx, _)| idx)
        .unwrap_or(collapsed.len());
    let mut out = String::with_capacity(cut_byte + '…'.len_utf8());
    out.push_str(collapsed[..cut_byte].trim_end());
    out.push('…');
    out
}

fn merge_micro_stance_into_local_meta_in_tx(
    tx: &Transaction<'_>,
    node_id: &str,
    existing_local_meta_json: &str,
    stance: MicroTurnStance,
) -> Result<(), StoreError> {
    let mut lm_obj = serde_json::from_str::<Value>(existing_local_meta_json)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let desired = stance.as_str();
    if lm_obj.get("micro_stance").and_then(Value::as_str) == Some(desired) {
        return Ok(());
    }
    lm_obj.insert("micro_stance".to_owned(), json!(desired));
    tx.execute(
        "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
        params![Value::Object(lm_obj).to_string(), node_id],
    )?;
    Ok(())
}

/// Un-quarantine a `context_only` `TurnAssistant` node by setting `"context_only": false` while
/// preserving all other keys in `local_meta_json`.
fn clear_context_only_in_local_meta_in_tx(
    tx: &Transaction<'_>,
    node_id: &str,
) -> Result<bool, StoreError> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT local_meta_json FROM nodes WHERE id = ?1",
            params![node_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = existing else {
        return Ok(false);
    };
    if !is_context_only_local_meta(&raw) {
        return Ok(false);
    }
    let mut lm_obj = serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    lm_obj.insert("context_only".to_owned(), json!(false));
    tx.execute(
        "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
        params![Value::Object(lm_obj).to_string(), node_id],
    )?;
    Ok(true)
}

fn is_pruned_node_meta(meta_json: &str, local_meta_json: &str) -> bool {
    let meta_pruned = serde_json::from_str::<Value>(meta_json)
        .ok()
        .and_then(|v| {
            v.get("ui_state")
                .and_then(Value::as_str)
                .map(|s| s == "pruned")
        })
        .unwrap_or(false);
    let local_pruned = serde_json::from_str::<Value>(local_meta_json)
        .ok()
        .and_then(|v| {
            v.get("ui_state")
                .and_then(Value::as_str)
                .map(|s| s == "pruned")
        })
        .unwrap_or(false);
    meta_pruned || local_pruned
}

fn normalized_turn_modality(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "text".to_owned()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn extract_normalized_turn_modality_from_json(meta_json: &str) -> String {
    serde_json::from_str::<Value>(meta_json)
        .ok()
        .and_then(|v| {
            v.get("modality")
                .and_then(Value::as_str)
                .map(normalized_turn_modality)
        })
        .unwrap_or_else(|| "text".to_owned())
}

fn is_valid_stance_target_assistant_in_tx(
    tx: &Transaction<'_>,
    target_id: &str,
    expected_vis: Visibility,
    expected_modality: &str,
) -> Result<bool, StoreError> {
    let sql = format!(
        "SELECT n.kind, ev.effective_visibility, n.meta_json, n.local_meta_json \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE n.id = ?1 \
           AND NOT ({})",
        super::retrieval::PRUNED_REPLY_TOMBSTONE_EXISTS
    );
    let row: Option<(String, String, String, String)> = tx
        .query_row(&sql, params![target_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let Some((kind, eff_vis_str, meta_json, local_meta_json)) = row else {
        return Ok(false);
    };
    if kind != NodeKind::TurnAssistant.as_str() {
        return Ok(false);
    }
    let Some(eff_vis) = Visibility::parse(&eff_vis_str) else {
        return Ok(false);
    };
    if eff_vis != expected_vis {
        return Ok(false);
    }
    if extract_normalized_turn_modality_from_json(&meta_json)
        != normalized_turn_modality(expected_modality)
    {
        return Ok(false);
    }
    if super::privacy::is_shredded_local_meta(&local_meta_json)
        || super::privacy::is_off_the_record_local_meta(&local_meta_json)
        || is_pruned_node_meta(&meta_json, &local_meta_json)
    {
        return Ok(false);
    }
    Ok(true)
}

fn find_prev_session_turn_assistant_in_tx(
    tx: &Transaction<'_>,
    session_id: &str,
    modality: &str,
    visibility: Visibility,
    cur_node_id: &str,
    cur_created_at: i64,
    cur_rowid: i64,
) -> Result<Option<String>, StoreError> {
    let norm_modality = normalized_turn_modality(modality);
    let sql = format!(
        "SELECT n.id, n.kind, n.created_at, n.local_meta_json \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE n.kind IN ('turn_user', 'turn_assistant') \
           AND n.id <> ?1 \
           AND COALESCE( \
                 NULLIF(TRIM(json_extract(n.meta_json, '$.session_id')), ''), \
                 NULLIF(TRIM(json_extract(n.meta_json, '$.dsh.session_id')), '') \
               ) = ?2 \
           AND lower(COALESCE(NULLIF(TRIM(json_extract(n.meta_json, '$.modality')), ''), 'text')) = ?3 \
           AND ev.effective_visibility = ?4 \
           AND (n.created_at < ?5 OR (n.created_at = ?5 AND n.rowid < ?6)) \
           AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
           AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
           AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0 \
           AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0 \
           AND NOT ({}) \
         ORDER BY n.created_at DESC, n.rowid DESC",
        super::retrieval::PRUNED_REPLY_TOMBSTONE_EXISTS
    );
    let mut stmt = tx.prepare(&sql)?;
    let mut rows = stmt.query(params![
        cur_node_id,
        session_id,
        norm_modality,
        visibility.as_str(),
        cur_created_at,
        cur_rowid,
    ])?;
    while let Some(row) = rows.next()? {
        let cand_id: String = row.get(0)?;
        let cand_kind: String = row.get(1)?;
        let cand_created_at: i64 = row.get(2)?;
        let cand_local: String = row.get(3)?;
        if super::privacy::is_off_the_record_local_meta(&cand_local)
            || super::privacy::is_shredded_local_meta(&cand_local)
        {
            continue;
        }
        if cand_kind != NodeKind::TurnAssistant.as_str() {
            return Ok(None);
        }
        let delta_ms = cur_created_at.saturating_sub(cand_created_at);
        if (0..=MICRO_STANCE_ASSISTANT_FALLBACK_WINDOW_MS).contains(&delta_ms) {
            return Ok(Some(cand_id));
        }
        return Ok(None);
    }
    Ok(None)
}

fn has_active_preference_arrow_in_tx(
    tx: &Transaction<'_>,
    source_id: &str,
    target_id: &str,
    arrow_type: &ArrowType,
) -> Result<bool, StoreError> {
    let exists: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM arrows \
             WHERE source_id = ?1 AND target_id = ?2 \
               AND role = 'preference' AND type = ?3 \
               AND status <> 'pruned' AND valid_until IS NULL \
             LIMIT 1",
            params![source_id, target_id, arrow_type.as_str()],
            |r| r.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

fn has_active_human_canon_preference_arrow_in_tx(
    tx: &Transaction<'_>,
    source_id: &str,
    target_id: &str,
    arrow_type: &ArrowType,
    root_pubkey: &str,
) -> Result<bool, StoreError> {
    let exists: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM arrows \
             WHERE source_id = ?1 AND target_id = ?2 \
               AND role = 'preference' AND type = ?3 \
               AND author_pubkey = ?4 \
               AND status = 'canon' AND valid_until IS NULL \
             LIMIT 1",
            params![source_id, target_id, arrow_type.as_str(), root_pubkey],
            |r| r.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

/// Time window (`±120 s`) used to collapse live hook vs. transcript backfill duplicates of the
/// same `TurnUser` prompt capture within one `session_id`.
const HOOK_BACKFILL_DEDUP_WINDOW_MS: i64 = 120_000;

struct TurnMetaHints {
    is_prompt_or_voice_capture: bool,
    is_prompt_capture: bool,
    already_traced: bool,
    session_id: Option<String>,
    modality: String,
    source_ref: Option<String>,
    turn_index: Option<i64>,
    host: Option<String>,
    model: Option<String>,
    trace_root_hash: Option<String>,
}

struct TurnLookupScope<'a> {
    author_pubkey: &'a str,
    session_id: &'a str,
    modality: &'a str,
    visibility: Visibility,
    is_otr_or_shredded: bool,
}

struct ExistingTurnCandidate {
    id: String,
    created_at: i64,
    meta_json: String,
    local_meta_json: String,
}

fn parse_turn_meta_hints(meta_json: Option<&str>) -> TurnMetaHints {
    let meta_val = meta_json.and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    let prov_source = meta_val
        .as_ref()
        .and_then(|v| v.get("provenance_source").and_then(Value::as_str));
    let is_prompt_capture = prov_source == Some("prompt_capture");
    let is_prompt_or_voice_capture =
        matches!(prov_source, Some("prompt_capture" | "voice_transcript"));
    let trace_root_hash = meta_val
        .as_ref()
        .and_then(|v| v.get("trace_root_hash").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let already_traced = trace_root_hash.is_some();
    let session_id = meta_val
        .as_ref()
        .and_then(|v| v.get("session_id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let modality = meta_val
        .as_ref()
        .and_then(|v| v.get("modality").and_then(Value::as_str))
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    let source_ref = meta_val
        .as_ref()
        .and_then(|v| v.get("source_ref").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let turn_index = meta_val
        .as_ref()
        .and_then(|v| v.get("turn_index").and_then(Value::as_i64));
    let host = meta_val
        .as_ref()
        .and_then(|v| v.get("host").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let model = meta_val
        .as_ref()
        .and_then(|v| v.get("model").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    TurnMetaHints {
        is_prompt_or_voice_capture,
        is_prompt_capture,
        already_traced,
        session_id,
        modality,
        source_ref,
        turn_index,
        host,
        model,
        trace_root_hash,
    }
}

fn maybe_attach_sensor_trace_in_tx(
    tx: &Transaction<'_>,
    node: &mut NewNode,
    hints: &TurnMetaHints,
) -> Result<Option<super::sensor_trace::ConsumedSensorTrace>, StoreError> {
    if hints.is_prompt_capture && !hints.already_traced {
        let prompt_chars = node.content.chars().count();
        if let Some(consumed) = super::sensor_trace::consume_matching_sensor_trace_in_tx(
            tx,
            hints.host.as_deref(),
            node.created_at,
            prompt_chars,
        )? {
            node.meta_json = Some(super::sensor_trace::attach_sensor_trace_to_meta_json(
                node.meta_json.as_deref(),
                &consumed,
            )?);
            return Ok(Some(consumed));
        }
    }
    Ok(None)
}

fn effective_turn_index_from_json(meta_json: &str, local_meta_json: &str) -> Option<i64> {
    let e_local = serde_json::from_str::<Value>(local_meta_json).ok();
    let e_resolved = e_local
        .as_ref()
        .and_then(|v| v.get("resolved_turn_index").and_then(Value::as_i64));
    if let Some(idx) = e_resolved.filter(|&i| i > 0) {
        return Some(idx);
    }
    serde_json::from_str::<Value>(meta_json)
        .ok()
        .and_then(|v| v.get("turn_index").and_then(Value::as_i64))
}

fn find_fuzzy_duplicate_turn_user_in_tx(
    tx: &Transaction<'_>,
    scope: &TurnLookupScope<'_>,
    content: &str,
    ts: i64,
    hints: &TurnMetaHints,
    batch_claimed_ids: &BTreeSet<String>,
) -> Result<Option<ExistingTurnCandidate>, StoreError> {
    let otr_clause = if scope.is_otr_or_shredded {
        "COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) <> 0"
    } else {
        "COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0"
    };
    let ts_low = ts.saturating_sub(HOOK_BACKFILL_DEDUP_WINDOW_MS).max(0);
    let ts_high = ts.saturating_add(HOOK_BACKFILL_DEDUP_WINDOW_MS);
    let sql = format!(
        "SELECT n.id, n.created_at, n.meta_json, n.local_meta_json \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE n.kind = 'turn_user' \
           AND n.created_at BETWEEN ?5 AND ?6 \
           AND n.author_pubkey = ?1 \
           AND n.content = ?2 \
           AND json_extract(n.meta_json, '$.session_id') = ?3 \
           AND COALESCE(json_extract(n.meta_json, '$.modality'), '') = ?4 \
           AND n.visibility = ?8 \
           AND ev.effective_visibility = ?8 \
           AND {otr_clause} \
           AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
           AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
           AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0 \
           AND NOT ({}) \
         ORDER BY ABS(n.created_at - ?7) ASC, n.created_at ASC, n.rowid ASC \
         LIMIT 16",
        super::retrieval::PRUNED_REPLY_TOMBSTONE_EXISTS
    );
    let mut stmt = tx.prepare(&sql)?;
    let rows = stmt
        .query_map(
            params![
                scope.author_pubkey,
                content,
                scope.session_id,
                scope.modality,
                ts_low,
                ts_high,
                ts,
                scope.visibility.as_str(),
            ],
            |r| {
                Ok(ExistingTurnCandidate {
                    id: r.get(0)?,
                    created_at: r.get(1)?,
                    meta_json: r.get(2)?,
                    local_meta_json: r.get(3)?,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let in_source_ref = hints.source_ref.as_deref();
    let in_turn_index = hints.turn_index;
    let mut best_exact_ts_shift: Option<ExistingTurnCandidate> = None;
    let mut best_fallback: Option<ExistingTurnCandidate> = None;

    for cand in rows {
        if batch_claimed_ids.contains(&cand.id) {
            continue;
        }
        let cand_is_otr_or_shredded =
            super::privacy::is_off_the_record_local_meta(&cand.local_meta_json)
                || super::privacy::is_shredded_local_meta(&cand.local_meta_json);
        if cand_is_otr_or_shredded != scope.is_otr_or_shredded {
            continue;
        }
        let e_meta = serde_json::from_str::<Value>(&cand.meta_json).ok();
        let e_source_ref = e_meta
            .as_ref()
            .and_then(|v| v.get("source_ref").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let e_turn_index = e_meta
            .as_ref()
            .and_then(|v| v.get("turn_index").and_then(Value::as_i64));
        let e_effective_idx =
            effective_turn_index_from_json(&cand.meta_json, &cand.local_meta_json);

        // Exact-millisecond timestamp match (`ts > 0 && cand.created_at == ts`) from the same
        // `source_ref` (not already claimed by an earlier turn in this batch) is a re-ingested
        // copy of the exact same transcript event whose `turn_index` shifted after upstream
        // micro-turn filtering changed. Prefer an exact `turn_index` match if present, otherwise
        // reuse this existing `TurnUser` rather than minting a duplicate at the exact same ms.
        if ts > 0
            && cand.created_at == ts
            && e_source_ref.is_some()
            && e_source_ref == in_source_ref
        {
            if e_turn_index == in_turn_index {
                return Ok(Some(cand));
            }
            if best_exact_ts_shift.is_none() {
                best_exact_ts_shift = Some(cand);
            }
            continue;
        }

        // Two turns from the exact same `source_ref` carrying distinct explicit `turn_index`
        // values at different timestamps are genuinely separate turns (e.g., typing "go" at turn
        // 10 and again at turn 14).
        if e_source_ref.is_some()
            && e_source_ref == in_source_ref
            && e_turn_index.is_some()
            && in_turn_index.is_some()
            && e_turn_index != in_turn_index
        {
            continue;
        }
        // Two distinct positive turn indices (including a hook row already bound to a resolved
        // backfill `turn_index`) represent separate turns; an exact positive match wins.
        if let (Some(ei), Some(ii)) = (e_effective_idx, in_turn_index) {
            if ei > 0 && ii > 0 {
                if ei != ii {
                    continue;
                }
                return Ok(Some(cand));
            }
        }
        if best_fallback.is_none() {
            best_fallback = Some(cand);
        }
    }

    if let Some(matched) = best_exact_ts_shift.or(best_fallback) {
        return Ok(Some(matched));
    }

    // Consecutive-wakeup deduplication: during long tool/subagent runs (>120s), Antigravity's
    // `PreInvocation` hook can re-fire with `invocationNum == 0` carrying the exact same
    // `lastUserInput` while no intervening `turn_assistant` or distinct `turn_user` occurred.
    // Collapse consecutive identical `(session_id, normalized_content)` `turn_user` captures
    // whenever the immediately preceding non-pruned turn in this exact partition is that same
    // human `turn_user` — while still allowing legitimate repeated prompts separated by an
    // intervening `turn_assistant`, different `turn_user`, or distinct explicit positive
    // `turn_index` from the same transcript source.
    let latest_turn_sql = format!(
        "SELECT n.id, n.kind, n.author_pubkey, n.content, n.created_at, n.meta_json, n.local_meta_json \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE n.kind IN ('turn_user', 'turn_assistant') \
           AND n.created_at <= ?1 \
           AND json_extract(n.meta_json, '$.session_id') = ?2 \
           AND COALESCE(json_extract(n.meta_json, '$.modality'), '') = ?3 \
           AND n.visibility = ?4 \
           AND ev.effective_visibility = ?4 \
           AND {otr_clause} \
           AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
           AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
           AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0 \
           AND NOT ({}) \
         ORDER BY n.created_at DESC, n.rowid DESC \
         LIMIT 1",
        super::retrieval::PRUNED_REPLY_TOMBSTONE_EXISTS
    );
    let latest: Option<(String, String, String, String, i64, String, String)> = tx
        .query_row(
            &latest_turn_sql,
            params![
                ts,
                scope.session_id,
                scope.modality,
                scope.visibility.as_str()
            ],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    if let Some((
        latest_id,
        latest_kind,
        latest_author,
        latest_content,
        latest_ts,
        latest_meta,
        latest_local,
    )) = latest
    {
        if latest_kind == "turn_user"
            && latest_author == scope.author_pubkey
            && collapse_whitespace_lowercase(&latest_content)
                == collapse_whitespace_lowercase(content)
        {
            let latest_is_otr_or_shredded =
                super::privacy::is_off_the_record_local_meta(&latest_local)
                    || super::privacy::is_shredded_local_meta(&latest_local);
            if latest_is_otr_or_shredded == scope.is_otr_or_shredded {
                let e_meta = serde_json::from_str::<Value>(&latest_meta).ok();
                let e_source_ref = e_meta
                    .as_ref()
                    .and_then(|v| v.get("source_ref").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let e_turn_index = e_meta
                    .as_ref()
                    .and_then(|v| v.get("turn_index").and_then(Value::as_i64));
                let e_effective_idx = effective_turn_index_from_json(&latest_meta, &latest_local);
                let distinct_same_source_turn = e_source_ref.is_some()
                    && e_source_ref == in_source_ref
                    && e_turn_index.is_some()
                    && in_turn_index.is_some()
                    && e_turn_index != in_turn_index;
                let distinct_positive_indices = matches!(
                    (e_effective_idx, in_turn_index),
                    (Some(ei), Some(ii)) if ei > 0 && ii > 0 && ei != ii
                );
                if !distinct_same_source_turn && !distinct_positive_indices {
                    return Ok(Some(ExistingTurnCandidate {
                        id: latest_id,
                        created_at: latest_ts,
                        meta_json: latest_meta,
                        local_meta_json: latest_local,
                    }));
                }
            }
        }
    }

    Ok(None)
}

fn merge_turn_local_meta_in_tx(
    tx: &Transaction<'_>,
    existing: &ExistingTurnCandidate,
    hints: &TurnMetaHints,
) -> Result<(), StoreError> {
    let e_meta = serde_json::from_str::<Value>(&existing.meta_json).ok();
    let e_meta_turn_index = e_meta
        .as_ref()
        .and_then(|v| v.get("turn_index").and_then(Value::as_i64));
    let e_meta_source_ref = e_meta
        .as_ref()
        .and_then(|v| v.get("source_ref").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let e_meta_traced = e_meta
        .as_ref()
        .and_then(|v| v.get("trace_root_hash").and_then(Value::as_str))
        .is_some_and(|s| !s.trim().is_empty());

    let mut lm_obj = serde_json::from_str::<Value>(&existing.local_meta_json)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let mut changed = false;

    if let Some(idx) = hints.turn_index.filter(|&i| i > 0) {
        let already_has_idx = e_meta_turn_index.is_some_and(|i| i > 0)
            || lm_obj
                .get("resolved_turn_index")
                .and_then(Value::as_i64)
                .is_some_and(|i| i > 0);
        if !already_has_idx {
            lm_obj.insert("resolved_turn_index".to_owned(), json!(idx));
            changed = true;
        }
    }

    if let Some(src) = hints
        .source_ref
        .as_deref()
        .filter(|&s| e_meta_source_ref != Some(s))
    {
        let cur_alt = lm_obj.get("alt_source_ref").and_then(Value::as_str);
        let should_set = match cur_alt {
            None => true,
            Some(prev) if prev == src => false,
            Some(prev) => src.len() > prev.len(),
        };
        if should_set {
            lm_obj.insert("alt_source_ref".to_owned(), json!(src));
            changed = true;
        }
    }

    if let Some(hash) = hints.trace_root_hash.as_deref() {
        let already_traced = e_meta_traced
            || lm_obj
                .get("alt_trace_root_hash")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
        if !already_traced {
            lm_obj.insert("alt_trace_root_hash".to_owned(), json!(hash));
            changed = true;
        }
    }

    if changed {
        tx.execute(
            "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
            params![Value::Object(lm_obj).to_string(), existing.id],
        )?;
    }
    Ok(())
}

fn assistant_contents_match_or_overlap(a: &str, b: &str) -> bool {
    let na = collapse_whitespace_lowercase(a);
    let nb = collapse_whitespace_lowercase(b);
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    if na == nb {
        return true;
    }
    let pa = na.trim_end_matches('…').trim_end();
    let pb = nb.trim_end_matches('…').trim_end();
    if pa.is_empty() || pb.is_empty() {
        return false;
    }
    if pa.starts_with(pb) || pb.starts_with(pa) {
        return pa.chars().count().min(pb.chars().count()) >= 32;
    }
    let mut ca = pa.chars();
    let mut cb = pb.chars();
    let mut common = 0usize;
    while let (Some(x), Some(y)) = (ca.next(), cb.next()) {
        if x != y {
            break;
        }
        common += 1;
        if common >= 64 {
            return true;
        }
    }
    false
}

/// Fuzzy deduplication for `TurnAssistant` nodes within the same `(session_id, modality,
/// visibility, off_the_record)` partition so re-ingesting transcripts after model-attribution
/// upgrades, prose-fence compaction updates, or hook-vs-backfill timing drift never mints
/// duplicate `TurnAssistant` nodes or duplicate `replies_to` / conflicting stance arrows.
fn find_fuzzy_duplicate_turn_assistant_in_tx(
    tx: &Transaction<'_>,
    scope: &TurnLookupScope<'_>,
    content: &str,
    ts: i64,
    hints: &TurnMetaHints,
    batch_claimed_ids: &BTreeSet<String>,
) -> Result<Option<ExistingTurnCandidate>, StoreError> {
    let otr_clause = if scope.is_otr_or_shredded {
        "COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) <> 0"
    } else {
        "COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0"
    };
    let ts_low = ts.saturating_sub(HOOK_BACKFILL_DEDUP_WINDOW_MS).max(0);
    let ts_high = ts.saturating_add(HOOK_BACKFILL_DEDUP_WINDOW_MS);
    let sql = format!(
        "SELECT n.id, n.created_at, n.meta_json, n.local_meta_json, n.content \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE n.kind = 'turn_assistant' \
           AND n.created_at BETWEEN ?3 AND ?4 \
           AND COALESCE( \
                 NULLIF(TRIM(json_extract(n.meta_json, '$.session_id')), ''), \
                 NULLIF(TRIM(json_extract(n.meta_json, '$.dsh.session_id')), '') \
               ) = ?1 \
           AND COALESCE(json_extract(n.meta_json, '$.modality'), '') = ?2 \
           AND n.visibility = ?6 \
           AND ev.effective_visibility = ?6 \
           AND {otr_clause} \
           AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
           AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
           AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0 \
           AND NOT ({}) \
         ORDER BY ABS(n.created_at - ?5) ASC, length(n.content) DESC, n.created_at ASC, n.rowid ASC \
         LIMIT 24",
        super::retrieval::PRUNED_REPLY_TOMBSTONE_EXISTS
    );
    let mut stmt = tx.prepare(&sql)?;
    let rows = stmt
        .query_map(
            params![
                scope.session_id,
                scope.modality,
                ts_low,
                ts_high,
                ts,
                scope.visibility.as_str(),
            ],
            |r| {
                Ok((
                    ExistingTurnCandidate {
                        id: r.get(0)?,
                        created_at: r.get(1)?,
                        meta_json: r.get(2)?,
                        local_meta_json: r.get(3)?,
                    },
                    r.get::<_, String>(4)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let in_source_ref = hints.source_ref.as_deref();
    let in_turn_index = hints.turn_index;
    let mut best_exact_ts_overlap: Option<ExistingTurnCandidate> = None;
    let mut best_window_match: Option<ExistingTurnCandidate> = None;

    for (cand, cand_content) in rows {
        if batch_claimed_ids.contains(&cand.id) {
            continue;
        }
        let cand_is_otr_or_shredded =
            super::privacy::is_off_the_record_local_meta(&cand.local_meta_json)
                || super::privacy::is_shredded_local_meta(&cand.local_meta_json);
        if cand_is_otr_or_shredded != scope.is_otr_or_shredded {
            continue;
        }
        let e_meta = serde_json::from_str::<Value>(&cand.meta_json).ok();
        let e_source_ref = e_meta
            .as_ref()
            .and_then(|v| v.get("source_ref").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let e_turn_index = e_meta
            .as_ref()
            .and_then(|v| v.get("turn_index").and_then(Value::as_i64));
        let same_turn_idx = e_turn_index.is_some() && e_turn_index == in_turn_index;
        let overlap = assistant_contents_match_or_overlap(&cand_content, content);

        if ts > 0 && cand.created_at == ts {
            if same_turn_idx && overlap {
                return Ok(Some(cand));
            }
            if overlap || (same_turn_idx && e_source_ref.is_some() && e_source_ref == in_source_ref)
            {
                if best_exact_ts_overlap.is_none() {
                    best_exact_ts_overlap = Some(cand);
                }
                continue;
            }
        }

        // Distinct explicit turn indices from the same source at different timestamps are separate turns.
        if e_source_ref.is_some()
            && e_source_ref == in_source_ref
            && e_turn_index.is_some()
            && in_turn_index.is_some()
            && e_turn_index != in_turn_index
        {
            continue;
        }

        if overlap
            && (collapse_whitespace_lowercase(&cand_content)
                == collapse_whitespace_lowercase(content)
                || same_turn_idx)
            && best_window_match.is_none()
        {
            best_window_match = Some(cand);
        }
    }

    Ok(best_exact_ts_overlap.or(best_window_match))
}

fn merge_turn_assistant_local_meta_in_tx(
    tx: &Transaction<'_>,
    existing: &ExistingTurnCandidate,
    hints: &TurnMetaHints,
    incoming_local_meta_json: &str,
) -> Result<(), StoreError> {
    let e_meta = serde_json::from_str::<Value>(&existing.meta_json).ok();
    let e_meta_model = e_meta
        .as_ref()
        .and_then(|v| v.get("model").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut lm_obj = serde_json::from_str::<Value>(&existing.local_meta_json)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let mut changed = false;

    if let Some(model) = hints.model.as_deref() {
        let already_has_model = e_meta_model.is_some()
            || lm_obj
                .get("resolved_model")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
        if !already_has_model {
            lm_obj.insert("resolved_model".to_owned(), json!(model));
            changed = true;
        }
    }

    if is_context_only_local_meta(&existing.local_meta_json)
        && !is_context_only_local_meta(incoming_local_meta_json)
    {
        lm_obj.insert("context_only".to_owned(), json!(false));
        changed = true;
    }

    if changed {
        tx.execute(
            "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
            params![Value::Object(lm_obj).to_string(), existing.id],
        )?;
    }
    Ok(())
}

fn has_any_active_outgoing_replies_to_in_tx(
    tx: &Transaction<'_>,
    source_id: &str,
) -> Result<bool, StoreError> {
    let exists: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM arrows \
             WHERE source_id = ?1 \
               AND role = 'causal' AND type = 'replies_to' \
               AND status <> 'pruned' AND valid_until IS NULL \
             LIMIT 1",
            params![source_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

fn find_prev_session_turn_user_in_tx(
    tx: &Transaction<'_>,
    scope: &TurnLookupScope<'_>,
    cur_node_id: &str,
    cur_created_at: i64,
    cur_rowid: i64,
    incoming_turn_index: Option<i64>,
) -> Result<Option<String>, StoreError> {
    // Skip cross-batch DB lookup if `cur_node_id` already has an active non-pruned outgoing
    // `causal.replies_to` arrow so re-ingest never attaches a second parent or backwards edge.
    if has_any_active_outgoing_replies_to_in_tx(tx, cur_node_id)? {
        return Ok(None);
    }
    let otr_clause = if scope.is_otr_or_shredded {
        "COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) <> 0"
    } else {
        "COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0"
    };
    let sql = format!(
        "SELECT n.id, n.meta_json, n.local_meta_json FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE n.kind = 'turn_user' \
           AND n.created_at <= ?5 \
           AND n.author_pubkey = ?1 \
           AND n.id <> ?2 \
           AND json_extract(n.meta_json, '$.session_id') = ?3 \
           AND COALESCE(json_extract(n.meta_json, '$.modality'), '') = ?4 \
           AND (n.created_at < ?5 OR (n.created_at = ?5 AND n.rowid < ?6)) \
           AND ev.effective_visibility = ?7 \
           AND {otr_clause} \
           AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
           AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
           AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0 \
           AND NOT ({}) \
         ORDER BY n.created_at DESC, n.rowid DESC",
        super::retrieval::PRUNED_REPLY_TOMBSTONE_EXISTS
    );
    let mut stmt = tx.prepare(&sql)?;
    let mut rows = stmt.query(params![
        scope.author_pubkey,
        cur_node_id,
        scope.session_id,
        scope.modality,
        cur_created_at,
        cur_rowid,
        scope.visibility.as_str(),
    ])?;
    let positive_incoming_ti = incoming_turn_index.filter(|&ti| ti > 0);
    while let Some(row) = rows.next()? {
        let cand_id: String = row.get(0)?;
        let cand_meta: String = row.get(1)?;
        let cand_local: String = row.get(2)?;
        let cand_is_otr_or_shredded = super::privacy::is_off_the_record_local_meta(&cand_local)
            || super::privacy::is_shredded_local_meta(&cand_local);
        if cand_is_otr_or_shredded != scope.is_otr_or_shredded {
            continue;
        }
        if let Some(in_ti) = positive_incoming_ti {
            if let Some(cand_ti) = effective_turn_index_from_json(&cand_meta, &cand_local) {
                if cand_ti >= in_ti {
                    continue;
                }
            }
        }
        return Ok(Some(cand_id));
    }
    Ok(None)
}

fn has_active_replies_to_in_tx(
    tx: &Transaction<'_>,
    source_id: &str,
    target_id: &str,
) -> Result<bool, StoreError> {
    let exists: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM arrows \
             WHERE source_id = ?1 AND target_id = ?2 \
               AND role = 'causal' AND type = 'replies_to' \
               AND status <> 'pruned' AND valid_until IS NULL \
             LIMIT 1",
            params![source_id, target_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

fn collapse_whitespace_lowercase(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut first = true;
    for word in s.split_whitespace() {
        if !first {
            out.push(' ');
        }
        first = false;
        for ch in word.chars() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

/// Time window (`±120 s`) used to collapse simultaneous cross-session broadcast copies of the
/// same human `TurnUser` prompt capture across forked/parallel sessions at read time.
const CROSS_SESSION_BROADCAST_DEDUP_WINDOW_MS: u64 = HOOK_BACKFILL_DEDUP_WINDOW_MS.unsigned_abs();

/// Standard English stopwords filtered from lexical prompt/meme queries (sorted ASCII for binary
/// search). When every token in a query is a stopword, callers fall back to the unfiltered tokens.
const PROMPT_QUERY_STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "been", "being", "by", "can", "could", "did", "do",
    "does", "for", "from", "had", "has", "have", "how", "in", "into", "is", "it", "its", "may",
    "might", "more", "most", "must", "no", "not", "of", "on", "or", "our", "out", "over", "shall",
    "should", "so", "some", "such", "than", "that", "the", "their", "them", "then", "there",
    "these", "they", "this", "those", "through", "to", "too", "under", "up", "very", "was", "we",
    "were", "what", "when", "where", "which", "while", "who", "why", "will", "with", "would",
    "your",
];

fn is_prompt_query_stopword(term: &str) -> bool {
    PROMPT_QUERY_STOPWORDS.binary_search(&term).is_ok()
}

fn filter_stopword_terms(mut terms: Vec<String>) -> Vec<String> {
    if terms.iter().any(|t| !is_prompt_query_stopword(t.as_str())) {
        terms.retain(|t| !is_prompt_query_stopword(t.as_str()));
    }
    terms
}

fn extract_prompt_query_terms(query_trimmed: Option<&str>) -> Vec<String> {
    let mut terms = filter_stopword_terms(
        query_trimmed
            .unwrap_or("")
            .split(|c: char| !c.is_alphanumeric())
            .map(|s| s.trim().to_lowercase())
            .filter(|s| s.chars().count() >= 2)
            .collect(),
    );
    if terms.is_empty() {
        if let Some(q) = query_trimmed {
            terms.push(q.to_lowercase());
        }
    }
    let mut seen_terms: BTreeSet<String> = BTreeSet::new();
    terms.retain(|t| seen_terms.insert(t.clone()));
    terms
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct PromptQuoteRank {
    hits: usize,
    not_micro: bool,
    traced: bool,
    has_host: bool,
    has_rich_turn_index: bool,
    source_ref_len: usize,
    created_at: i64,
    node_id: String,
}

pub(crate) fn query_matching_prompt_quotes_in_conn(
    conn: &Connection,
    query: Option<&str>,
    limit: usize,
) -> Result<Vec<PromptQuoteHit>, StoreError> {
    query_matching_prompt_quotes_filtered_in_conn(conn, query, None, None, limit)
}

pub(crate) fn query_matching_prompt_quotes_filtered_in_conn(
    conn: &Connection,
    query: Option<&str>,
    as_of: Option<i64>,
    exclude_session_id: Option<&str>,
    limit: usize,
) -> Result<Vec<PromptQuoteHit>, StoreError> {
    let cap = limit.clamp(1, 40);
    let query_trimmed = query.map(str::trim).filter(|s| !s.is_empty());
    let exclude_session = exclude_session_id.map(str::trim).filter(|s| !s.is_empty());
    let terms = extract_prompt_query_terms(query_trimmed);

    let mut sql_params: Vec<rusqlite::types::Value> = Vec::new();
    let mut filter_clauses = String::new();
    if let Some(ts) = as_of {
        sql_params.push(rusqlite::types::Value::Integer(ts));
        let idx = sql_params.len();
        filter_clauses.push_str(&format!(" AND n.created_at <= ?{idx}"));
    }
    if let Some(ex) = exclude_session {
        sql_params.push(rusqlite::types::Value::Text(ex.to_owned()));
        let idx = sql_params.len();
        filter_clauses.push_str(&format!(
            " AND COALESCE(\
                NULLIF(TRIM(json_extract(n.meta_json, '$.session_id')), ''), \
                NULLIF(TRIM(json_extract(n.meta_json, '$.dsh.session_id')), ''), \
                ''\
              ) <> ?{idx}"
        ));
    }

    let rows: Vec<Node> = if query_trimmed.is_none() {
        // Browsing recent prompt quotes without a search query: exclude low-entropy micro acks in
        // SQL so they never crowd out substantive or high-friction prompts from the 400-row window.
        let sql = format!(
            "SELECT {NODE_COLUMNS} FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.kind = 'turn_user' \
               AND n.author_role = 'human' \
               AND {}{filter_clauses} \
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
            .query_map(rusqlite::params_from_iter(sql_params.iter()), row_to_node)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out
    } else if !terms.is_empty() && terms.len() <= 16 && terms.iter().all(|t| t.is_ascii()) {
        // Push ASCII substring filtering down into SQL BEFORE LIMIT so high-volume short prompts
        // (`"go"`, `"ok"`, etc.) can never evict older matching prompts from the recall window,
        // while still allowing exact queries against short prompts (`"stop"`, `"revert"`, etc.).
        let mut predicates: Vec<String> = Vec::with_capacity(terms.len());
        for term in &terms {
            sql_params.push(rusqlite::types::Value::Text(term.clone()));
            let idx = sql_params.len();
            predicates.push(format!("instr(lower(n.content), ?{idx}) > 0"));
        }
        let sql = format!(
            "SELECT {NODE_COLUMNS} FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.kind = 'turn_user' \
               AND n.author_role = 'human' \
               AND {}{filter_clauses} \
               AND ({}) \
             ORDER BY n.created_at DESC, n.id DESC LIMIT 400",
            super::retrieval::READABLE_PREDICATE,
            predicates.join(" OR ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let out = stmt
            .query_map(rusqlite::params_from_iter(sql_params.iter()), row_to_node)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out
    } else {
        // Fallback for non-ASCII or very long queries: scan a generous window and fold Unicode in Rust.
        let sql = format!(
            "SELECT {NODE_COLUMNS} FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.kind = 'turn_user' \
               AND n.author_role = 'human' \
               AND {}{filter_clauses} \
             ORDER BY n.created_at DESC, n.id DESC LIMIT 4000",
            super::retrieval::READABLE_PREDICATE
        );
        let mut stmt = conn.prepare(&sql)?;
        let out = stmt
            .query_map(rusqlite::params_from_iter(sql_params.iter()), row_to_node)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out
    };

    // Stage 1: Intra-session dedup keyed by `(author_pubkey, session_id, collapsed_content)`.
    let mut intra_session: BTreeMap<(String, String, String), (PromptQuoteRank, PromptQuoteHit)> =
        BTreeMap::new();
    for node in rows {
        if as_of.is_some_and(|ts| node.created_at > ts) {
            continue;
        }
        let is_micro = is_micro_turn_node(&node.content, &node.meta_json, &node.local_meta_json);
        if query_trimmed.is_none() && is_micro {
            continue;
        }
        if super::privacy::is_off_the_record_local_meta(&node.local_meta_json)
            || super::privacy::is_shredded_local_meta(&node.local_meta_json)
        {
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
        let meta_val = serde_json::from_str::<Value>(&node.meta_json).ok();
        let session_id = super::retrieval::extract_node_session_id(meta_val.as_ref());
        if exclude_session.is_some_and(|ex| session_id.as_deref() == Some(ex)) {
            continue;
        }
        let prov = resolve_block_provenance_in_conn(conn, &node, None);
        let local_meta_val = serde_json::from_str::<Value>(&node.local_meta_json).ok();
        let host = meta_val
            .as_ref()
            .and_then(|v| v.get("host").and_then(Value::as_str))
            .map(ToOwned::to_owned);
        let has_rich_turn_index = meta_val
            .as_ref()
            .and_then(|v| v.get("turn_index").and_then(Value::as_i64))
            .is_some_and(|i| i > 0)
            || local_meta_val
                .as_ref()
                .and_then(|v| v.get("resolved_turn_index").and_then(Value::as_i64))
                .is_some_and(|i| i > 0);
        let source_ref_len = meta_val
            .as_ref()
            .and_then(|v| v.get("source_ref").and_then(Value::as_str))
            .map(str::len)
            .unwrap_or(0);

        let collapsed = collapse_whitespace_lowercase(&node.content);
        let created_at = node.created_at;
        let dedup_key = (
            node.author_pubkey,
            session_id.as_deref().unwrap_or("").to_owned(),
            collapsed,
        );
        let rank = PromptQuoteRank {
            hits,
            not_micro: !is_micro,
            traced: prov.traced,
            has_host: host.is_some(),
            has_rich_turn_index,
            source_ref_len,
            created_at,
            node_id: node.id.clone(),
        };
        let hit = PromptQuoteHit {
            node_id: node.id,
            content: node.content,
            created_at,
            date_iso: format_epoch_ms_iso_date(created_at),
            host,
            session_id,
            author_label: prov.author_label,
            traced: prov.traced,
        };
        match intra_session.entry(dedup_key) {
            Entry::Occupied(mut occ) => {
                if rank > occ.get().0 {
                    occ.insert((rank, hit));
                }
            }
            Entry::Vacant(vac) => {
                vac.insert((rank, hit));
            }
        }
    }

    // Stage 2: Cross-session simultaneous broadcast dedup (`±120 s`) keyed by
    // `(author_pubkey, collapsed_content)`. Collapses parallel/forked-session duplicates while
    // keeping identical text uttered `> 120 s` apart in distinct sessions.
    let mut by_author_content: BTreeMap<(String, String), Vec<(PromptQuoteRank, PromptQuoteHit)>> =
        BTreeMap::new();
    for ((author_pubkey, _session_id, collapsed), entry) in intra_session {
        by_author_content
            .entry((author_pubkey, collapsed))
            .or_default()
            .push(entry);
    }
    let mut entries: Vec<(PromptQuoteRank, PromptQuoteHit)> = Vec::new();
    for mut group in by_author_content.into_values() {
        if group.len() <= 1 {
            entries.extend(group);
            continue;
        }
        group.sort_by(|(a, _), (b, _)| b.cmp(a));
        let mut kept: Vec<(PromptQuoteRank, PromptQuoteHit)> = Vec::with_capacity(group.len());
        for cand in group {
            let is_broadcast_dup = kept.iter().any(|(_, existing)| {
                cand.1.created_at.abs_diff(existing.created_at)
                    <= CROSS_SESSION_BROADCAST_DEDUP_WINDOW_MS
            });
            if !is_broadcast_dup {
                kept.push(cand);
            }
        }
        entries.extend(kept);
    }

    entries.sort_by(|(a, _), (b, _)| {
        b.hits
            .cmp(&a.hits)
            .then_with(|| b.not_micro.cmp(&a.not_micro))
            .then_with(|| b.traced.cmp(&a.traced))
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| b.node_id.cmp(&a.node_id))
    });
    Ok(entries.into_iter().take(cap).map(|(_, h)| h).collect())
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
            let mut session_tails: BTreeMap<(String, Visibility, bool), String> = BTreeMap::new();
            let mut legacy_unscoped_turn_tails: BTreeMap<String, String> = BTreeMap::new();
            let mut batch_claimed_user_ids: BTreeSet<String> = BTreeSet::new();
            let mut batch_claimed_assistant_ids: BTreeSet<String> = BTreeSet::new();

            for mut item in items {
                let hints = parse_turn_meta_hints(item.node.meta_json.as_deref());
                let item_kind = item.node.kind;
                let item_author_pubkey = item.node.author_pubkey.clone();
                let item_vis = item.node.visibility;
                let item_content = item.node.content.clone();
                let item_micro_stance = extract_micro_stance_from_local_meta(&item.local_meta_json);
                let is_prompt_turn_capture =
                    item_kind == NodeKind::TurnUser && hints.is_prompt_or_voice_capture;
                let item_is_shredded =
                    super::privacy::is_shredded_local_meta(&item.local_meta_json);
                let item_is_otr_or_shredded =
                    super::privacy::is_off_the_record_local_meta(&item.local_meta_json)
                        || item_is_shredded;
                // Preserve legacy unpartitioned sequential chaining ONLY for raw unscoped
                // `TurnUser` batches without `meta_json.session_id` or privacy flags (used by
                // mixed-visibility propagation regressions). All session-scoped turns, prompt/voice
                // captures, `TurnAssistant` turns, and OTR/shredded turns stay strictly
                // partitioned by exact `(Visibility, is_otr_or_shredded)`.
                let is_legacy_unscoped_turn_user = item_kind == NodeKind::TurnUser
                    && !is_prompt_turn_capture
                    && hints.session_id.is_none()
                    && !item_is_otr_or_shredded;

                let in_batch_prev = if is_legacy_unscoped_turn_user {
                    legacy_unscoped_turn_tails.get(&item.session_key).cloned()
                } else if item_is_shredded {
                    None
                } else {
                    session_tails
                        .get(&(item.session_key.clone(), item_vis, item_is_otr_or_shredded))
                        .cloned()
                };

                // Preserve `parent_id` for `TurnAssistant` -> `TurnUser` and legacy batches while
                // keeping `TurnUser` prompt/voice captures `parent_id`-stable so JCS IDs remain
                // identical between live single-turn hooks and multi-turn backfills.
                if !is_prompt_turn_capture
                    && item.node.parent_id.is_none()
                    && item.replies_to_prev_in_session
                {
                    item.node.parent_id = in_batch_prev.clone();
                }

                let ts = item.node.created_at;
                let pre_exact_id = expected_node_id_in_tx(tx, &item.node)?;
                let (nid, inserted, arrow_ts) = if let Some(existing) =
                    node_in_tx(tx, &pre_exact_id)?
                {
                    (existing.id, false, existing.created_at)
                } else if is_prompt_turn_capture && !item_is_shredded {
                    let fuzzy_dup = if let Some(ref sid) = hints.session_id {
                        let scope = TurnLookupScope {
                            author_pubkey: &item_author_pubkey,
                            session_id: sid,
                            modality: &hints.modality,
                            visibility: item_vis,
                            is_otr_or_shredded: item_is_otr_or_shredded,
                        };
                        find_fuzzy_duplicate_turn_user_in_tx(
                            tx,
                            &scope,
                            &item.node.content,
                            ts,
                            &hints,
                            &batch_claimed_user_ids,
                        )?
                    } else {
                        None
                    };
                    if let Some(dup) = fuzzy_dup {
                        merge_turn_local_meta_in_tx(tx, &dup, &hints)?;
                        (dup.id, false, dup.created_at)
                    } else {
                        // Automatically bind any pending `stet sensor` keystroke-timing trace
                        // (`stet.trace.v1` + L0 biometrics) onto live human prompt captures before
                        // signing, and persist per-burst rows into `v8_bursts`.
                        let consumed_trace =
                            maybe_attach_sensor_trace_in_tx(tx, &mut item.node, &hints)?;
                        let (nid, ins) =
                            insert_node_idem_in_tx(tx, item.node, &item.local_meta_json)?;
                        if ins {
                            if let Some(ref consumed) = consumed_trace {
                                super::sensor_trace::persist_sensor_bursts_in_tx(
                                    tx, &nid, consumed,
                                )?;
                            }
                        }
                        (nid, ins, ts)
                    }
                } else if item_kind == NodeKind::TurnAssistant && !item_is_shredded {
                    let fuzzy_asst_dup = if let Some(ref sid) = hints.session_id {
                        let scope = TurnLookupScope {
                            author_pubkey: &item_author_pubkey,
                            session_id: sid,
                            modality: &hints.modality,
                            visibility: item_vis,
                            is_otr_or_shredded: item_is_otr_or_shredded,
                        };
                        find_fuzzy_duplicate_turn_assistant_in_tx(
                            tx,
                            &scope,
                            &item.node.content,
                            ts,
                            &hints,
                            &batch_claimed_assistant_ids,
                        )?
                    } else {
                        None
                    };
                    if let Some(dup) = fuzzy_asst_dup {
                        merge_turn_assistant_local_meta_in_tx(
                            tx,
                            &dup,
                            &hints,
                            &item.local_meta_json,
                        )?;
                        (dup.id, false, dup.created_at)
                    } else {
                        let (nid, ins) =
                            insert_node_idem_in_tx(tx, item.node, &item.local_meta_json)?;
                        (nid, ins, ts)
                    }
                } else {
                    let (nid, ins) = insert_node_idem_in_tx(tx, item.node, &item.local_meta_json)?;
                    (nid, ins, ts)
                };

                if item_kind == NodeKind::TurnUser {
                    batch_claimed_user_ids.insert(nid.clone());
                } else if item_kind == NodeKind::TurnAssistant {
                    batch_claimed_assistant_ids.insert(nid.clone());
                }
                if root_ids.is_empty() {
                    root_ids.push(nid.clone());
                }
                let nid_state_sql = format!(
                    "SELECT ev.effective_visibility, n.meta_json, n.local_meta_json, {} \
                     FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.id = ?1",
                    super::retrieval::PRUNED_REPLY_TOMBSTONE_EXISTS
                );
                let nid_state: Option<(String, String, String, bool)> = tx
                    .query_row(&nid_state_sql, params![nid], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0))
                    })
                    .optional()?;
                let (nid_eff_vis, db_meta_json, db_local_meta, nid_has_pruned_tombstone) =
                    match nid_state {
                        Some((ev_str, mj, lm, has_tombstone)) => (
                            Visibility::parse(&ev_str).unwrap_or(item_vis),
                            mj,
                            lm,
                            has_tombstone,
                        ),
                        None => (item_vis, String::new(), item.local_meta_json.clone(), false),
                    };
                let nid_is_shredded =
                    item_is_shredded || super::privacy::is_shredded_local_meta(&db_local_meta);
                let nid_is_otr_or_shredded = item_is_otr_or_shredded
                    || super::privacy::is_off_the_record_local_meta(&db_local_meta)
                    || nid_is_shredded;
                let nid_is_pruned =
                    is_pruned_node_meta(&db_meta_json, &db_local_meta) || nid_has_pruned_tombstone;

                if !inserted && item_kind == NodeKind::TurnUser {
                    if let Some(stance) = item_micro_stance {
                        if !nid_is_shredded
                            && !nid_is_otr_or_shredded
                            && !nid_is_pruned
                            && nid_eff_vis == item_vis
                        {
                            merge_micro_stance_into_local_meta_in_tx(
                                tx,
                                &nid,
                                &db_local_meta,
                                stance,
                            )?;
                        }
                    }
                }

                let nid_is_context_only_assistant = item_kind == NodeKind::TurnAssistant
                    && is_context_only_local_meta(&db_local_meta);

                if inserted {
                    ingested_nodes += 1;
                    if item_vis != Visibility::VaultOnly
                        && nid_eff_vis != Visibility::VaultOnly
                        && !nid_is_otr_or_shredded
                        && !nid_is_pruned
                        && !nid_is_context_only_assistant
                    {
                        inserted_ids.push(nid.clone());
                    }
                } else {
                    skipped_duplicates += 1;
                }

                let effective_in_batch_prev = if nid_is_shredded || nid_is_pruned {
                    None
                } else if is_legacy_unscoped_turn_user {
                    if nid_is_otr_or_shredded {
                        None
                    } else {
                        in_batch_prev
                    }
                } else if (nid_eff_vis, nid_is_otr_or_shredded)
                    == (item_vis, item_is_otr_or_shredded)
                {
                    in_batch_prev
                } else {
                    session_tails
                        .get(&(
                            item.session_key.clone(),
                            nid_eff_vis,
                            nid_is_otr_or_shredded,
                        ))
                        .cloned()
                };

                if item.replies_to_prev_in_session && !nid_is_shredded && !nid_is_pruned {
                    // When this session has not yet appeared in the current batch (e.g. a live
                    // single-turn `--hook` invocation), look up the most recent non-pruned
                    // `turn_user` in the same `session_id` under strict visibility & OTR isolation.
                    let prev_tail = match effective_in_batch_prev.clone() {
                        Some(prev) => Some(prev),
                        None if item_kind == NodeKind::TurnUser => {
                            if let Some(ref sid) = hints.session_id {
                                let row_info: Option<(i64, i64)> = tx
                                    .query_row(
                                        "SELECT rowid, created_at FROM nodes WHERE id = ?1",
                                        params![nid],
                                        |r| Ok((r.get(0)?, r.get(1)?)),
                                    )
                                    .optional()?;
                                if let Some((cur_rowid, cur_created_at)) = row_info {
                                    let scope = TurnLookupScope {
                                        author_pubkey: &item_author_pubkey,
                                        session_id: sid,
                                        modality: &hints.modality,
                                        visibility: nid_eff_vis,
                                        is_otr_or_shredded: nid_is_otr_or_shredded,
                                    };
                                    let effective_incoming_ti =
                                        hints.turn_index.filter(|&ti| ti > 0).or_else(|| {
                                            effective_turn_index_from_json(
                                                &db_meta_json,
                                                &db_local_meta,
                                            )
                                            .filter(|&ti| ti > 0)
                                        });
                                    find_prev_session_turn_user_in_tx(
                                        tx,
                                        &scope,
                                        &nid,
                                        cur_created_at,
                                        cur_rowid,
                                        effective_incoming_ti,
                                    )?
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        }
                        None => None,
                    };

                    if let Some(prev) = prev_tail.filter(|p| *p != nid) {
                        if has_active_replies_to_in_tx(tx, &nid, &prev)?
                            || super::arrow_would_cycle(
                                tx,
                                ArrowRole::Causal,
                                &nid,
                                &prev,
                                None,
                                true,
                            )?
                        {
                            skipped_duplicates += 1;
                        } else {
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
                                    valid_from: arrow_ts,
                                    valid_until: None,
                                    created_at: arrow_ts,
                                },
                            )?;
                            if a_ins {
                                ingested_arrows += 1;
                            } else {
                                skipped_duplicates += 1;
                            }
                        }
                    }
                }

                // Mint human-signed `canon` `preference.prefers` / `preference.rejects` arrows
                // strictly from a readable human micro-turn onto an immediately preceding readable
                // `TurnAssistant` proposal in the same exact visibility and modality partition.
                if let Some(stance) = item_micro_stance {
                    if item_kind == NodeKind::TurnUser
                        && !nid_is_shredded
                        && !nid_is_otr_or_shredded
                        && !nid_is_pruned
                        && nid_eff_vis == item_vis
                    {
                        let effective_modality = if !hints.modality.is_empty() {
                            normalized_turn_modality(&hints.modality)
                        } else {
                            extract_normalized_turn_modality_from_json(&db_meta_json)
                        };
                        let stance_candidate = match effective_in_batch_prev {
                            Some(prev) => Some(prev),
                            None => {
                                let effective_sid = hints.session_id.clone().or_else(|| {
                                    serde_json::from_str::<Value>(&db_meta_json).ok().and_then(
                                        |v| super::retrieval::extract_node_session_id(Some(&v)),
                                    )
                                });
                                if let Some(ref sid) = effective_sid {
                                    let row_info: Option<(i64, i64)> = tx
                                        .query_row(
                                            "SELECT rowid, created_at FROM nodes WHERE id = ?1",
                                            params![nid],
                                            |r| Ok((r.get(0)?, r.get(1)?)),
                                        )
                                        .optional()?;
                                    if let Some((cur_rowid, cur_created_at)) = row_info {
                                        find_prev_session_turn_assistant_in_tx(
                                            tx,
                                            sid,
                                            &effective_modality,
                                            nid_eff_vis,
                                            &nid,
                                            cur_created_at,
                                            cur_rowid,
                                        )?
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                }
                            }
                        };

                        if let Some(prev_assistant_id) = stance_candidate.filter(|p| *p != nid) {
                            if is_valid_stance_target_assistant_in_tx(
                                tx,
                                &prev_assistant_id,
                                nid_eff_vis,
                                &effective_modality,
                            )? {
                                let stance_arrow_type = match stance {
                                    MicroTurnStance::Endorse => ArrowType::Prefers,
                                    MicroTurnStance::Reject => ArrowType::Rejects,
                                };
                                if has_active_preference_arrow_in_tx(
                                    tx,
                                    &nid,
                                    &prev_assistant_id,
                                    &stance_arrow_type,
                                )? {
                                    if has_active_human_canon_preference_arrow_in_tx(
                                        tx,
                                        &nid,
                                        &prev_assistant_id,
                                        &stance_arrow_type,
                                        &root_pubkey,
                                    )? {
                                        clear_context_only_in_local_meta_in_tx(
                                            tx,
                                            &prev_assistant_id,
                                        )?;
                                    }
                                    skipped_duplicates += 1;
                                } else {
                                    let trigger_excerpt =
                                        truncate_micro_trigger_excerpt(&item_content, 80);
                                    let (_, p_ins) = insert_arrow_idem_in_tx(
                                        tx,
                                        NewArrow {
                                            id: String::new(),
                                            source_id: nid.clone(),
                                            target_id: prev_assistant_id.clone(),
                                            role: ArrowRole::Preference,
                                            arrow_type: stance_arrow_type.clone(),
                                            author_pubkey: root_pubkey.clone(),
                                            status: ArrowStatus::Canon,
                                            rationale: Some(format!(
                                                "human micro-{}: {}",
                                                stance.as_str(),
                                                trigger_excerpt
                                            )),
                                            meta_json: Some(
                                                json!({
                                                    "micro_stance": stance.as_str(),
                                                    "trigger_text": trigger_excerpt,
                                                })
                                                .to_string(),
                                            ),
                                            valid_from: arrow_ts,
                                            valid_until: None,
                                            created_at: arrow_ts,
                                        },
                                    )?;
                                    if p_ins {
                                        clear_context_only_in_local_meta_in_tx(
                                            tx,
                                            &prev_assistant_id,
                                        )?;
                                        ingested_arrows += 1;
                                    } else {
                                        if has_active_human_canon_preference_arrow_in_tx(
                                            tx,
                                            &nid,
                                            &prev_assistant_id,
                                            &stance_arrow_type,
                                            &root_pubkey,
                                        )? {
                                            clear_context_only_in_local_meta_in_tx(
                                                tx,
                                                &prev_assistant_id,
                                            )?;
                                        }
                                        skipped_duplicates += 1;
                                    }
                                }
                            }
                        }
                    }
                }
                if is_legacy_unscoped_turn_user && !nid_is_otr_or_shredded && !nid_is_pruned {
                    legacy_unscoped_turn_tails.insert(item.session_key.clone(), nid.clone());
                }
                if !nid_is_shredded && !nid_is_pruned {
                    session_tails
                        .insert((item.session_key, nid_eff_vis, nid_is_otr_or_shredded), nid);
                }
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
        let q_terms = filter_stopword_terms(
            query_str
                .as_deref()
                .unwrap_or("")
                .split(|c: char| !c.is_alphanumeric())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| s.len() >= 2)
                .collect(),
        );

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Key;
    use crate::v8::identity::RootEntropy;

    fn open_test_vault() -> Vault {
        Vault::open_in_memory_with_entropy(
            Key::from_bytes([0x64; 32]),
            RootEntropy::from_bytes([0x48; 32]),
        )
        .expect("open in-memory v8 vault")
    }

    fn query_filtered(
        vault: &Vault,
        query: Option<&str>,
        as_of: Option<i64>,
        exclude_session_id: Option<&str>,
        limit: usize,
    ) -> Vec<PromptQuoteHit> {
        let q = query.map(ToOwned::to_owned);
        let ex = exclude_session_id.map(ToOwned::to_owned);
        vault
            .read_only(move |conn| {
                query_matching_prompt_quotes_filtered_in_conn(
                    conn,
                    q.as_deref(),
                    as_of,
                    ex.as_deref(),
                    limit,
                )
            })
            .expect("query_matching_prompt_quotes_filtered_in_conn")
    }

    #[test]
    fn extract_prompt_query_terms_deduplicates_in_order_and_respects_fallbacks() {
        assert_eq!(
            extract_prompt_query_terms(Some("rope the helical ROPE into spectral helical")),
            vec!["rope", "helical", "spectral"]
        );

        let repeated = format!("{} helical", "rope ".repeat(20));
        let deduped = extract_prompt_query_terms(Some(repeated.as_str()));
        assert_eq!(deduped, vec!["rope", "helical"]);
        assert!(deduped.len() <= 16);

        assert_eq!(
            extract_prompt_query_terms(Some("into THE into and the")),
            vec!["into", "the", "and"]
        );
        assert_eq!(extract_prompt_query_terms(Some("x")), vec!["x"]);
        assert!(extract_prompt_query_terms(None).is_empty());
    }

    #[test]
    fn filtered_prompt_quotes_excludes_session_and_future_before_broadcast_dedup_and_cap() {
        let vault = open_test_vault();
        let root_pk = vault.root_actor().unwrap().pubkey;
        let base_ts = 1_766_590_000_000i64;

        let shared_text = "Comparing café spectral rotary coupling across forked sessions.";
        vault
            .insert_node(NewNode {
                id: "valid-earlier".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: shared_text.into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "source_ref": "antigravity",
                        "session_id": "s-valid",
                        "turn_index": 0,
                        "host": "antigravity",
                        "provenance_role": "human",
                        "provenance_label": "Peter Wei",
                        "provenance_source": "prompt_capture",
                    })
                    .to_string(),
                ),
                created_at: base_ts,
            })
            .unwrap();

        vault
            .insert_node(NewNode {
                id: "excluded-top-rich".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: shared_text.into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "source_ref": "antigravity:/Users/demo/brain",
                        "session_id": "s-excluded",
                        "turn_index": 42,
                        "host": "antigravity",
                        "provenance_role": "human",
                        "provenance_label": "Peter Wei",
                        "provenance_source": "prompt_capture",
                        "trace_root_hash": "1111111111111111111111111111111111111111111111111111111111111111",
                    })
                    .to_string(),
                ),
                created_at: base_ts + 2_000,
            })
            .unwrap();

        vault
            .insert_node(NewNode {
                id: "excluded-slot-stealer".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: "Comparing café spectral rotary coupling diagnostics extra.".into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "source_ref": "antigravity:/Users/demo/brain/extra",
                        "session_id": "s-excluded",
                        "turn_index": 60,
                        "host": "antigravity",
                        "provenance_role": "human",
                        "provenance_label": "Peter Wei",
                        "provenance_source": "prompt_capture",
                        "trace_root_hash": "2222222222222222222222222222222222222222222222222222222222222222",
                    })
                    .to_string(),
                ),
                created_at: base_ts + 4_000,
            })
            .unwrap();

        vault
            .insert_node(NewNode {
                id: "future-rich".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: shared_text.into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "source_ref": "antigravity:/Users/demo/brain/future",
                        "session_id": "s-future",
                        "turn_index": 99,
                        "host": "antigravity",
                        "provenance_role": "human",
                        "provenance_label": "Peter Wei",
                        "provenance_source": "prompt_capture",
                        "trace_root_hash": "3333333333333333333333333333333333333333333333333333333333333333",
                    })
                    .to_string(),
                ),
                created_at: base_ts + 15_000,
            })
            .unwrap();

        vault
            .insert_node(NewNode {
                id: "future-slot-stealer".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: "Comparing café spectral rotary coupling diagnostics future.".into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "source_ref": "antigravity:/Users/demo/brain/future-extra",
                        "session_id": "s-future",
                        "turn_index": 61,
                        "host": "antigravity",
                        "provenance_role": "human",
                        "provenance_label": "Peter Wei",
                        "provenance_source": "prompt_capture",
                        "trace_root_hash": "4444444444444444444444444444444444444444444444444444444444444444",
                    })
                    .to_string(),
                ),
                created_at: base_ts + 16_000,
            })
            .unwrap();

        let dsh_text = "Validating nested dsh session filtering before broadcast collapse.";
        vault
            .insert_node(NewNode {
                id: "valid-dsh-earlier".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: dsh_text.into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "source_ref": "antigravity",
                        "session_id": "s-valid-2",
                        "turn_index": 0,
                        "host": "antigravity",
                        "provenance_role": "human",
                        "provenance_label": "Peter Wei",
                        "provenance_source": "prompt_capture",
                    })
                    .to_string(),
                ),
                created_at: base_ts,
            })
            .unwrap();

        vault
            .insert_node(NewNode {
                id: "excluded-dsh-rich".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk,
                parent_id: None,
                span: None,
                content: dsh_text.into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "source_ref": "antigravity:/Users/demo/brain/dsh",
                        "dsh": { "session_id": "s-dsh-excl" },
                        "turn_index": 55,
                        "host": "antigravity",
                        "provenance_role": "human",
                        "provenance_label": "Peter Wei",
                        "provenance_source": "prompt_capture",
                        "trace_root_hash": "5555555555555555555555555555555555555555555555555555555555555555",
                    })
                    .to_string(),
                ),
                created_at: base_ts + 2_000,
            })
            .unwrap();

        // Control: without filters, the richer simultaneous broadcast copy shadows `valid-earlier`.
        let unfiltered = query_filtered(&vault, Some("spectral rotary"), None, None, 10);
        assert!(unfiltered.iter().any(|h| h.node_id == "future-rich"));
        assert!(unfiltered.iter().all(|h| h.node_id != "valid-earlier"));

        // Combined `as_of` + trimmed `exclude_session_id` with `limit = 1` across ASCII pushdown
        // and Unicode fallback: neither excluded-session nor post-`as_of` richer copies shadow
        // `valid-earlier` or consume the single result slot.
        for q in [Some("spectral rotary"), Some("café spectral")] {
            let hits = query_filtered(&vault, q, Some(base_ts + 5_000), Some("  s-excluded  "), 1);
            assert_eq!(hits.len(), 1, "query={q:?} hits={hits:?}");
            assert_eq!(hits[0].node_id, "valid-earlier", "query={q:?}");
        }

        // Unqueried browse (`query = None`): `as_of` and `exclude_session_id` apply before
        // broadcast dedup and LIMIT.
        let unqueried_as_of = query_filtered(&vault, None, Some(base_ts + 1_000), None, 2);
        let unqueried_ids: BTreeSet<&str> =
            unqueried_as_of.iter().map(|h| h.node_id.as_str()).collect();
        assert_eq!(
            unqueried_ids,
            BTreeSet::from(["valid-earlier", "valid-dsh-earlier"])
        );

        let unqueried_excl =
            query_filtered(&vault, None, Some(base_ts + 5_000), Some("s-excluded"), 10);
        let unqueried_excl_ids: BTreeSet<&str> =
            unqueried_excl.iter().map(|h| h.node_id.as_str()).collect();
        assert_eq!(
            unqueried_excl_ids,
            BTreeSet::from(["valid-earlier", "excluded-dsh-rich"])
        );

        // Nested `dsh.session_id` exclusion applies before broadcast dedup; blank exclusion is a no-op.
        let dsh_excl = query_filtered(
            &vault,
            Some("nested dsh broadcast"),
            None,
            Some("s-dsh-excl"),
            1,
        );
        assert_eq!(dsh_excl.len(), 1);
        assert_eq!(dsh_excl[0].node_id, "valid-dsh-earlier");

        let dsh_blank = query_filtered(&vault, Some("nested dsh broadcast"), None, Some("   "), 1);
        assert_eq!(dsh_blank.len(), 1);
        assert_eq!(dsh_blank[0].node_id, "excluded-dsh-rich");

        vault.close().unwrap();
    }

    #[test]
    fn filtered_prompt_quotes_deduplicates_repeated_query_terms_for_hits() {
        let vault = open_test_vault();
        let root_pk = vault.root_actor().unwrap().pubkey;
        let base_ts = 1_766_595_000_000i64;

        vault
            .insert_node(NewNode {
                id: "prompt-single-alpha".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: "Exploring alpha resonance in isolated transformer heads.".into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "source_ref": "antigravity:/Users/demo/brain",
                        "session_id": "s-rep-1",
                        "turn_index": 50,
                        "host": "antigravity",
                        "provenance_role": "human",
                        "provenance_label": "Peter Wei",
                        "provenance_source": "prompt_capture",
                        "trace_root_hash": "6666666666666666666666666666666666666666666666666666666666666666",
                    })
                    .to_string(),
                ),
                created_at: base_ts + 5_000,
            })
            .unwrap();

        vault
            .insert_node(NewNode {
                id: "prompt-dual-beta-gamma".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk,
                parent_id: None,
                span: None,
                content: "Comparing beta and gamma phase coupling across layers.".into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "source_ref": "antigravity",
                        "session_id": "s-rep-2",
                        "turn_index": 0,
                        "host": "antigravity",
                        "provenance_role": "human",
                        "provenance_label": "Peter Wei",
                        "provenance_source": "prompt_capture",
                    })
                    .to_string(),
                ),
                created_at: base_ts,
            })
            .unwrap();

        let repeated_query = format!("{} beta gamma", "alpha ".repeat(20));
        let hits = query_filtered(&vault, Some(repeated_query.as_str()), None, None, 10);
        assert_eq!(hits.len(), 2, "expected both prompts: {hits:?}");
        assert_eq!(
            hits[0].node_id, "prompt-dual-beta-gamma",
            "2 distinct matching terms must outrank 1 term repeated 20x: {hits:?}"
        );
        assert_eq!(hits[1].node_id, "prompt-single-alpha");

        vault.close().unwrap();
    }

    #[test]
    fn context_only_and_ops_polling_helpers_classify_accurately() {
        assert!(is_context_only_local_meta(r#"{"context_only":true}"#));
        assert!(is_context_only_local_meta(
            r#"{"ui_state":"canon","context_only":1}"#
        ));
        assert!(!is_context_only_local_meta(r#"{"context_only":false}"#));
        assert!(!is_context_only_local_meta(r#"{"context_only":0}"#));
        assert!(!is_context_only_local_meta(r#"{"context_only":2}"#));
        assert!(!is_context_only_local_meta(r#"{"context_only":"true"}"#));
        assert!(!is_context_only_local_meta(r#"{"ui_state":"canon"}"#));
        assert!(!is_context_only_local_meta("not json"));
        assert!(!is_context_only_local_meta("true"));

        for ops in [
            "status",
            "status?",
            "Status?",
            "eta",
            "eta?",
            "report",
            "check",
            "ping",
            "?",
            "??",
            "thanks",
            "thanks!",
            "thank you",
            "Thank you!",
            "   ",
        ] {
            assert!(
                is_ops_polling_prompt(ops),
                "expected ops-polling prompt: {ops:?}"
            );
        }

        for non_ops in [
            "it clicks; hmm harder and cooler",
            "yes, start with 1B text",
            "set it up for stet",
            "why?",
            "Check the status of the benchmark and switch to 1B if stalled",
            "yes",
            "drop it",
        ] {
            assert!(
                !is_ops_polling_prompt(non_ops),
                "expected non-ops prompt: {non_ops:?}"
            );
        }
    }

    #[test]
    fn context_only_turn_assistant_skips_autowire_and_unquarantines_on_human_preference() {
        let vault = open_test_vault();
        let root_pk = vault.root_actor().unwrap().pubkey;
        let bot_pk = vault
            .ensure_derived_actor(AuthorRole::Bot, "stet-ingest")
            .unwrap()
            .pubkey;
        let base_ts = 1_766_600_000_000i64;

        let make_user =
            |turn_index: usize, content: &str, ts: i64, local_meta: Value| PreparedTurnNode {
                node: NewNode {
                    id: String::new(),
                    kind: NodeKind::TurnUser,
                    author_pubkey: root_pk.clone(),
                    parent_id: None,
                    span: None,
                    content: content.to_owned(),
                    visibility: Visibility::Public,
                    publish_after: None,
                    heads: vec![],
                    meta_json: Some(
                        json!({
                            "source_ref": "claude",
                            "session_id": "sess-ctx-only",
                            "turn_index": turn_index,
                            "host": "claude",
                            "provenance_role": "human",
                            "provenance_label": "Peter Wei",
                            "provenance_source": "prompt_capture",
                        })
                        .to_string(),
                    ),
                    created_at: ts,
                },
                local_meta_json: local_meta.to_string(),
                replies_to_prev_in_session: true,
                session_key: "sess-ctx-only".to_owned(),
            };

        let make_ctx_asst =
            |turn_index: usize, content: &str, ts: i64, local_meta: Value| PreparedTurnNode {
                node: NewNode {
                    id: String::new(),
                    kind: NodeKind::TurnAssistant,
                    author_pubkey: bot_pk.clone(),
                    parent_id: None,
                    span: None,
                    content: content.to_owned(),
                    visibility: Visibility::Public,
                    publish_after: None,
                    heads: vec![],
                    meta_json: Some(
                        json!({
                            "source_ref": "claude",
                            "session_id": "sess-ctx-only",
                            "turn_index": turn_index,
                            "host": "claude",
                            "provenance_role": "bot",
                            "provenance_label": "stet-ingest",
                            "provenance_source": "actor_signature",
                            "selective_capture_reason": "dialogue_context",
                        })
                        .to_string(),
                    ),
                    created_at: ts,
                },
                local_meta_json: local_meta.to_string(),
                replies_to_prev_in_session: true,
                session_key: "sess-ctx-only".to_owned(),
            };

        // 1. Dialogue-context TurnAssistant with explicit `#bot-quarantine-meme` skips autowire,
        //    wires causal.replies_to `u1 -> a0 -> u0`, and keeps `context_only: true`.
        let (_, n_ins, a_ins, _, m_auto, a_auto) = vault
            .ingest_turns_batch_atomic(vec![
                make_user(
                    0,
                    "Compare retrieval architectures for dialogue context.",
                    base_ts,
                    json!({"ui_state": "canon", "prompt_signal": "substantive"}),
                ),
                make_ctx_asst(
                    0,
                    "I recommend #bot-quarantine-meme isolation for dialogue context turns so they stay searchable via session neighbors without polluting memes.",
                    base_ts + 1_000,
                    json!({"ui_state": "canon", "context_only": true, "keep_tag": "preserved"}),
                ),
                make_user(
                    1,
                    "it clicks; hmm harder and cooler",
                    base_ts + 5_000,
                    json!({"ui_state": "canon", "prompt_signal": "substantive"}),
                ),
            ])
            .unwrap();
        assert_eq!(n_ins, 3);
        assert_eq!(a_ins, 2, "expected only u1->a0 and a0->u0 replies_to");
        assert_eq!(
            m_auto, 0,
            "context_only TurnAssistant must not mint #memes via autowire"
        );
        assert_eq!(a_auto, 0);

        let asst_id: String = vault
            .read_only(|conn| {
                conn.query_row(
                    "SELECT id FROM nodes WHERE kind = 'turn_assistant' LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .map_err(StoreError::from)
            })
            .unwrap();
        let asst_lm_before: Value = vault
            .read_only({
                let id = asst_id.clone();
                move |conn| {
                    let raw: String = conn.query_row(
                        "SELECT local_meta_json FROM nodes WHERE id = ?1",
                        params![id],
                        |r| r.get(0),
                    )?;
                    Ok(serde_json::from_str(&raw).unwrap())
                }
            })
            .unwrap();
        assert_eq!(asst_lm_before["context_only"], true);
        assert_eq!(asst_lm_before["keep_tag"], "preserved");

        // 2. When a human micro-stance endorses a `context_only: true` TurnAssistant,
        //    `context_only` flips to `false` while preserving all other local_meta keys,
        //    and still does NOT autowire `#memes` on the TurnAssistant.
        let asst2 = make_ctx_asst(
            2,
            "Should we also quarantine #bot-promoted-meme until endorsed by a human micro-stance?",
            base_ts + 10_000,
            json!({"ui_state": "canon", "context_only": true, "extra_key": "keep_me"}),
        );
        let endorse_u = make_user(
            3,
            "yes",
            base_ts + 12_000,
            json!({"ui_state": "canon", "prompt_signal": "micro", "micro_stance": "endorse"}),
        );
        let (_, n_ins2, a_ins2, _, m_auto2, a_auto2) = vault
            .ingest_turns_batch_atomic(vec![asst2.clone(), endorse_u.clone()])
            .unwrap();
        assert_eq!(n_ins2, 2);
        assert!(a_ins2 >= 2, "expected replies_to + preference.prefers");
        assert_eq!(
            m_auto2, 0,
            "un-quarantined bot turn must still not autowire #memes"
        );
        assert_eq!(a_auto2, 0);

        let asst2_id: String = vault
            .read_only({
                let first = asst_id.clone();
                move |conn| {
                    conn.query_row(
                        "SELECT id FROM nodes WHERE kind = 'turn_assistant' AND id <> ?1 LIMIT 1",
                        params![first],
                        |r| r.get(0),
                    )
                    .map_err(StoreError::from)
                }
            })
            .unwrap();
        let read_local_meta = |id: &str| -> Value {
            let id_owned = id.to_owned();
            vault
                .read_only(move |conn| {
                    let raw: String = conn.query_row(
                        "SELECT local_meta_json FROM nodes WHERE id = ?1",
                        params![id_owned],
                        |r| r.get(0),
                    )?;
                    Ok(serde_json::from_str(&raw).unwrap())
                })
                .unwrap()
        };
        let asst2_lm = read_local_meta(&asst2_id);
        assert_eq!(asst2_lm["context_only"], false);
        assert_eq!(asst2_lm["ui_state"], "canon");
        assert_eq!(asst2_lm["extra_key"], "keep_me");

        // 3. Even if the preference arrow ALREADY exists while `context_only` was still `true`,
        //    re-ingesting the micro-stance pair un-quarantines `asst2_id` cleanly.
        vault
            .writer
            .write_value({
                let id = asst2_id.clone();
                move |tx| {
                    tx.execute(
                        "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                        params![
                            json!({"ui_state": "canon", "context_only": true, "extra_key": "keep_me"})
                                .to_string(),
                            id
                        ],
                    )?;
                    Ok(())
                }
            })
            .unwrap();
        assert_eq!(read_local_meta(&asst2_id)["context_only"], true);
        let _ = vault
            .ingest_turns_batch_atomic(vec![asst2, endorse_u])
            .unwrap();
        let asst2_lm_after = read_local_meta(&asst2_id);
        assert_eq!(asst2_lm_after["context_only"], false);
        assert_eq!(asst2_lm_after["extra_key"], "keep_me");

        vault.close().unwrap();
    }
}
