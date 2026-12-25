//! `stet ingest` — deterministic, idempotent RFC 8785 JCS content-addressed ingestion for harness
//! turns, Markdown documents, and raw text streams.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use serde_json::json;

use stet_vault::v8::{
    extract_inline_quote_attribution, extract_markdown_authored_at_ms, extract_markdown_provenance,
    ArrowRole, ArrowStatus, ArrowType, AuthorRole, NewArrow, NewNode, NodeKind, QuoteProvenance,
    Vault, Visibility,
};

/// Fixed deterministic epoch for idempotent content-addressed ingestion when input carries no
/// explicit timestamp (`2026-12-22T00:00:00Z`).
const INGEST_BASE_EPOCH_MS: i64 = 1_766_361_600_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IngestFormat {
    Turns,
    Markdown,
    Text,
}

impl IngestFormat {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "turns" | "turn" | "jsonl" | "ndjson" => Some(IngestFormat::Turns),
            "markdown" | "md" => Some(IngestFormat::Markdown),
            "text" | "txt" | "plain" => Some(IngestFormat::Text),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            IngestFormat::Turns => "turns",
            IngestFormat::Markdown => "markdown",
            IngestFormat::Text => "text",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IngestReport {
    pub format: String,
    pub source_ref: String,
    pub visibility: String,
    pub ingested_nodes: usize,
    pub ingested_arrows: usize,
    pub skipped_duplicates: usize,
    pub autowired_memes: usize,
    pub autowired_arrows: usize,
    pub root_node_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct TurnRecord {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    turn_index: Option<usize>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    response: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    content: Option<String>,
}

struct NormalizedTurn {
    session_id: String,
    turn_index: usize,
    prompt: Option<String>,
    response: Option<String>,
}

fn read_input_text(target: Option<&str>) -> Result<(String, String), String> {
    match target {
        None | Some("-") => {
            let mut buf = String::new();
            io::stdin()
                .read_to_string(&mut buf)
                .map_err(|e| format!("failed to read stdin: {e}"))?;
            Ok(("stdin".to_owned(), buf))
        }
        Some(path_str) => {
            let path = Path::new(path_str);
            let raw = fs::read_to_string(path)
                .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
            Ok((path.display().to_string(), raw))
        }
    }
}

fn collect_markdown_files(path: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    if path.is_file() {
        out.push(path.to_path_buf());
        return Ok(());
    }
    if !path.is_dir() {
        return Err(format!("path `{}` does not exist", path.display()));
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(path)
        .map_err(|e| format!("failed to read directory {}: {e}", path.display()))?
        .filter_map(|res| res.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for entry in entries {
        if entry.is_dir() {
            collect_markdown_files(&entry, out)?;
        } else if entry
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
            })
        {
            out.push(entry);
        }
    }
    Ok(())
}

fn detect_format(target: Option<&str>, sample_content: Option<&str>) -> IngestFormat {
    if let Some(t) = target {
        if t != "-" {
            let p = Path::new(t);
            if p.is_dir() {
                return IngestFormat::Markdown;
            }
            if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                if ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown") {
                    return IngestFormat::Markdown;
                }
                if ext.eq_ignore_ascii_case("json") || ext.eq_ignore_ascii_case("jsonl") {
                    return IngestFormat::Turns;
                }
            }
        }
    }
    if let Some(body) = sample_content {
        let trimmed = body.trim_start();
        if (trimmed.starts_with('{') || trimmed.starts_with('['))
            && parse_turns(trimmed, "probe").is_ok()
        {
            return IngestFormat::Turns;
        }
    }
    IngestFormat::Text
}

fn parse_turns(raw: &str, default_session: &str) -> Result<Vec<NormalizedTurn>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("turns input is empty".into());
    }

    let records: Vec<TurnRecord> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed).map_err(|e| format!("invalid turns JSON array: {e}"))?
    } else if let Ok(single) = serde_json::from_str::<TurnRecord>(trimmed) {
        vec![single]
    } else {
        let mut items = Vec::new();
        for (line_idx, line) in trimmed.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let item: TurnRecord = serde_json::from_str(line)
                .map_err(|e| format!("invalid turn JSON at line {}: {e}", line_idx + 1))?;
            items.push(item);
        }
        items
    };

    let mut out = Vec::new();
    let mut pending_role_prompt: Option<(String, String)> = None;
    let mut auto_idx = 0usize;

    for rec in records {
        let session = rec
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_session)
            .to_owned();

        if rec.prompt.is_some() || rec.response.is_some() {
            if let Some((prev_sess, prev_prompt)) = pending_role_prompt.take() {
                out.push(NormalizedTurn {
                    session_id: prev_sess,
                    turn_index: auto_idx,
                    prompt: Some(prev_prompt),
                    response: None,
                });
                auto_idx += 1;
            }
            let idx = rec.turn_index.unwrap_or(auto_idx);
            auto_idx = idx + 1;
            out.push(NormalizedTurn {
                session_id: session,
                turn_index: idx,
                prompt: rec.prompt.filter(|s| !s.trim().is_empty()),
                response: rec.response.filter(|s| !s.trim().is_empty()),
            });
            continue;
        }

        let Some(role) = rec.role.as_deref() else {
            return Err(
                "turn object must include either `prompt`/`response` or `role`/`content`".into(),
            );
        };
        let text = rec
            .content
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "role turn requires non-empty `content`".to_owned())?;

        match role {
            "user" | "human" => {
                if let Some((prev_sess, prev_prompt)) = pending_role_prompt.take() {
                    out.push(NormalizedTurn {
                        session_id: prev_sess,
                        turn_index: auto_idx,
                        prompt: Some(prev_prompt),
                        response: None,
                    });
                    auto_idx += 1;
                }
                pending_role_prompt = Some((session, text));
            }
            "assistant" | "bot" | "model" => {
                if let Some((prev_sess, prev_prompt)) = pending_role_prompt.take() {
                    out.push(NormalizedTurn {
                        session_id: prev_sess,
                        turn_index: auto_idx,
                        prompt: Some(prev_prompt),
                        response: Some(text),
                    });
                } else {
                    out.push(NormalizedTurn {
                        session_id: session,
                        turn_index: auto_idx,
                        prompt: None,
                        response: Some(text),
                    });
                }
                auto_idx += 1;
            }
            other => return Err(format!("unsupported message role `{other}`")),
        }
    }

    if let Some((prev_sess, prev_prompt)) = pending_role_prompt.take() {
        out.push(NormalizedTurn {
            session_id: prev_sess,
            turn_index: auto_idx,
            prompt: Some(prev_prompt),
            response: None,
        });
    }

    if out.is_empty() {
        return Err("no non-empty turns found to ingest".into());
    }
    Ok(out)
}

fn split_markdown_blocks(markdown: &str) -> Vec<(&'static str, String)> {
    let mut blocks = Vec::new();
    let mut current_para = Vec::new();
    let mut in_fence = false;
    let mut current_fence = Vec::new();

    let flush_para = |para: &mut Vec<String>, out: &mut Vec<(&'static str, String)>| {
        if !para.is_empty() {
            let joined = para.join("\n").trim().to_owned();
            if !joined.is_empty() {
                out.push(("paragraph", joined));
            }
            para.clear();
        }
    };

    for line in markdown.lines() {
        let trimmed = line.trim_end();
        if trimmed.trim_start().starts_with("```") {
            if in_fence {
                current_fence.push(trimmed.to_owned());
                let code_block = current_fence.join("\n");
                if !code_block.trim().is_empty() {
                    blocks.push(("code", code_block));
                }
                current_fence.clear();
                in_fence = false;
            } else {
                flush_para(&mut current_para, &mut blocks);
                in_fence = true;
                current_fence.push(trimmed.to_owned());
            }
            continue;
        }
        if in_fence {
            current_fence.push(trimmed.to_owned());
            continue;
        }
        if trimmed.trim().is_empty() {
            flush_para(&mut current_para, &mut blocks);
        } else if trimmed.trim_start().starts_with('#') {
            flush_para(&mut current_para, &mut blocks);
            blocks.push(("heading", trimmed.trim().to_owned()));
        } else {
            current_para.push(trimmed.to_owned());
        }
    }
    if !current_fence.is_empty() {
        blocks.push(("code", current_fence.join("\n")));
    }
    flush_para(&mut current_para, &mut blocks);
    blocks
}

fn record_node(
    vault: &Vault,
    node: NewNode,
    local_meta_json: &str,
    report: &mut IngestReport,
) -> Result<String, String> {
    let (id, inserted) = vault
        .insert_content_node_idempotent(node, local_meta_json.to_owned())
        .map_err(|e| format!("failed to insert node: {e}"))?;
    if inserted {
        report.ingested_nodes += 1;
        let auto = vault
            .autowire_node(&id)
            .map_err(|e| format!("failed to autowire node `{id}`: {e}"))?;
        report.autowired_memes += auto.minted_memes + auto.reused_memes;
        report.autowired_arrows += auto.created_arrows;
    } else {
        report.skipped_duplicates += 1;
    }
    Ok(id)
}

fn record_arrow(
    vault: &Vault,
    arrow: NewArrow,
    report: &mut IngestReport,
) -> Result<String, String> {
    let (id, inserted) = vault
        .insert_content_arrow_idempotent(arrow)
        .map_err(|e| format!("failed to insert arrow: {e}"))?;
    if inserted {
        report.ingested_arrows += 1;
    } else {
        report.skipped_duplicates += 1;
    }
    Ok(id)
}

pub fn execute_ingest(
    vault: &Vault,
    explicit_format: Option<IngestFormat>,
    explicit_source_ref: Option<&str>,
    visibility: Visibility,
    target: Option<&str>,
    provenance_override: Option<(AuthorRole, String)>,
) -> Result<IngestReport, String> {
    if let Some(t) = target {
        if t != "-" && Path::new(t).is_dir() {
            if let Some(fmt) = explicit_format {
                if fmt != IngestFormat::Markdown {
                    return Err(
                        "directory ingestion is only supported with `--format markdown`".into(),
                    );
                }
            }
            let mut files = Vec::new();
            collect_markdown_files(Path::new(t), &mut files)?;
            if files.is_empty() {
                return Err(format!("no .md files found under `{t}`"));
            }
            let source_ref = explicit_source_ref.unwrap_or(t).to_owned();
            let mut report = IngestReport {
                format: IngestFormat::Markdown.as_str().to_owned(),
                source_ref: source_ref.clone(),
                visibility: visibility.as_str().to_owned(),
                ingested_nodes: 0,
                ingested_arrows: 0,
                skipped_duplicates: 0,
                autowired_memes: 0,
                autowired_arrows: 0,
                root_node_ids: Vec::new(),
            };
            for file in files {
                let text = fs::read_to_string(&file)
                    .map_err(|e| format!("failed to read {}: {e}", file.display()))?;
                if split_markdown_blocks(&text).is_empty() {
                    continue;
                }
                let file_mtime_ms = fs::metadata(&file)
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|st| st.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis().min(i64::MAX as u128) as i64);
                let file_ref = format!("{source_ref}:{}", file.display());
                ingest_markdown_doc(
                    vault,
                    &file_ref,
                    &text,
                    file_mtime_ms,
                    visibility,
                    provenance_override.as_ref(),
                    &mut report,
                )?;
            }
            return Ok(report);
        }
    }

    let (inferred_source, content) = read_input_text(target)?;
    let source_ref = explicit_source_ref
        .unwrap_or(inferred_source.as_str())
        .to_owned();
    let format = explicit_format.unwrap_or_else(|| detect_format(target, Some(&content)));

    let mut report = IngestReport {
        format: format.as_str().to_owned(),
        source_ref: source_ref.clone(),
        visibility: visibility.as_str().to_owned(),
        ingested_nodes: 0,
        ingested_arrows: 0,
        skipped_duplicates: 0,
        autowired_memes: 0,
        autowired_arrows: 0,
        root_node_ids: Vec::new(),
    };

    match format {
        IngestFormat::Turns => {
            let turns = parse_turns(&content, &source_ref)?;
            let root = vault.root_actor().map_err(|e| e.to_string())?;
            let bot = vault
                .ensure_derived_actor(AuthorRole::Bot, "stet-ingest")
                .map_err(|e| e.to_string())?;
            let mut prev_tail_id: Option<String> = None;

            for turn in turns {
                let ts = INGEST_BASE_EPOCH_MS + (turn.turn_index as i64) * 2;
                let mut current_prompt_id: Option<String> = None;

                if let Some(prompt_text) = turn.prompt {
                    let meta = json!({
                        "source_ref": source_ref,
                        "session_id": turn.session_id,
                        "turn_index": turn.turn_index,
                    })
                    .to_string();
                    let uid = record_node(
                        vault,
                        NewNode {
                            id: String::new(),
                            kind: NodeKind::TurnUser,
                            author_pubkey: root.pubkey.clone(),
                            parent_id: prev_tail_id.clone(),
                            span: None,
                            content: prompt_text,
                            visibility,
                            publish_after: None,
                            heads: vec![],
                            meta_json: Some(meta),
                            created_at: ts,
                        },
                        r#"{"ui_state":"canon"}"#,
                        &mut report,
                    )?;
                    if report.root_node_ids.is_empty() {
                        report.root_node_ids.push(uid.clone());
                    }
                    if let Some(prev) = &prev_tail_id {
                        record_arrow(
                            vault,
                            NewArrow {
                                id: String::new(),
                                source_id: uid.clone(),
                                target_id: prev.clone(),
                                role: ArrowRole::Causal,
                                arrow_type: ArrowType::RepliesTo,
                                author_pubkey: root.pubkey.clone(),
                                status: ArrowStatus::Canon,
                                rationale: Some("sequential harness turn".into()),
                                meta_json: None,
                                valid_from: ts,
                                valid_until: None,
                                created_at: ts,
                            },
                            &mut report,
                        )?;
                    }
                    current_prompt_id = Some(uid.clone());
                    prev_tail_id = Some(uid);
                }

                if let Some(resp_text) = turn.response {
                    let meta = json!({
                        "source_ref": source_ref,
                        "session_id": turn.session_id,
                        "turn_index": turn.turn_index,
                    })
                    .to_string();
                    let aid = record_node(
                        vault,
                        NewNode {
                            id: String::new(),
                            kind: NodeKind::TurnAssistant,
                            author_pubkey: bot.pubkey.clone(),
                            parent_id: current_prompt_id.clone().or_else(|| prev_tail_id.clone()),
                            span: None,
                            content: resp_text,
                            visibility,
                            publish_after: None,
                            heads: vec![],
                            meta_json: Some(meta),
                            created_at: ts + 1,
                        },
                        r#"{"ui_state":"canon"}"#,
                        &mut report,
                    )?;
                    if report.root_node_ids.is_empty() {
                        report.root_node_ids.push(aid.clone());
                    }
                    if let Some(reply_target) = current_prompt_id.or_else(|| prev_tail_id.clone()) {
                        record_arrow(
                            vault,
                            NewArrow {
                                id: String::new(),
                                source_id: aid.clone(),
                                target_id: reply_target,
                                role: ArrowRole::Causal,
                                arrow_type: ArrowType::RepliesTo,
                                author_pubkey: root.pubkey.clone(),
                                status: ArrowStatus::Canon,
                                rationale: Some("ingested assistant response".into()),
                                meta_json: None,
                                valid_from: ts + 1,
                                valid_until: None,
                                created_at: ts + 1,
                            },
                            &mut report,
                        )?;
                    }
                    prev_tail_id = Some(aid);
                }
            }
        }
        IngestFormat::Markdown => {
            let file_mtime_ms = target
                .filter(|t| *t != "-")
                .and_then(|t| fs::metadata(t).ok())
                .and_then(|m| m.modified().ok())
                .and_then(|st| st.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis().min(i64::MAX as u128) as i64);
            ingest_markdown_doc(
                vault,
                &source_ref,
                &content,
                file_mtime_ms,
                visibility,
                provenance_override.as_ref(),
                &mut report,
            )?;
        }
        IngestFormat::Text => {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                return Err("text input is empty".into());
            }
            let root = vault.root_actor().map_err(|e| e.to_string())?;
            let meta = json!({
                "source_ref": source_ref,
                "ingest_format": "text",
            })
            .to_string();
            let id = record_node(
                vault,
                NewNode {
                    id: String::new(),
                    kind: NodeKind::Block,
                    author_pubkey: root.pubkey,
                    parent_id: None,
                    span: None,
                    content: trimmed.to_owned(),
                    visibility,
                    publish_after: None,
                    heads: vec![],
                    meta_json: Some(meta),
                    created_at: INGEST_BASE_EPOCH_MS,
                },
                r#"{"ui_state":"canon"}"#,
                &mut report,
            )?;
            report.root_node_ids.push(id);
        }
    }

    Ok(report)
}

fn extract_markdown_display_title(markdown: &str, source_ref: &str, first_block: &str) -> String {
    // 1. YAML frontmatter `title:` or `name:`
    let trimmed = markdown.trim_start();
    if let Some(after_open) = trimmed.strip_prefix("---") {
        if let Some(end_idx) = after_open.find("\n---") {
            let yaml = &after_open[..end_idx];
            for line in yaml.lines() {
                let lt = line.trim();
                for key in ["title:", "name:"] {
                    if lt
                        .as_bytes()
                        .get(..key.len())
                        .is_some_and(|head| head.eq_ignore_ascii_case(key.as_bytes()))
                    {
                        let val = lt[key.len()..]
                            .trim()
                            .trim_matches(|c: char| c == '"' || c == '\'')
                            .trim();
                        if !val.is_empty() {
                            return val.to_owned();
                        }
                    }
                }
            }
        }
    }
    // 2. First Markdown ATX heading `# ...`
    for line in markdown.lines() {
        let lt = line.trim();
        if lt.starts_with('#') {
            let heading = lt.trim_start_matches('#').trim();
            if !heading.is_empty() {
                return heading.to_owned();
            }
        }
    }
    // 3. Filename stem from `source_ref`
    let path_part = source_ref
        .rsplit_once(':')
        .map(|(_, p)| p)
        .unwrap_or(source_ref);
    if let Some(stem) = Path::new(path_part).file_stem().and_then(|s| s.to_str()) {
        let clean = stem.trim();
        if !clean.is_empty() && clean != "stdin" {
            return clean.to_owned();
        }
    }
    first_block
        .lines()
        .next()
        .unwrap_or(first_block)
        .trim_start_matches('#')
        .trim()
        .to_owned()
}

fn signing_pubkey_for_provenance(
    vault: &Vault,
    root_pubkey: &str,
    role: &str,
    label: &str,
) -> Result<String, String> {
    let clean_lbl = label.trim();
    match role {
        "bot" => {
            let actor_lbl = if clean_lbl.is_empty() {
                "import:model".to_owned()
            } else {
                clean_lbl.to_owned()
            };
            vault
                .ensure_derived_actor(AuthorRole::Bot, &actor_lbl)
                .map(|a| a.pubkey)
                .map_err(|e| e.to_string())
        }
        "human_accepted_ai" => {
            let actor_lbl = if clean_lbl.is_empty() {
                "import:coauthored".to_owned()
            } else {
                clean_lbl.to_owned()
            };
            vault
                .ensure_derived_actor(AuthorRole::HumanAcceptedAi, &actor_lbl)
                .map(|a| a.pubkey)
                .map_err(|e| e.to_string())
        }
        _ => Ok(root_pubkey.to_owned()),
    }
}

fn ingest_markdown_doc(
    vault: &Vault,
    source_ref: &str,
    markdown: &str,
    file_mtime_ms: Option<i64>,
    visibility: Visibility,
    provenance_override: Option<&(AuthorRole, String)>,
    report: &mut IngestReport,
) -> Result<(), String> {
    let blocks = split_markdown_blocks(markdown);
    if blocks.is_empty() {
        return Err(format!(
            "markdown document `{source_ref}` has no non-empty blocks"
        ));
    }
    let root = vault.root_actor().map_err(|e| e.to_string())?;
    let first_block = blocks[0].1.clone();
    let display_title = extract_markdown_display_title(markdown, source_ref, &first_block);
    let (authored_at, date_source) =
        extract_markdown_authored_at_ms(markdown, source_ref, file_mtime_ms)
            .unwrap_or((INGEST_BASE_EPOCH_MS, "default"));
    let essay_prov = match provenance_override {
        Some((role, lbl)) => QuoteProvenance {
            author_role: role.as_str().to_owned(),
            author_label: lbl.clone(),
            traced: false,
            provenance_source: "cli_override".to_owned(),
        },
        None => extract_markdown_provenance(markdown, source_ref),
    };
    let doc_author_pubkey = signing_pubkey_for_provenance(
        vault,
        &root.pubkey,
        &essay_prov.author_role,
        &essay_prov.author_label,
    )?;
    let doc_meta = json!({
        "source_ref": source_ref,
        "ingest_format": "markdown",
        "block_count": blocks.len(),
        "date_source": date_source,
        "provenance_role": essay_prov.author_role,
        "provenance_label": essay_prov.author_label,
        "provenance_source": essay_prov.provenance_source,
    })
    .to_string();
    let doc_node = NewNode {
        id: String::new(),
        kind: NodeKind::Block,
        author_pubkey: doc_author_pubkey.clone(),
        parent_id: None,
        span: None,
        content: first_block,
        visibility,
        publish_after: None,
        heads: vec![],
        meta_json: Some(doc_meta),
        created_at: authored_at,
    };
    let doc_local_meta = json!({
        "ui_state": "canon",
        "essay": true,
        "title": display_title,
        "authored_at": authored_at,
        "date_source": date_source,
        "provenance_role": essay_prov.author_role,
        "provenance_label": essay_prov.author_label,
        "provenance_source": essay_prov.provenance_source,
    })
    .to_string();

    let mut prepared_blocks = Vec::with_capacity(blocks.len());
    for (ordinal, (block_kind, text)) in blocks.into_iter().enumerate() {
        let (blk_role, blk_label, blk_src, blk_pubkey) =
            if let Some((ir, il)) = extract_inline_quote_attribution(&text) {
                let pk = signing_pubkey_for_provenance(vault, &root.pubkey, &ir, &il)?;
                (ir, il, "inline_attribution".to_owned(), pk)
            } else {
                (
                    essay_prov.author_role.clone(),
                    essay_prov.author_label.clone(),
                    essay_prov.provenance_source.clone(),
                    doc_author_pubkey.clone(),
                )
            };
        let blk_meta = json!({
            "source_ref": source_ref,
            "ordinal": ordinal,
            "markdown_kind": block_kind,
            "provenance_role": blk_role,
            "provenance_label": blk_label,
            "provenance_source": blk_src,
        })
        .to_string();
        let ts = authored_at + (ordinal as i64) + 1;
        let blk_node = NewNode {
            id: String::new(),
            kind: NodeKind::Block,
            author_pubkey: blk_pubkey,
            parent_id: None,
            span: None,
            content: text,
            visibility,
            publish_after: None,
            heads: vec![],
            meta_json: Some(blk_meta),
            created_at: ts,
        };
        prepared_blocks.push((blk_node, r#"{"ui_state":"canon"}"#.to_owned(), ts, ordinal));
    }

    let (doc_id, n_in, a_in, dup, m_auto, a_auto) = vault
        .ingest_markdown_document_atomic(doc_node, doc_local_meta, prepared_blocks)
        .map_err(|e| format!("failed to ingest markdown `{source_ref}`: {e}"))?;

    report.root_node_ids.push(doc_id);
    report.ingested_nodes += n_in;
    report.ingested_arrows += a_in;
    report.skipped_duplicates += dup;
    report.autowired_memes += m_auto;
    report.autowired_arrows += a_auto;

    Ok(())
}
