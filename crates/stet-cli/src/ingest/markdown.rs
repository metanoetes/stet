//! Markdown, Mermaid Credo, and provenance-aware document ingestion.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use stet_vault::v8::{
    extract_inline_quote_attribution, extract_markdown_authored_at_ms, extract_markdown_provenance,
    extract_mermaid_flowchart_block, is_credo_frontmatter, parse_mermaid_credo, AuthorRole,
    NewNode, NodeKind, QuoteProvenance, Vault, Visibility,
};

use super::{IngestFormat, IngestReport, INGEST_BASE_EPOCH_MS};

pub(super) fn collect_markdown_files(path: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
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

pub(super) fn split_markdown_blocks(markdown: &str) -> Vec<(&'static str, String)> {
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

pub(super) fn record_node(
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
        "human" => Ok(root_pubkey.to_owned()),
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
        "external" => {
            let actor_lbl = if clean_lbl.is_empty() {
                "external:citation".to_owned()
            } else {
                format!("external:{clean_lbl}")
            };
            vault
                .ensure_derived_actor(AuthorRole::ProxySim, &actor_lbl)
                .map(|a| a.pubkey)
                .map_err(|e| e.to_string())
        }
        // Covers `"unverified"` and any unknown provenance role: never sign unlabelled,
        // unverified, or unknown-role imports with the human `root_pubkey`. Route them through a
        // derived `proxy_sim` actor (`import:unverified`) so Taste Profile and `live_canon` remain
        // strictly clean of unverified or model-drafted prose.
        _ => vault
            .ensure_derived_actor(AuthorRole::ProxySim, "import:unverified")
            .map(|a| a.pubkey)
            .map_err(|e| e.to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn ingest_markdown_doc(
    vault: &Vault,
    source_ref: &str,
    markdown: &str,
    file_mtime_ms: Option<i64>,
    visibility: Visibility,
    provenance_override: Option<&(AuthorRole, String)>,
    force_mermaid: bool,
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

    // Deterministic Mermaid Credo DAG compilation (zero LLM call, zero truncation).
    let mermaid_block = extract_mermaid_flowchart_block(markdown);
    let should_compile_mermaid = force_mermaid
        || (mermaid_block.is_some()
            && (is_credo_frontmatter(markdown)
                || mermaid_block
                    .as_deref()
                    .is_some_and(|mb| mb.len() * 2 >= markdown.len().saturating_sub(400))));
    if should_compile_mermaid {
        if let Some(parsed) = parse_mermaid_credo(markdown) {
            if force_mermaid || is_credo_frontmatter(markdown) || parsed.nodes.len() >= 5 {
                let out = vault
                    .ingest_mermaid_credo_atomic(
                        source_ref.to_owned(),
                        display_title,
                        markdown.to_owned(),
                        authored_at,
                        date_source.to_owned(),
                        visibility,
                        doc_author_pubkey,
                        essay_prov,
                        parsed,
                    )
                    .map_err(|e| format!("failed to ingest mermaid credo `{source_ref}`: {e}"))?;
                report.format = IngestFormat::Mermaid.as_str().to_owned();
                report.root_node_ids.push(out.doc_id);
                report.ingested_nodes += out.ingested_nodes;
                report.ingested_arrows += out.ingested_arrows;
                report.skipped_duplicates += out.skipped_duplicates;
                report.autowired_memes += out.minted_memes + out.reused_memes;
                report.autowired_arrows += out.entailment_arrows;
                return Ok(());
            }
        } else if force_mermaid {
            return Err(format!(
                "failed to parse Mermaid flowchart DAG from `{source_ref}`"
            ));
        }
    }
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
