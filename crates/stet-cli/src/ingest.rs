//! `stet ingest` — deterministic, idempotent ingestion for harness turns, Markdown documents, and
//! raw text streams.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use stet_vault::v8::{
    now_ms, ArrowRole, ArrowStatus, ArrowType, AuthorRole, NewArrow, NewNode, NodeKind, Vault,
    Visibility,
};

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

fn deterministic_id(prefix: &str, domain: &str, key_parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update(b"\0");
    for part in key_parts {
        hasher.update(part.as_bytes());
        hasher.update(b"\0");
    }
    format!("{prefix}_{}", &hex::encode(hasher.finalize())[..24])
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

fn insert_node_idempotent(
    vault: &Vault,
    node: NewNode,
    report: &mut IngestReport,
) -> Result<bool, String> {
    if vault
        .node(&node.id)
        .map_err(|e| format!("vault read error: {e}"))?
        .is_some()
    {
        report.skipped_duplicates += 1;
        return Ok(false);
    }
    vault
        .insert_node(node)
        .map_err(|e| format!("failed to insert node: {e}"))?;
    report.ingested_nodes += 1;
    Ok(true)
}

fn insert_arrow_idempotent(
    vault: &Vault,
    arrow: NewArrow,
    report: &mut IngestReport,
) -> Result<bool, String> {
    if vault
        .arrow(&arrow.id)
        .map_err(|e| format!("vault read error: {e}"))?
        .is_some()
    {
        report.skipped_duplicates += 1;
        return Ok(false);
    }
    vault
        .insert_arrow(arrow)
        .map_err(|e| format!("failed to insert arrow: {e}"))?;
    report.ingested_arrows += 1;
    Ok(true)
}

pub fn execute_ingest(
    vault: &Vault,
    explicit_format: Option<IngestFormat>,
    explicit_source_ref: Option<&str>,
    visibility: Visibility,
    target: Option<&str>,
) -> Result<IngestReport, String> {
    // Directory target is always Markdown batch ingest.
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
                root_node_ids: Vec::new(),
            };
            for file in files {
                let text = fs::read_to_string(&file)
                    .map_err(|e| format!("failed to read {}: {e}", file.display()))?;
                let file_ref = format!("{source_ref}:{}", file.display());
                ingest_markdown_doc(vault, &file_ref, &text, visibility, &mut report)?;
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
        root_node_ids: Vec::new(),
    };

    match format {
        IngestFormat::Turns => {
            let turns = parse_turns(&content, &source_ref)?;
            let root = vault.root_actor().map_err(|e| e.to_string())?;
            let bot = vault
                .ensure_derived_actor(AuthorRole::Bot, "stet-ingest")
                .map_err(|e| e.to_string())?;
            let base_now = now_ms();
            let mut prev_tail_id: Option<String> = None;

            for (offset, turn) in turns.into_iter().enumerate() {
                let ts = base_now + (offset as i64) * 2;
                let idx_str = turn.turn_index.to_string();
                let mut current_prompt_id: Option<String> = None;

                if let Some(prompt_text) = turn.prompt {
                    let uid = deterministic_id(
                        "turn_u",
                        "stet.ingest.turn.user.v1",
                        &[&source_ref, &turn.session_id, &idx_str, &prompt_text],
                    );
                    let meta = json!({
                        "source_ref": source_ref,
                        "session_id": turn.session_id,
                        "turn_index": turn.turn_index,
                        "ui_state": "canon",
                    });
                    insert_node_idempotent(
                        vault,
                        NewNode {
                            id: uid.clone(),
                            kind: NodeKind::TurnUser,
                            author_pubkey: root.pubkey.clone(),
                            parent_id: prev_tail_id.clone(),
                            span: None,
                            content: prompt_text,
                            visibility,
                            publish_after: None,
                            heads: vec![],
                            meta_json: Some(meta.to_string()),
                            created_at: ts,
                        },
                        &mut report,
                    )?;
                    if report.root_node_ids.is_empty() {
                        report.root_node_ids.push(uid.clone());
                    }
                    if let Some(prev) = &prev_tail_id {
                        let next_edge_id =
                            deterministic_id("turn_e", "stet.ingest.turn.chain.v1", &[&uid, prev]);
                        insert_arrow_idempotent(
                            vault,
                            NewArrow {
                                id: next_edge_id,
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
                    let aid = deterministic_id(
                        "turn_a",
                        "stet.ingest.turn.assistant.v1",
                        &[&source_ref, &turn.session_id, &idx_str, &resp_text],
                    );
                    let meta = json!({
                        "source_ref": source_ref,
                        "session_id": turn.session_id,
                        "turn_index": turn.turn_index,
                        "ui_state": "canon",
                    });
                    insert_node_idempotent(
                        vault,
                        NewNode {
                            id: aid.clone(),
                            kind: NodeKind::TurnAssistant,
                            author_pubkey: bot.pubkey.clone(),
                            parent_id: current_prompt_id.clone().or_else(|| prev_tail_id.clone()),
                            span: None,
                            content: resp_text,
                            visibility,
                            publish_after: None,
                            heads: vec![],
                            meta_json: Some(meta.to_string()),
                            created_at: ts + 1,
                        },
                        &mut report,
                    )?;
                    if report.root_node_ids.is_empty() {
                        report.root_node_ids.push(aid.clone());
                    }
                    if let Some(reply_target) = current_prompt_id.or_else(|| prev_tail_id.clone()) {
                        let reply_edge_id = deterministic_id(
                            "turn_e",
                            "stet.ingest.turn.reply.v1",
                            &[&aid, &reply_target],
                        );
                        insert_arrow_idempotent(
                            vault,
                            NewArrow {
                                id: reply_edge_id,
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
            ingest_markdown_doc(vault, &source_ref, &content, visibility, &mut report)?;
        }
        IngestFormat::Text => {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                return Err("text input is empty".into());
            }
            let root = vault.root_actor().map_err(|e| e.to_string())?;
            let id = deterministic_id("txt", "stet.ingest.text.v1", &[&source_ref, trimmed]);
            let meta = json!({
                "source_ref": source_ref,
                "ui_state": "canon",
            });
            insert_node_idempotent(
                vault,
                NewNode {
                    id: id.clone(),
                    kind: NodeKind::Block,
                    author_pubkey: root.pubkey,
                    parent_id: None,
                    span: None,
                    content: trimmed.to_owned(),
                    visibility,
                    publish_after: None,
                    heads: vec![],
                    meta_json: Some(meta.to_string()),
                    created_at: now_ms(),
                },
                &mut report,
            )?;
            report.root_node_ids.push(id);
        }
    }

    Ok(report)
}

fn ingest_markdown_doc(
    vault: &Vault,
    source_ref: &str,
    markdown: &str,
    visibility: Visibility,
    report: &mut IngestReport,
) -> Result<(), String> {
    let blocks = split_markdown_blocks(markdown);
    if blocks.is_empty() {
        return Err(format!(
            "markdown document `{source_ref}` has no non-empty blocks"
        ));
    }
    let root = vault.root_actor().map_err(|e| e.to_string())?;
    let now = now_ms();
    let title = blocks[0].1.clone();
    let doc_id = deterministic_id(
        "doc",
        "stet.ingest.md.doc.v1",
        &[source_ref, markdown.trim()],
    );
    let doc_meta = json!({
        "source_ref": source_ref,
        "ingest_format": "markdown",
        "block_count": blocks.len(),
        "ui_state": "canon",
    });
    insert_node_idempotent(
        vault,
        NewNode {
            id: doc_id.clone(),
            kind: NodeKind::Block,
            author_pubkey: root.pubkey.clone(),
            parent_id: None,
            span: None,
            content: title,
            visibility,
            publish_after: None,
            heads: vec![],
            meta_json: Some(doc_meta.to_string()),
            created_at: now,
        },
        report,
    )?;
    report.root_node_ids.push(doc_id.clone());

    for (ordinal, (block_kind, text)) in blocks.into_iter().enumerate() {
        let ord_str = ordinal.to_string();
        let block_node_id = deterministic_id(
            "mblk",
            "stet.ingest.md.block.v1",
            &[&doc_id, &ord_str, block_kind, &text],
        );
        let blk_meta = json!({
            "source_ref": source_ref,
            "ordinal": ordinal,
            "markdown_kind": block_kind,
            "ui_state": "canon",
        });
        insert_node_idempotent(
            vault,
            NewNode {
                id: block_node_id.clone(),
                kind: NodeKind::Block,
                author_pubkey: root.pubkey.clone(),
                parent_id: Some(doc_id.clone()),
                span: None,
                content: text,
                visibility,
                publish_after: None,
                heads: vec![],
                meta_json: Some(blk_meta.to_string()),
                created_at: now + (ordinal as i64) + 1,
            },
            report,
        )?;
        let contains_id = deterministic_id(
            "medge",
            "stet.ingest.md.contains.v1",
            &[&doc_id, &block_node_id],
        );
        insert_arrow_idempotent(
            vault,
            NewArrow {
                id: contains_id,
                source_id: doc_id.clone(),
                target_id: block_node_id,
                role: ArrowRole::Structural,
                arrow_type: ArrowType::Contains,
                author_pubkey: root.pubkey.clone(),
                status: ArrowStatus::Canon,
                rationale: Some(format!("markdown block #{ordinal}")),
                meta_json: None,
                valid_from: now + (ordinal as i64) + 1,
                valid_until: None,
                created_at: now + (ordinal as i64) + 1,
            },
            report,
        )?;
    }

    Ok(())
}
