//! `stet ingest` — deterministic, idempotent RFC 8785 JCS content-addressed ingestion for harness
//! turns, Markdown documents, and raw text streams.

mod markdown;
mod sources;
#[cfg(test)]
mod tests;
mod turns;

use std::collections::{BTreeSet, HashMap};
use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use serde_json::json;
use stet_vault::v8::posture::{derived_bot_label, normalize_model_id};
use stet_vault::v8::{AuthorRole, NewNode, NodeKind, Vault, Visibility};

use markdown::{collect_markdown_files, ingest_markdown_doc, record_node, split_markdown_blocks};
use sources::{
    collect_antigravity_transcripts, collect_antigravity_voice_chats,
    parse_antigravity_voice_chat_file, read_hermes_turns_readonly,
};
use turns::{parse_turns, parse_turns_with_options, prepare_normalized_turns_with_models};

/// Fixed deterministic epoch for idempotent content-addressed ingestion when input carries no
/// explicit timestamp (`2026-12-22T00:00:00Z`).
pub(super) const INGEST_BASE_EPOCH_MS: i64 = 1_766_361_600_000;
/// Default minimum character length when `--prompts-only` captures prompts (`0` = lossless recall;
/// short/ack turns are tagged `local_meta_json.prompt_signal = "micro"` and filtered at read/taste/
/// embed time instead of dropped at capture time). Pass `--min-chars <N>` to opt into a floor.
pub(super) const DEFAULT_PROMPTS_ONLY_MIN_CHARS: usize = 0;
/// Upper character bound for `--prompts-only` to skip accidental giant log/JSON pastes.
pub(super) const MAX_PROMPT_QUOTE_CHARS: usize = 16_000;
/// Maximum character budget for selectively captured assistant proposals paired with a
/// stance-bearing micro decision turn or dialogue context under `--prompts-only`.
pub(super) const SELECTIVE_ASSISTANT_PROPOSAL_MAX_CHARS: usize = 6_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IngestFormat {
    Turns,
    Markdown,
    Mermaid,
    Text,
}

impl IngestFormat {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "turns" | "turn" | "jsonl" | "ndjson" => Some(IngestFormat::Turns),
            "markdown" | "md" => Some(IngestFormat::Markdown),
            "mermaid" | "credo" => Some(IngestFormat::Mermaid),
            "text" | "txt" | "plain" => Some(IngestFormat::Text),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            IngestFormat::Turns => "turns",
            IngestFormat::Markdown => "markdown",
            IngestFormat::Mermaid => "mermaid",
            IngestFormat::Text => "text",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptBackfillSource {
    Hermes,
    Antigravity,
}

impl PromptBackfillSource {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "hermes" => Some(Self::Hermes),
            "antigravity" | "agy" => Some(Self::Antigravity),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct IngestOptions {
    pub prompts_only: bool,
    pub min_chars: Option<usize>,
    pub hook_mode: bool,
    pub source_kind: Option<PromptBackfillSource>,
    pub provenance_override: Option<(AuthorRole, String)>,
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
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub filtered_noise: usize,
    pub root_node_ids: Vec<String>,
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

pub(super) struct NormalizedTurn {
    pub(super) session_id: String,
    pub(super) turn_index: usize,
    pub(super) prompt: Option<String>,
    pub(super) response: Option<String>,
    pub(super) timestamp_ms: Option<i64>,
    pub(super) response_timestamp_ms: Option<i64>,
    pub(super) host: Option<String>,
    pub(super) modality: Option<String>,
    pub(super) model: Option<String>,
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
            && parse_turns(trimmed, "probe", false).is_ok()
        {
            return IngestFormat::Turns;
        }
    }
    IngestFormat::Text
}

fn ingest_normalized_turns_batch(
    vault: &Vault,
    turns: Vec<NormalizedTurn>,
    source_ref: &str,
    visibility: Visibility,
    options: &IngestOptions,
    report: &mut IngestReport,
) -> Result<(), String> {
    let root = vault.root_actor().map_err(|e| e.to_string())?;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-ingest")
        .map_err(|e| e.to_string())?;
    let mut model_bots: HashMap<String, (String, String)> = HashMap::new();
    for turn in &turns {
        let Some(raw_model) = turn.model.as_deref() else {
            continue;
        };
        let Ok(norm) = normalize_model_id(raw_model) else {
            continue;
        };
        if norm == "default" || model_bots.contains_key(&norm) {
            continue;
        }
        let label = derived_bot_label("stet-ingest", Some(&norm)).map_err(|e| e.to_string())?;
        let actor = vault
            .ensure_derived_actor(AuthorRole::Bot, &label)
            .map_err(|e| e.to_string())?;
        model_bots.insert(norm, (actor.pubkey, label));
    }
    let author_label = options
        .provenance_override
        .as_ref()
        .map(|(_, l)| l.clone())
        .or_else(|| {
            env::var("STET_AUTHOR_NAME")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| vault.default_ingest_author_label().ok().flatten())
        .unwrap_or_else(|| "Human".to_owned());

    let fallback_host = env::var("STET_WRAP_HOST")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let trimmed = source_ref.trim();
            if trimmed.is_empty() || trimmed == "stdin" || trimmed.contains('/') {
                None
            } else {
                Some(trimmed.to_owned())
            }
        });
    let (prepared, filtered_noise) = prepare_normalized_turns_with_models(
        turns,
        source_ref,
        visibility,
        options,
        &root.pubkey,
        &bot.pubkey,
        &model_bots,
        &author_label,
        fallback_host.as_deref(),
    );
    report.filtered_noise += filtered_noise;

    if prepared.is_empty() {
        return Ok(());
    }
    let (roots, n_in, a_in, dup, m_auto, a_auto) = vault
        .ingest_turns_batch_atomic(prepared)
        .map_err(|e| format!("failed to ingest turns batch: {e}"))?;
    if report.root_node_ids.is_empty() {
        report.root_node_ids.extend(roots);
    }
    report.ingested_nodes += n_in;
    report.ingested_arrows += a_in;
    report.skipped_duplicates += dup;
    report.autowired_memes += m_auto;
    report.autowired_arrows += a_auto;
    Ok(())
}

/// Pre-parsed turns produced by [`preflight_hook_turns_from_stdin`] before opening SQLCipher.
pub struct PreparsedHookTurns {
    source_ref: String,
    turns: Vec<NormalizedTurn>,
}

/// Result of hook stdin preflight, including the host-specific allow acknowledgement JSON
/// (`{"continue":true}` for Cursor `beforeSubmitPrompt`; `{}` for Antigravity/Hermes/Codex/Claude).
pub struct HookPreflightResult {
    pub preparsed: Option<PreparsedHookTurns>,
    pub ack_json: &'static str,
}

fn hook_ack_json_for_payload(raw: &str) -> &'static str {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw.trim()) {
        if val
            .get("hook_event_name")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|ev| {
                matches!(
                    ev.trim().to_ascii_lowercase().as_str(),
                    "beforesubmitprompt" | "before_submit_prompt"
                )
            })
        {
            return r#"{"continue":true}"#;
        }
    }
    "{}"
}

/// Fast-path preflight for `stet ingest --hook` reading turns from stdin.
///
/// Parses the hook payload *before* unlocking SQLCipher so follow-up Antigravity `PreInvocation`
/// calls (`invocationNum > 0`), empty payloads, or non-capturable system events exit in <1 ms
/// with the host's allow ack and zero database/keychain I/O.
pub fn preflight_hook_turns_from_stdin(
    explicit_source_ref: Option<&str>,
) -> Result<HookPreflightResult, String> {
    let (inferred_source, content) = read_input_text(Some("-"))?;
    let ack_json = hook_ack_json_for_payload(&content);
    let source_ref = explicit_source_ref
        .unwrap_or(inferred_source.as_str())
        .to_owned();
    let turns = parse_turns(&content, &source_ref, true)?;
    let preparsed = if turns.is_empty() {
        None
    } else {
        Some(PreparsedHookTurns { source_ref, turns })
    };
    Ok(HookPreflightResult {
        preparsed,
        ack_json,
    })
}

/// Ingest turns already parsed by [`preflight_hook_turns_from_stdin`] without re-reading stdin.
pub fn execute_ingest_preparsed_turns(
    vault: &Vault,
    preparsed: PreparsedHookTurns,
    visibility: Visibility,
    options: IngestOptions,
) -> Result<IngestReport, String> {
    let mut report = IngestReport {
        format: IngestFormat::Turns.as_str().to_owned(),
        source_ref: preparsed.source_ref.clone(),
        visibility: visibility.as_str().to_owned(),
        ingested_nodes: 0,
        ingested_arrows: 0,
        skipped_duplicates: 0,
        autowired_memes: 0,
        autowired_arrows: 0,
        filtered_noise: 0,
        root_node_ids: Vec::new(),
    };
    ingest_normalized_turns_batch(
        vault,
        preparsed.turns,
        &preparsed.source_ref,
        visibility,
        &options,
        &mut report,
    )?;
    Ok(report)
}

pub fn execute_ingest(
    vault: &Vault,
    explicit_format: Option<IngestFormat>,
    explicit_source_ref: Option<&str>,
    visibility: Visibility,
    target: Option<&str>,
    options: IngestOptions,
) -> Result<IngestReport, String> {
    // 1. Direct prompt backfill from Hermes SQLite or Antigravity transcripts.
    if let Some(source_kind) = options.source_kind {
        let home = PathBuf::from(env::var("HOME").unwrap_or_else(|_| ".".into()));
        let mut opts = options.clone();
        opts.prompts_only = true;
        match source_kind {
            PromptBackfillSource::Hermes => {
                let db_path = target
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".hermes").join("state.db"));
                let turns = read_hermes_turns_readonly(&db_path)?;
                let source_ref = explicit_source_ref
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("hermes:{}", db_path.display()));
                let mut report = IngestReport {
                    format: IngestFormat::Turns.as_str().to_owned(),
                    source_ref: source_ref.clone(),
                    visibility: visibility.as_str().to_owned(),
                    ingested_nodes: 0,
                    ingested_arrows: 0,
                    skipped_duplicates: 0,
                    autowired_memes: 0,
                    autowired_arrows: 0,
                    filtered_noise: 0,
                    root_node_ids: Vec::new(),
                };
                ingest_normalized_turns_batch(
                    vault,
                    turns,
                    &source_ref,
                    visibility,
                    &opts,
                    &mut report,
                )?;
                return Ok(report);
            }
            PromptBackfillSource::Antigravity => {
                let brain_dir = target
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".gemini").join("antigravity").join("brain"));
                let mut voice_files = Vec::new();
                collect_antigravity_voice_chats(&brain_dir, &mut voice_files);
                let mut transcripts = Vec::new();
                if !brain_dir.is_file() || voice_files.is_empty() {
                    collect_antigravity_transcripts(&brain_dir, &mut transcripts);
                }
                if transcripts.is_empty() && voice_files.is_empty() {
                    return Err(format!(
                        "no Antigravity transcript.jsonl or voice_chats/*.json files found under {}",
                        brain_dir.display()
                    ));
                }
                let source_ref = explicit_source_ref
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("antigravity:{}", brain_dir.display()));
                let mut report = IngestReport {
                    format: IngestFormat::Turns.as_str().to_owned(),
                    source_ref: source_ref.clone(),
                    visibility: visibility.as_str().to_owned(),
                    ingested_nodes: 0,
                    ingested_arrows: 0,
                    skipped_duplicates: 0,
                    autowired_memes: 0,
                    autowired_arrows: 0,
                    filtered_noise: 0,
                    root_node_ids: Vec::new(),
                };
                let voice_conv_ids: BTreeSet<String> =
                    voice_files.iter().map(|(cid, _)| cid.clone()).collect();
                let mut all_turns = Vec::new();
                for (conv_id, path) in transcripts {
                    let Ok(raw) = fs::read_to_string(&path) else {
                        continue;
                    };
                    // Prefer structured `voice_chats/<conv_id>.json` when present to avoid
                    // duplicating the same spoken lines from `<voice_call_context>`.
                    let include_inline_voice = !voice_conv_ids.contains(&conv_id);
                    if let Ok(mut parsed) =
                        parse_turns_with_options(&raw, &conv_id, true, include_inline_voice)
                    {
                        all_turns.append(&mut parsed);
                    }
                }
                for (conv_id, path) in voice_files {
                    let Ok(raw) = fs::read_to_string(&path) else {
                        continue;
                    };
                    if let Some(mut parsed) = parse_antigravity_voice_chat_file(&raw, &conv_id) {
                        all_turns.append(&mut parsed);
                    }
                }
                ingest_normalized_turns_batch(
                    vault,
                    all_turns,
                    &source_ref,
                    visibility,
                    &opts,
                    &mut report,
                )?;
                return Ok(report);
            }
        }
    }

    if let Some(t) = target {
        if t != "-" && Path::new(t).is_dir() {
            if let Some(fmt) = explicit_format {
                if fmt != IngestFormat::Markdown && fmt != IngestFormat::Mermaid {
                    return Err(
                        "directory ingestion is only supported with `--format markdown` or `mermaid`"
                            .into(),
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
                filtered_noise: 0,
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
                    options.provenance_override.as_ref(),
                    explicit_format == Some(IngestFormat::Mermaid),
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
        filtered_noise: 0,
        root_node_ids: Vec::new(),
    };

    match format {
        IngestFormat::Turns => {
            let turns = parse_turns(&content, &source_ref, options.hook_mode)?;
            ingest_normalized_turns_batch(
                vault,
                turns,
                &source_ref,
                visibility,
                &options,
                &mut report,
            )?;
        }
        IngestFormat::Markdown | IngestFormat::Mermaid => {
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
                options.provenance_override.as_ref(),
                format == IngestFormat::Mermaid,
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
