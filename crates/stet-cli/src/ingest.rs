//! `stet ingest` — deterministic, idempotent RFC 8785 JCS content-addressed ingestion for harness
//! turns, Markdown documents, and raw text streams.

use std::collections::{BTreeSet, HashMap};
use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use stet_vault::v8::credo_prompts::is_ops_polling_prompt;
use stet_vault::v8::{
    classify_micro_turn_stance, compact_assistant_proposal_excerpt,
    extract_inline_quote_attribution, extract_markdown_authored_at_ms, extract_markdown_provenance,
    extract_mermaid_flowchart_block, is_credo_frontmatter, is_micro_prompt_text,
    is_substantive_assistant_proposal, now_ms, parse_mermaid_credo, prompt_signal_class,
    read_hermes_user_prompts_readonly, AuthorRole, NewNode, NodeKind, PreparedTurnNode,
    QuoteProvenance, Vault, Visibility,
};

/// Fixed deterministic epoch for idempotent content-addressed ingestion when input carries no
/// explicit timestamp (`2026-12-22T00:00:00Z`).
const INGEST_BASE_EPOCH_MS: i64 = 1_766_361_600_000;
/// Default minimum character length when `--prompts-only` captures prompts (`0` = lossless recall;
/// short/ack turns are tagged `local_meta_json.prompt_signal = "micro"` and filtered at read/taste/
/// embed time instead of dropped at capture time). Pass `--min-chars <N>` to opt into a floor.
const DEFAULT_PROMPTS_ONLY_MIN_CHARS: usize = 0;
/// Upper character bound for `--prompts-only` to skip accidental giant log/JSON pastes.
const MAX_PROMPT_QUOTE_CHARS: usize = 16_000;
/// Maximum character budget for selectively captured assistant proposals paired with a
/// stance-bearing micro decision turn (`"yes"`, `"drop it"`, `"go with your rec"`, etc.).
const SELECTIVE_ASSISTANT_PROPOSAL_MAX_CHARS: usize = 2_400;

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
    #[serde(default)]
    timestamp: Option<Value>,
    #[serde(default)]
    created_at: Option<Value>,
    #[serde(default)]
    response_timestamp: Option<Value>,
    #[serde(default)]
    response_timestamp_ms: Option<Value>,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    modality: Option<String>,
    // Native Antigravity PreInvocation / Stop hook fields (camelCase protojson)
    #[serde(default, rename = "conversationId")]
    conversation_id: Option<String>,
    #[serde(default, rename = "lastUserInput")]
    last_user_input: Option<String>,
    #[serde(default, rename = "invocationNum")]
    invocation_num: Option<u64>,
    #[serde(default, rename = "hookEventName")]
    hook_event_name_camel: Option<String>,
    // Native Hermes shell hook fields (`pre_llm_call` / `post_llm_call`)
    #[serde(default)]
    hook_event_name: Option<String>,
    #[serde(default)]
    extra: Option<Value>,
    // Antigravity transcript.jsonl entry fields
    #[serde(default, rename = "type")]
    entry_type: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    step_index: Option<usize>,
}

struct NormalizedTurn {
    session_id: String,
    turn_index: usize,
    prompt: Option<String>,
    response: Option<String>,
    timestamp_ms: Option<i64>,
    response_timestamp_ms: Option<i64>,
    host: Option<String>,
    modality: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AntigravityVoiceChatFile {
    chats: Vec<AntigravityVoiceChat>,
}

#[derive(Debug, Deserialize)]
struct AntigravityVoiceChat {
    #[serde(default, rename = "startedAt")]
    started_at: Option<Value>,
    #[serde(default)]
    lines: Vec<AntigravityVoiceLine>,
}

#[derive(Debug, Deserialize)]
struct AntigravityVoiceLine {
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    time: Option<Value>,
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m64 = m as u64;
    let d64 = d as u64;
    let doy = (153 * (if m64 > 2 { m64 - 3 } else { m64 + 9 }) + 2) / 5 + d64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn parse_iso8601_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 10 || !s.is_ascii() {
        return None;
    }
    let b = s.as_bytes();
    if b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut secs = days_from_civil(year, month, day) * 86_400;
    if s.len() >= 19 && (b[10] == b'T' || b[10] == b' ') {
        let hour: i64 = s.get(11..13)?.parse().ok()?;
        let min: i64 = s.get(14..16)?.parse().ok()?;
        let sec: i64 = s.get(17..19)?.parse().ok()?;
        secs += hour * 3600 + min * 60 + sec;
        // Parse optional timezone offset like `-08:00` or `+05:30`
        let tail = s.get(19..)?;
        if let Some(pos) = tail.find(['+', '-']) {
            let tz = tail.get(pos..)?;
            if tz.len() >= 6 && tz.as_bytes().get(3) == Some(&b':') {
                let sign = if tz.starts_with('-') { -1 } else { 1 };
                if let (Some(th_s), Some(tm_s)) = (tz.get(1..3), tz.get(4..6)) {
                    if let (Ok(th), Ok(tm)) = (th_s.parse::<i64>(), tm_s.parse::<i64>()) {
                        secs -= sign * (th * 3600 + tm * 60);
                    }
                }
            }
        }
    }
    Some((secs * 1000).max(0))
}

fn parse_flexible_timestamp_ms(val: Option<&Value>) -> Option<i64> {
    let v = val?;
    if let Some(i) = v.as_i64() {
        return Some(if i < 100_000_000_000 {
            i.saturating_mul(1000)
        } else {
            i
        });
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f >= 0.0 {
            let ms = if f < 100_000_000_000.0 {
                (f * 1000.0).round() as i64
            } else {
                f.round() as i64
            };
            return Some(ms);
        }
    }
    if let Some(s) = v.as_str() {
        if let Ok(i) = s.trim().parse::<i64>() {
            return Some(if i < 100_000_000_000 {
                i.saturating_mul(1000)
            } else {
                i
            });
        }
        return parse_iso8601_ms(s);
    }
    None
}

fn extract_antigravity_user_request(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("<SYSTEM_MESSAGE>") {
        return None;
    }
    if let Some(start) = trimmed.find("<USER_REQUEST>") {
        let after = &trimmed[start + "<USER_REQUEST>".len()..];
        let body = match after.find("</USER_REQUEST>") {
            Some(end) => &after[..end],
            None => after,
        };
        let clean = body.trim();
        if clean.is_empty() {
            return None;
        }
        return Some(clean.to_owned());
    }
    if trimmed.starts_with("<CONTEXT_SUMMARY>") {
        return None;
    }
    Some(trimmed.to_owned())
}

fn parse_voice_role(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "role_user" | "user" | "human" => Some(true),
        "role_voice" | "talker" | "voice" | "assistant" | "model" | "role_model" | "bot" => {
            Some(false)
        }
        _ => None,
    }
}

fn unquote_voice_utterance(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        if let Ok(unquoted) = serde_json::from_str::<String>(trimmed) {
            let clean = unquoted.trim();
            return if clean.is_empty() {
                None
            } else {
                Some(clean.to_owned())
            };
        }
        let inner = trimmed[1..trimmed.len() - 1].trim();
        return if inner.is_empty() {
            None
        } else {
            Some(inner.to_owned())
        };
    }
    Some(trimmed.to_owned())
}

fn pair_voice_utterances(
    session_id: &str,
    host: &str,
    lines: &[(bool, String, Option<i64>)],
    start_idx: usize,
) -> Vec<NormalizedTurn> {
    let mut out = Vec::new();
    let mut pending_user: Option<(String, Option<i64>)> = None;
    let mut idx = start_idx;

    for (is_user, text, ts_ms) in lines {
        if *is_user {
            if let Some((prev_prompt, prev_ts)) = pending_user.take() {
                out.push(NormalizedTurn {
                    session_id: session_id.to_owned(),
                    turn_index: idx,
                    prompt: Some(prev_prompt),
                    response: None,
                    timestamp_ms: prev_ts,
                    response_timestamp_ms: None,
                    host: Some(host.to_owned()),
                    modality: Some("voice".to_owned()),
                });
                idx += 1;
            }
            pending_user = Some((text.clone(), *ts_ms));
        } else if let Some((prev_prompt, prev_ts)) = pending_user.take() {
            out.push(NormalizedTurn {
                session_id: session_id.to_owned(),
                turn_index: idx,
                prompt: Some(prev_prompt),
                response: Some(text.clone()),
                timestamp_ms: prev_ts.or(*ts_ms),
                response_timestamp_ms: *ts_ms,
                host: Some(host.to_owned()),
                modality: Some("voice".to_owned()),
            });
            idx += 1;
        } else {
            out.push(NormalizedTurn {
                session_id: session_id.to_owned(),
                turn_index: idx,
                prompt: None,
                response: Some(text.clone()),
                timestamp_ms: *ts_ms,
                response_timestamp_ms: *ts_ms,
                host: Some(host.to_owned()),
                modality: Some("voice".to_owned()),
            });
            idx += 1;
        }
    }

    if let Some((prev_prompt, prev_ts)) = pending_user.take() {
        out.push(NormalizedTurn {
            session_id: session_id.to_owned(),
            turn_index: idx,
            prompt: Some(prev_prompt),
            response: None,
            timestamp_ms: prev_ts,
            response_timestamp_ms: None,
            host: Some(host.to_owned()),
            modality: Some("voice".to_owned()),
        });
    }

    out
}

fn parse_antigravity_voice_chat_file(raw: &str, session_id: &str) -> Option<Vec<NormalizedTurn>> {
    let parsed: AntigravityVoiceChatFile = serde_json::from_str(raw.trim()).ok()?;
    let mut utterances = Vec::new();
    for chat in &parsed.chats {
        let fallback_ts = parse_flexible_timestamp_ms(chat.started_at.as_ref());
        for line in &chat.lines {
            let Some(is_user) = line.role.as_deref().and_then(parse_voice_role) else {
                continue;
            };
            let Some(text) = line
                .text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let ts_ms = parse_flexible_timestamp_ms(line.time.as_ref()).or(fallback_ts);
            utterances.push((is_user, text.to_owned(), ts_ms));
        }
    }
    Some(pair_voice_utterances(
        session_id,
        "antigravity",
        &utterances,
        0,
    ))
}

/// Strictly extract `<voice_call_context>` spoken lines from a real Antigravity system delivery
/// (`sender=system ... content=<voice_call_context>` on the first `[Message]` header line, or a
/// raw `<voice_call_context>` payload). Background-task notifications or echoed tool logs that
/// quote `<voice_call_context>` fail closed and return empty.
fn extract_antigravity_voice_call_context(raw: &str) -> Vec<(bool, String, Option<i64>)> {
    let trimmed = raw.trim();
    let body_start = if trimmed.starts_with("<voice_call_context>") {
        Some(0usize)
    } else {
        let mut found = None;
        for line in trimmed.lines() {
            let lt = line.trim();
            if lt.starts_with("[Message]") {
                if lt.split_whitespace().any(|tok| tok == "sender=system")
                    && lt.contains("content=<voice_call_context>")
                {
                    found = trimmed.find("<voice_call_context>");
                }
                // Inspect only the first `[Message]` envelope header so echoed task logs never match.
                break;
            }
        }
        found
    };
    let Some(start_pos) = body_start else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut cursor = &trimmed[start_pos..];
    while let Some(open) = cursor.find("<voice_call_context>") {
        let after = &cursor[open + "<voice_call_context>".len()..];
        let (block, rest) = match after.find("</voice_call_context>") {
            Some(end) => (&after[..end], &after[end + "</voice_call_context>".len()..]),
            None => (after, ""),
        };
        for line in block.lines() {
            let lt = line.trim();
            if !lt.starts_with('[') {
                continue;
            }
            let Some(close_bracket) = lt.find(']') else {
                continue;
            };
            let ts_ms = parse_iso8601_ms(&lt[1..close_bracket]);
            let after_bracket = lt[close_bracket + 1..].trim_start();
            let Some((speaker, utterance_raw)) = after_bracket.split_once(':') else {
                continue;
            };
            let Some(is_user) = parse_voice_role(speaker) else {
                continue;
            };
            if let Some(utterance) = unquote_voice_utterance(utterance_raw) {
                out.push((is_user, utterance, ts_ms));
            }
        }
        cursor = rest;
    }
    out
}

fn is_substantive_prompt(text: &str, min_chars: usize) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let char_count = trimmed.chars().count();
    if char_count > MAX_PROMPT_QUOTE_CHARS {
        return false;
    }
    if trimmed.starts_with("<SYSTEM_MESSAGE>") || trimmed.starts_with("<CONTEXT_SUMMARY>") {
        return false;
    }
    if min_chars == 0 {
        return true;
    }
    if char_count < min_chars {
        return false;
    }
    !is_micro_prompt_text(trimmed)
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
            && parse_turns(trimmed, "probe", false).is_ok()
        {
            return IngestFormat::Turns;
        }
    }
    IngestFormat::Text
}

struct PendingRolePrompt {
    session_id: String,
    prompt: String,
    timestamp_ms: Option<i64>,
    host: Option<String>,
    modality: Option<String>,
}

fn parse_turns(
    raw: &str,
    default_session: &str,
    allow_empty_hook: bool,
) -> Result<Vec<NormalizedTurn>, String> {
    parse_turns_with_options(raw, default_session, allow_empty_hook, true)
}

fn parse_turns_with_options(
    raw: &str,
    default_session: &str,
    allow_empty_hook: bool,
    include_voice_call_context: bool,
) -> Result<Vec<NormalizedTurn>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        if allow_empty_hook {
            return Ok(Vec::new());
        }
        return Err("turns input is empty".into());
    }

    if trimmed.starts_with('{') {
        if let Some(voice_turns) = parse_antigravity_voice_chat_file(trimmed, default_session) {
            if voice_turns.is_empty() && !allow_empty_hook {
                return Err("no non-empty turns found to ingest".into());
            }
            return Ok(voice_turns);
        }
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
    let mut pending_role_prompt: Option<PendingRolePrompt> = None;
    let mut auto_idx = 0usize;

    for rec in records {
        let ts_ms = parse_flexible_timestamp_ms(rec.timestamp.as_ref())
            .or_else(|| parse_flexible_timestamp_ms(rec.created_at.as_ref()));
        let resp_ts_ms = parse_flexible_timestamp_ms(rec.response_timestamp_ms.as_ref())
            .or_else(|| parse_flexible_timestamp_ms(rec.response_timestamp.as_ref()));
        let norm_modality = rec
            .modality
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());

        // 1. Native Antigravity PreInvocation / Stop hook JSON payload
        if rec.hook_event_name_camel.is_some() || rec.last_user_input.is_some() {
            // Only capture once per user prompt (`invocationNum == 0` when present).
            if rec.invocation_num.is_some_and(|n| n > 0) {
                continue;
            }
            let sess = rec
                .conversation_id
                .as_deref()
                .or(rec.session_id.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default_session)
                .to_owned();
            if let Some(prompt) = rec
                .last_user_input
                .as_deref()
                .and_then(extract_antigravity_user_request)
            {
                let idx = rec.turn_index.unwrap_or(auto_idx);
                auto_idx = idx + 1;
                out.push(NormalizedTurn {
                    session_id: sess,
                    turn_index: idx,
                    prompt: Some(prompt),
                    response: None,
                    timestamp_ms: Some(ts_ms.unwrap_or_else(now_ms)),
                    response_timestamp_ms: None,
                    host: Some("antigravity".to_owned()),
                    modality: norm_modality,
                });
            }
            continue;
        }

        // 2. Native Hermes shell hook JSON payload (`pre_llm_call` / `post_llm_call`)
        if rec.hook_event_name.is_some() {
            let sess = rec
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default_session)
                .to_owned();
            let user_msg = rec
                .extra
                .as_ref()
                .and_then(|e| e.get("user_message").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let assistant_resp = rec
                .extra
                .as_ref()
                .and_then(|e| e.get("assistant_response").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if user_msg.is_some() || assistant_resp.is_some() {
                let idx = rec.turn_index.unwrap_or(auto_idx);
                auto_idx = idx + 1;
                let effective_resp_ts = if assistant_resp.is_some() {
                    resp_ts_ms
                } else {
                    None
                };
                out.push(NormalizedTurn {
                    session_id: sess,
                    turn_index: idx,
                    prompt: user_msg,
                    response: assistant_resp,
                    timestamp_ms: Some(ts_ms.unwrap_or_else(now_ms)),
                    response_timestamp_ms: effective_resp_ts,
                    host: Some("hermes".to_owned()),
                    modality: norm_modality,
                });
            }
            continue;
        }

        // 3. Antigravity transcript.jsonl entry (`USER_INPUT` + `PLANNER_RESPONSE` + `<voice_call_context>` `SYSTEM_MESSAGE`)
        if let Some(ref etype) = rec.entry_type {
            if etype == "USER_INPUT"
                && rec
                    .source
                    .as_deref()
                    .is_none_or(|s| s == "USER_EXPLICIT" || s == "USER")
            {
                if let Some(prompt) = rec
                    .content
                    .as_deref()
                    .and_then(extract_antigravity_user_request)
                {
                    let idx = rec.step_index.or(rec.turn_index).unwrap_or(auto_idx);
                    auto_idx = idx + 1;
                    out.push(NormalizedTurn {
                        session_id: default_session.to_owned(),
                        turn_index: idx,
                        prompt: Some(prompt),
                        response: None,
                        timestamp_ms: ts_ms,
                        response_timestamp_ms: None,
                        host: Some("antigravity".to_owned()),
                        modality: norm_modality,
                    });
                }
            } else if etype == "PLANNER_RESPONSE"
                && rec
                    .source
                    .as_deref()
                    .is_none_or(|s| s == "MODEL" || s == "ASSISTANT" || s == "BOT")
            {
                if let Some(reply) = rec
                    .content
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| {
                        !s.is_empty()
                            && !s.starts_with("<SYSTEM_MESSAGE>")
                            && !s.starts_with("<CONTEXT_SUMMARY>")
                    })
                    .map(ToOwned::to_owned)
                {
                    if let Some(last) = out
                        .last_mut()
                        .filter(|t| t.session_id == default_session && t.modality == norm_modality)
                    {
                        // Attach/overwrite with the latest assistant reply and its timestamp while
                        // leaving `turn_index` and `timestamp_ms` untouched for JCS parity.
                        last.response = Some(reply);
                        last.response_timestamp_ms = ts_ms;
                    } else {
                        let idx = rec.step_index.or(rec.turn_index).unwrap_or(auto_idx);
                        out.push(NormalizedTurn {
                            session_id: default_session.to_owned(),
                            turn_index: idx,
                            prompt: None,
                            response: Some(reply),
                            timestamp_ms: ts_ms,
                            response_timestamp_ms: ts_ms,
                            host: Some("antigravity".to_owned()),
                            modality: norm_modality,
                        });
                    }
                }
            } else if include_voice_call_context
                && etype == "SYSTEM_MESSAGE"
                && rec.source.as_deref().is_none_or(|s| s == "SYSTEM")
            {
                if let Some(raw_content) = rec.content.as_deref() {
                    let voice_lines = extract_antigravity_voice_call_context(raw_content);
                    if !voice_lines.is_empty() {
                        let start = auto_idx;
                        let mut voice_turns = pair_voice_utterances(
                            default_session,
                            "antigravity",
                            &voice_lines,
                            start,
                        );
                        auto_idx = start + voice_turns.len();
                        out.append(&mut voice_turns);
                    }
                }
            }
            continue;
        }

        let session = rec
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_session)
            .to_owned();

        if rec.prompt.is_some() || rec.response.is_some() {
            if let Some(prev) = pending_role_prompt.take() {
                out.push(NormalizedTurn {
                    session_id: prev.session_id,
                    turn_index: auto_idx,
                    prompt: Some(prev.prompt),
                    response: None,
                    timestamp_ms: prev.timestamp_ms,
                    response_timestamp_ms: None,
                    host: prev.host,
                    modality: prev.modality,
                });
                auto_idx += 1;
            }
            let idx = rec.turn_index.unwrap_or(auto_idx);
            auto_idx = idx + 1;
            let prompt = rec.prompt.filter(|s| !s.trim().is_empty());
            let response = rec.response.filter(|s| !s.trim().is_empty());
            let effective_resp_ts = resp_ts_ms.or_else(|| {
                if prompt.is_none() && response.is_some() {
                    ts_ms
                } else {
                    None
                }
            });
            out.push(NormalizedTurn {
                session_id: session,
                turn_index: idx,
                prompt,
                response,
                timestamp_ms: ts_ms,
                response_timestamp_ms: effective_resp_ts,
                host: rec.host,
                modality: norm_modality,
            });
            continue;
        }

        let Some(role) = rec.role.as_deref() else {
            return Err(
                "turn object must include either `prompt`/`response`, `role`/`content`, or hook fields"
                    .into(),
            );
        };
        let text = rec
            .content
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "role turn requires non-empty `content`".to_owned())?;

        match role {
            "user" | "human" => {
                if let Some(prev) = pending_role_prompt.take() {
                    out.push(NormalizedTurn {
                        session_id: prev.session_id,
                        turn_index: auto_idx,
                        prompt: Some(prev.prompt),
                        response: None,
                        timestamp_ms: prev.timestamp_ms,
                        response_timestamp_ms: None,
                        host: prev.host,
                        modality: prev.modality,
                    });
                    auto_idx += 1;
                }
                pending_role_prompt = Some(PendingRolePrompt {
                    session_id: session,
                    prompt: text,
                    timestamp_ms: ts_ms,
                    host: rec.host,
                    modality: norm_modality,
                });
            }
            "assistant" | "bot" | "model" => {
                if let Some(prev) = pending_role_prompt.take() {
                    out.push(NormalizedTurn {
                        session_id: prev.session_id,
                        turn_index: auto_idx,
                        prompt: Some(prev.prompt),
                        response: Some(text),
                        timestamp_ms: prev.timestamp_ms.or(ts_ms),
                        response_timestamp_ms: resp_ts_ms.or(ts_ms),
                        host: prev.host.or(rec.host),
                        modality: prev.modality.or(norm_modality),
                    });
                } else {
                    out.push(NormalizedTurn {
                        session_id: session,
                        turn_index: auto_idx,
                        prompt: None,
                        response: Some(text),
                        timestamp_ms: ts_ms,
                        response_timestamp_ms: resp_ts_ms.or(ts_ms),
                        host: rec.host,
                        modality: norm_modality,
                    });
                }
                auto_idx += 1;
            }
            other => return Err(format!("unsupported message role `{other}`")),
        }
    }

    if let Some(prev) = pending_role_prompt.take() {
        out.push(NormalizedTurn {
            session_id: prev.session_id,
            turn_index: auto_idx,
            prompt: Some(prev.prompt),
            response: None,
            timestamp_ms: prev.timestamp_ms,
            response_timestamp_ms: None,
            host: prev.host,
            modality: prev.modality,
        });
    }

    if out.is_empty() && !allow_empty_hook {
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

fn collect_antigravity_transcripts(root: &Path, out: &mut Vec<(String, PathBuf)>) {
    if root.is_file() {
        let conv = root
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .unwrap_or("antigravity")
            .to_owned();
        out.push((conv, root.to_path_buf()));
        return;
    }
    let scan_root = if root.join("brain").is_dir() {
        root.join("brain")
    } else {
        root.to_path_buf()
    };
    let Ok(entries) = fs::read_dir(&scan_root) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    dirs.sort();
    for entry in dirs {
        if !entry.is_dir() {
            continue;
        }
        let transcript = entry
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        if transcript.is_file() {
            let conv_id = entry
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("antigravity")
                .to_owned();
            out.push((conv_id, transcript));
        }
    }
}

fn collect_antigravity_voice_chats(root: &Path, out: &mut Vec<(String, PathBuf)>) {
    if root.is_file() {
        if root
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            if let Ok(raw) = fs::read_to_string(root) {
                if serde_json::from_str::<AntigravityVoiceChatFile>(raw.trim()).is_ok() {
                    let conv_id = root
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("antigravity")
                        .to_owned();
                    out.push((conv_id, root.to_path_buf()));
                }
            }
        }
        return;
    }
    let candidate = if root.file_name().and_then(|s| s.to_str()) == Some("voice_chats") {
        Some(root.to_path_buf())
    } else if root.join("voice_chats").is_dir() {
        Some(root.join("voice_chats"))
    } else {
        root.parent()
            .map(|p| p.join("voice_chats"))
            .filter(|p| p.is_dir())
    };
    let Some(voice_dir) = candidate else {
        return;
    };
    let Ok(entries) = fs::read_dir(voice_dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    files.sort();
    for path in files {
        if !path.is_file() {
            continue;
        }
        if !path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            continue;
        }
        let conv_id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("antigravity")
            .to_owned();
        out.push((conv_id, path));
    }
}

#[derive(Debug, Deserialize)]
struct HermesMessageRow {
    session_id: String,
    role: String,
    content: String,
    #[serde(default)]
    timestamp: Option<Value>,
}

fn pair_hermes_message_rows(rows: Vec<HermesMessageRow>) -> Vec<NormalizedTurn> {
    let mut turns: Vec<NormalizedTurn> = Vec::with_capacity(rows.len());
    let mut last_turn_by_session: HashMap<String, usize> = HashMap::new();
    let mut user_idx = 0usize;

    for row in rows {
        let trimmed = row.content.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed_ts_ms = parse_flexible_timestamp_ms(row.timestamp.as_ref());
        let ts_ms = parsed_ts_ms.unwrap_or(0);
        match row.role.trim().to_ascii_lowercase().as_str() {
            "user" => {
                let tidx = turns.len();
                let sid = row.session_id;
                turns.push(NormalizedTurn {
                    session_id: sid.clone(),
                    turn_index: user_idx,
                    prompt: Some(row.content),
                    response: None,
                    timestamp_ms: Some(ts_ms),
                    response_timestamp_ms: None,
                    host: Some("hermes".to_owned()),
                    modality: None,
                });
                last_turn_by_session.insert(sid, tidx);
                user_idx += 1;
            }
            "assistant" => {
                if let Some(&tidx) = last_turn_by_session.get(&row.session_id) {
                    // Attach the latest assistant reply and its timestamp onto the preceding turn
                    // of the same session without perturbing `turn_index` or `timestamp_ms`.
                    turns[tidx].response = Some(trimmed.to_owned());
                    turns[tidx].response_timestamp_ms = parsed_ts_ms;
                } else {
                    let tidx = turns.len();
                    let sid = row.session_id;
                    turns.push(NormalizedTurn {
                        session_id: sid.clone(),
                        turn_index: user_idx,
                        prompt: None,
                        response: Some(trimmed.to_owned()),
                        timestamp_ms: Some(ts_ms),
                        response_timestamp_ms: parsed_ts_ms,
                        host: Some("hermes".to_owned()),
                        modality: None,
                    });
                    last_turn_by_session.insert(sid, tidx);
                }
            }
            _ => {}
        }
    }

    turns
}

fn query_hermes_messages_sqlite_cli(db_path: &Path, sql: &str) -> Option<Vec<HermesMessageRow>> {
    let output = Command::new("sqlite3")
        .args(["-readonly", "-cmd", ".timeout 5000", "-json"])
        .arg(db_path)
        .arg(sql)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8(output.stdout).ok()?;
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Some(Vec::new());
    }
    serde_json::from_str::<Vec<HermesMessageRow>>(trimmed).ok()
}

/// Read active `role IN ('user', 'assistant')` messages from a Hermes `state.db` SQLite file in
/// strict read-only mode so endorsement-triggered selective capture can pair substantive assistant
/// proposals with subsequent micro decision turns. Falls back to `read_hermes_user_prompts_readonly`
/// when the `sqlite3` CLI is unavailable.
fn read_hermes_turns_readonly(db_path: &Path) -> Result<Vec<NormalizedTurn>, String> {
    if !db_path.is_file() {
        return Err(format!(
            "Hermes state database not found at {}",
            db_path.display()
        ));
    }
    const HERMES_SQL_WITH_TOOLS: &str = "\
        SELECT session_id, role, content, timestamp \
        FROM messages \
        WHERE COALESCE(active, 1) = 1 \
          AND content IS NOT NULL \
          AND length(trim(content)) > 0 \
          AND ( \
            role = 'user' \
            OR ( \
              role = 'assistant' \
              AND ( \
                tool_calls IS NULL \
                OR trim(tool_calls) IN ('', '[]', 'null') \
                OR length(trim(content)) >= 120 \
              ) \
            ) \
          ) \
        ORDER BY timestamp ASC, id ASC";
    const HERMES_SQL_FALLBACK: &str = "\
        SELECT session_id, role, content, timestamp \
        FROM messages \
        WHERE role IN ('user', 'assistant') \
          AND COALESCE(active, 1) = 1 \
          AND content IS NOT NULL \
          AND length(trim(content)) > 0 \
        ORDER BY timestamp ASC, id ASC";

    if let Some(rows) = query_hermes_messages_sqlite_cli(db_path, HERMES_SQL_WITH_TOOLS)
        .or_else(|| query_hermes_messages_sqlite_cli(db_path, HERMES_SQL_FALLBACK))
    {
        return Ok(pair_hermes_message_rows(rows));
    }

    let rows = read_hermes_user_prompts_readonly(db_path)
        .map_err(|e| format!("failed to read Hermes prompts: {e}"))?;
    Ok(rows
        .into_iter()
        .enumerate()
        .map(|(idx, r)| NormalizedTurn {
            session_id: r.session_id,
            turn_index: idx,
            prompt: Some(r.content),
            response: None,
            timestamp_ms: Some(r.timestamp_ms),
            response_timestamp_ms: None,
            host: Some("hermes".to_owned()),
            modality: None,
        })
        .collect())
}

fn turn_session_key(turn: &NormalizedTurn) -> String {
    if turn.modality.as_deref() == Some("voice") {
        format!("{}:voice", turn.session_id)
    } else {
        turn.session_id.clone()
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_normalized_turns(
    turns: Vec<NormalizedTurn>,
    source_ref: &str,
    visibility: Visibility,
    options: &IngestOptions,
    root_pubkey: &str,
    bot_pubkey: &str,
    author_label: &str,
    fallback_host: Option<&str>,
) -> (Vec<PreparedTurnNode>, usize) {
    let min_chars = options.min_chars.unwrap_or(if options.prompts_only {
        DEFAULT_PROMPTS_ONLY_MIN_CHARS
    } else {
        0
    });

    let session_keys: Vec<String> = turns.iter().map(turn_session_key).collect();

    // Map each turn to the immediately following turn within the same `session_key` so
    // lookahead stays session- and modality-scoped even when multiple sessions are interleaved.
    let mut next_in_session: Vec<Option<usize>> = vec![None; turns.len()];
    let mut next_by_session: HashMap<&str, usize> = HashMap::new();
    for i in (0..turns.len()).rev() {
        let sk = session_keys[i].as_str();
        next_in_session[i] = next_by_session.get(sk).copied();
        next_by_session.insert(sk, i);
    }

    #[derive(Clone)]
    enum SelectiveAssistantCapture {
        MicroStance {
            stance: &'static str,
            compacted: String,
        },
        DialogueContext {
            compacted: String,
        },
    }

    let mut selective_capture: Vec<Option<SelectiveAssistantCapture>> = vec![None; turns.len()];
    let mut micro_turn_stance: Vec<Option<&'static str>> = vec![None; turns.len()];
    for i in 0..turns.len() {
        let Some(next_idx) = next_in_session[i] else {
            continue;
        };
        let Some(ref resp) = turns[i].response else {
            continue;
        };
        let Some(ref next_prompt) = turns[next_idx].prompt else {
            continue;
        };
        if !is_substantive_assistant_proposal(resp) {
            continue;
        }
        if let Some(stance) = classify_micro_turn_stance(next_prompt) {
            let stance_str = stance.as_str();
            if options.prompts_only {
                let compacted = compact_assistant_proposal_excerpt(
                    resp,
                    SELECTIVE_ASSISTANT_PROPOSAL_MAX_CHARS,
                );
                if !compacted.trim().is_empty() {
                    selective_capture[i] = Some(SelectiveAssistantCapture::MicroStance {
                        stance: stance_str,
                        compacted,
                    });
                    micro_turn_stance[next_idx] = Some(stance_str);
                }
            } else {
                micro_turn_stance[next_idx] = Some(stance_str);
            }
        } else if options.prompts_only
            && !is_ops_polling_prompt(next_prompt)
            && is_substantive_prompt(next_prompt, min_chars)
        {
            let compacted =
                compact_assistant_proposal_excerpt(resp, SELECTIVE_ASSISTANT_PROPOSAL_MAX_CHARS);
            if !compacted.trim().is_empty() {
                selective_capture[i] =
                    Some(SelectiveAssistantCapture::DialogueContext { compacted });
            }
        }
    }

    let resolved_ts: Vec<i64> = turns
        .iter()
        .map(|turn| {
            turn.timestamp_ms.unwrap_or_else(|| {
                if options.hook_mode {
                    now_ms()
                } else {
                    INGEST_BASE_EPOCH_MS + (turn.turn_index as i64) * 2
                }
            })
        })
        .collect();

    let mut prepared: Vec<PreparedTurnNode> = Vec::with_capacity(turns.len() * 2);
    let mut filtered_noise = 0usize;

    for (idx, turn) in turns.into_iter().enumerate() {
        let base_ts = resolved_ts[idx];
        let next_ts = next_in_session[idx].map(|ni| resolved_ts[ni]);
        let effective_host = turn.host.clone().or_else(|| {
            if options.hook_mode {
                fallback_host.map(ToOwned::to_owned)
            } else {
                None
            }
        });
        let is_voice = turn.modality.as_deref() == Some("voice");
        let session_key = session_keys[idx].clone();
        let had_prompt = turn.prompt.is_some();
        let prompt_stance = micro_turn_stance[idx];

        if let Some(prompt_text) = turn.prompt {
            // Never drop a stance-bearing micro decision turn paired with a substantive
            // assistant proposal, even if `--min-chars > 0` was passed.
            if options.prompts_only
                && prompt_stance.is_none()
                && !is_substantive_prompt(&prompt_text, min_chars)
            {
                filtered_noise += 1;
            } else {
                let provenance_source = if is_voice {
                    "voice_transcript"
                } else {
                    "prompt_capture"
                };
                let mut meta_obj = json!({
                    "source_ref": source_ref,
                    "session_id": turn.session_id,
                    "turn_index": turn.turn_index,
                    "provenance_role": "human",
                    "provenance_label": author_label,
                    "provenance_source": provenance_source,
                });
                if let Some(ref m) = turn.modality {
                    meta_obj["modality"] = json!(m);
                }
                if let Some(ref h) = effective_host {
                    meta_obj["host"] = json!(h);
                }
                let prompt_signal = prompt_signal_class(&prompt_text);
                let mut local_meta_obj = json!({
                    "ui_state": "canon",
                    "prompt_signal": prompt_signal,
                });
                if let Some(stance_str) = prompt_stance {
                    local_meta_obj["micro_stance"] = json!(stance_str);
                }
                prepared.push(PreparedTurnNode {
                    node: NewNode {
                        id: String::new(),
                        kind: NodeKind::TurnUser,
                        author_pubkey: root_pubkey.to_owned(),
                        parent_id: None,
                        span: None,
                        content: prompt_text,
                        visibility,
                        publish_after: None,
                        heads: vec![],
                        meta_json: Some(meta_obj.to_string()),
                        created_at: base_ts,
                    },
                    local_meta_json: local_meta_obj.to_string(),
                    replies_to_prev_in_session: true,
                    session_key: session_key.clone(),
                });
            }
        }

        let response_to_emit: Option<(String, Option<String>, bool)> = if !options.prompts_only {
            turn.response.map(|resp_text| (resp_text, None, false))
        } else {
            selective_capture[idx].take().map(|cap| match cap {
                SelectiveAssistantCapture::MicroStance { stance, compacted } => {
                    (compacted, Some(format!("micro_{stance}")), false)
                }
                SelectiveAssistantCapture::DialogueContext { compacted } => {
                    (compacted, Some("dialogue_context".to_owned()), true)
                }
            })
        };

        if let Some((resp_text, selective_reason, is_context_only)) = response_to_emit {
            let mut meta_obj = json!({
                "source_ref": source_ref,
                "session_id": turn.session_id,
                "turn_index": turn.turn_index,
                "provenance_role": "bot",
                "provenance_label": "stet-ingest",
                "provenance_source": "actor_signature",
            });
            if let Some(ref m) = turn.modality {
                meta_obj["modality"] = json!(m);
            }
            if let Some(ref h) = effective_host {
                meta_obj["host"] = json!(h);
            }
            let desired = turn
                .response_timestamp_ms
                .filter(|&t| t > 0)
                .unwrap_or_else(|| {
                    if had_prompt {
                        base_ts.saturating_add(1)
                    } else {
                        base_ts
                    }
                });
            let assistant_ts = match next_ts {
                Some(nt) => {
                    if had_prompt && base_ts < nt {
                        desired.clamp(base_ts + 1, nt)
                    } else if had_prompt {
                        nt
                    } else {
                        desired.min(nt)
                    }
                }
                None => {
                    if had_prompt {
                        desired.max(base_ts.saturating_add(1))
                    } else {
                        desired
                    }
                }
            };
            let mut asst_local_meta_obj = json!({
                "ui_state": "canon",
            });
            if is_context_only {
                asst_local_meta_obj["context_only"] = json!(true);
            }
            if let Some(reason) = selective_reason {
                asst_local_meta_obj["selective_capture_reason"] = json!(reason);
            }
            prepared.push(PreparedTurnNode {
                node: NewNode {
                    id: String::new(),
                    kind: NodeKind::TurnAssistant,
                    author_pubkey: bot_pubkey.to_owned(),
                    parent_id: None,
                    span: None,
                    content: resp_text,
                    visibility,
                    publish_after: None,
                    heads: vec![],
                    meta_json: Some(meta_obj.to_string()),
                    created_at: assistant_ts,
                },
                local_meta_json: asst_local_meta_obj.to_string(),
                replies_to_prev_in_session: true,
                session_key,
            });
        }
    }

    (prepared, filtered_noise)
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
    let author_label = options
        .provenance_override
        .as_ref()
        .map(|(_, l)| l.clone())
        .unwrap_or_else(|| "Peter Wei".to_owned());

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
    let (prepared, filtered_noise) = prepare_normalized_turns(
        turns,
        source_ref,
        visibility,
        options,
        &root.pubkey,
        &bot.pubkey,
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

/// Fast-path preflight for `stet ingest --hook` reading turns from stdin.
///
/// Parses the hook payload *before* unlocking SQLCipher so follow-up Antigravity `PreInvocation`
/// calls (`invocationNum > 0`), empty payloads, or non-capturable system events exit in <1 ms
/// with `{}` and zero database/keychain I/O.
pub fn preflight_hook_turns_from_stdin(
    explicit_source_ref: Option<&str>,
) -> Result<Option<PreparsedHookTurns>, String> {
    let (inferred_source, content) = read_input_text(Some("-"))?;
    let source_ref = explicit_source_ref
        .unwrap_or(inferred_source.as_str())
        .to_owned();
    let turns = parse_turns(&content, &source_ref, true)?;
    if turns.is_empty() {
        return Ok(None);
    }
    Ok(Some(PreparsedHookTurns { source_ref, turns }))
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
fn ingest_markdown_doc(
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

#[cfg(test)]
mod tests {
    use super::{
        extract_antigravity_voice_call_context, is_substantive_prompt, pair_hermes_message_rows,
        parse_antigravity_voice_chat_file, parse_iso8601_ms, parse_turns, prepare_normalized_turns,
        prompt_signal_class, HermesMessageRow, IngestOptions, NormalizedTurn,
        DEFAULT_PROMPTS_ONLY_MIN_CHARS, SELECTIVE_ASSISTANT_PROPOSAL_MAX_CHARS,
    };
    use serde_json::{json, Value};
    use stet_vault::v8::credo_prompts::is_context_only_local_meta;
    use stet_vault::v8::signing::compute_node_id;
    use stet_vault::v8::{AuthorRole, NodeKind, Visibility};

    #[test]
    fn default_prompts_only_min_chars_is_lossless_zero() {
        assert_eq!(DEFAULT_PROMPTS_ONLY_MIN_CHARS, 0);
        // Lossless capture keeps every non-empty human utterance, including short commands.
        assert!(is_substantive_prompt("y", DEFAULT_PROMPTS_ONLY_MIN_CHARS));
        assert!(is_substantive_prompt("go", DEFAULT_PROMPTS_ONLY_MIN_CHARS));
        assert!(is_substantive_prompt(
            "why?",
            DEFAULT_PROMPTS_ONLY_MIN_CHARS
        ));
        assert!(is_substantive_prompt(
            "is stet recording this?",
            DEFAULT_PROMPTS_ONLY_MIN_CHARS
        ));
        // Harness wrappers and empty strings are still rejected.
        assert!(!is_substantive_prompt(
            "   ",
            DEFAULT_PROMPTS_ONLY_MIN_CHARS
        ));
        assert!(!is_substantive_prompt(
            "<SYSTEM_MESSAGE>internal",
            DEFAULT_PROMPTS_ONLY_MIN_CHARS
        ));
        // Opt-in `--min-chars 10` still filters short/ack chatter when explicitly requested.
        assert!(!is_substantive_prompt("123456789", 10));
        assert!(is_substantive_prompt("1234567890", 10));
        assert!(!is_substantive_prompt("proceed", 10));
        assert!(!is_substantive_prompt("actually 3", 10));
        assert!(!is_substantive_prompt("commit, then proceed", 10));
        // Downstream read/taste/embed gating classifies micro vs substantive cleanly.
        assert_eq!(prompt_signal_class("go"), "micro");
        assert_eq!(prompt_signal_class("proceed"), "micro");
        assert_eq!(prompt_signal_class("commit, then proceed"), "micro");
        assert_eq!(
            prompt_signal_class("is stet recording this?"),
            "substantive"
        );
    }

    #[test]
    fn parse_iso8601_ms_handles_non_ascii_without_panicking() {
        assert_eq!(parse_iso8601_ms("éé-12-25T00:00:00Z"), None);
        assert_eq!(parse_iso8601_ms("2026-12-25T12:00:00+0é:00"), None);
        assert_eq!(
            parse_iso8601_ms("2026-12-25T00:00:00Z"),
            Some(1_798_156_800_000)
        );
    }

    #[test]
    fn parses_antigravity_voice_chat_json_and_excludes_ai_summary() {
        let raw = r#"{
            "chats": [
                {
                    "startedAt": "2026-12-25T18:49:00.909813246Z",
                    "stoppedAt": "2026-12-25T18:51:00.100791182Z",
                    "lines": [
                        {"role": "ROLE_USER", "text": "Chinese characters require upfront study.", "time": "2026-12-25T18:49:05.200432955Z"},
                        {"role": "ROLE_VOICE", "text": "Distinct from phonetic systems.", "time": "2026-12-25T18:49:45.632623710Z"},
                        {"role": "ROLE_USER", "text": "Yeah, that's right.", "time": "2026-12-25T18:50:16.996303105Z"},
                        {"role": "ROLE_VOICE", "text": "Your audio is processed.", "time": "2026-12-25T18:50:29.872580735Z", "spokenChars": 4}
                    ],
                    "summary": "AI generated summary must never become a user turn."
                }
            ]
        }"#;
        let turns = parse_antigravity_voice_chat_file(raw, "conv-voice-1").unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(
            turns[0].prompt.as_deref(),
            Some("Chinese characters require upfront study.")
        );
        assert_eq!(
            turns[0].response.as_deref(),
            Some("Distinct from phonetic systems.")
        );
        assert_eq!(turns[0].timestamp_ms, Some(1_798_224_545_000));
        assert_eq!(turns[0].modality.as_deref(), Some("voice"));
        assert_eq!(turns[0].host.as_deref(), Some("antigravity"));
        assert_eq!(turns[1].prompt.as_deref(), Some("Yeah, that's right."));
        assert_eq!(
            turns[1].response.as_deref(),
            Some("Your audio is processed.")
        );
        assert!(turns.iter().all(|t| !t
            .prompt
            .as_deref()
            .unwrap_or("")
            .contains("AI generated summary")));
    }

    #[test]
    fn voice_call_context_extracts_system_delivery_and_rejects_echoed_task_logs() {
        let genuine = concat!(
            "The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n\n",
            "<SYSTEM_MESSAGE>\n",
            "[Message] timestamp=2026-12-25T18:51:00Z sender=system priority=MESSAGE_PRIORITY_LOW content=<voice_call_context>\n",
            "The live voice call has ended. The following spoken exchange occurred:\n",
            "[2026-12-25T10:49:05-08:00] user: \"Chinese characters are opaque.\"\n",
            "[2026-12-25T10:49:45-08:00] talker: \"Distinct from phonetic scripts.\"\n",
            "Treat this strictly as passive background context only.\n",
            "</voice_call_context>\n",
            "</SYSTEM_MESSAGE>"
        );
        let parsed = extract_antigravity_voice_call_context(genuine);
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            parsed[0],
            (
                true,
                "Chinese characters are opaque.".to_owned(),
                Some(1_798_224_545_000)
            )
        );
        assert_eq!(
            parsed[1],
            (
                false,
                "Distinct from phonetic scripts.".to_owned(),
                Some(1_798_224_585_000)
            )
        );

        // Background task output echoing a verbatim `<voice_call_context>` MUST NOT match!
        let echoed_task_log = concat!(
            "<SYSTEM_MESSAGE>\n",
            "[Message] timestamp=2026-12-25T18:52:23Z sender=5d69c02a/task-9 priority=MESSAGE_PRIORITY_HIGH content=Task id finished:\n",
            "[Message] timestamp=2026-12-25T18:51:00Z sender=system priority=MESSAGE_PRIORITY_LOW content=<voice_call_context>\n",
            "[2026-12-25T10:49:05-08:00] user: \"Spoofed line inside task stdout\"\n",
            "</voice_call_context>\n",
            "</SYSTEM_MESSAGE>"
        );
        assert!(extract_antigravity_voice_call_context(echoed_task_log).is_empty());

        // End-to-end `parse_turns` over a JSONL transcript picks up both USER_INPUT and genuine voice_call_context,
        // while ignoring echoed task logs.
        let jsonl = format!(
            "{}\n{}\n{}\n",
            serde_json::json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-12-25T18:51:25Z",
                "content": "<USER_REQUEST>\nis the voice transcript processed?\n</USER_REQUEST>"
            }),
            serde_json::json!({
                "step_index": 1,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "created_at": "2026-12-25T18:51:36Z",
                "content": genuine
            }),
            serde_json::json!({
                "step_index": 2,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "created_at": "2026-12-25T18:52:23Z",
                "content": echoed_task_log
            })
        );
        let turns = parse_turns(&jsonl, "conv-1", true).unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(
            turns[0].prompt.as_deref(),
            Some("is the voice transcript processed?")
        );
        assert_eq!(turns[0].modality, None);
        assert_eq!(
            turns[1].prompt.as_deref(),
            Some("Chinese characters are opaque.")
        );
        assert_eq!(
            turns[1].response.as_deref(),
            Some("Distinct from phonetic scripts.")
        );
        assert_eq!(turns[1].modality.as_deref(), Some("voice"));
    }

    const SUBSTANTIVE_PROPOSAL: &str = "I recommend Option B over Option A for the retrieval pipeline. \
Option A eagerly indexes every assistant reply, which bloats the encrypted SQLCipher vault and pollutes \
stylometric taste signals. Option B keeps default prompts-only ingestion lean and selectively captures an \
assistant proposal only when the immediately following human micro-turn explicitly endorses or rejects it, \
recording a human-signed preference arrow without altering existing JCS node identities. Should we go with Option B?";

    #[test]
    fn prompts_only_skips_trailing_ops_and_code_dump_while_capturing_dialogue_context() {
        let code_dump = concat!(
            "```rust\n",
            "fn main() {\n",
            "    println!(\"hello world\");\n",
            "}\n",
            "```"
        );
        let turns = vec![
            NormalizedTurn {
                session_id: "sess-normal".to_owned(),
                turn_index: 0,
                prompt: Some("How should we structure selective capture?".to_owned()),
                response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                timestamp_ms: Some(1_798_300_000_000),
                response_timestamp_ms: Some(1_798_300_030_000),
                host: Some("antigravity".to_owned()),
                modality: None,
            },
            NormalizedTurn {
                session_id: "sess-normal".to_owned(),
                turn_index: 1,
                prompt: Some("What benchmark dataset should we evaluate next?".to_owned()),
                response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                timestamp_ms: Some(1_798_300_060_000),
                response_timestamp_ms: Some(1_798_300_070_000),
                host: Some("antigravity".to_owned()),
                modality: None,
            },
            NormalizedTurn {
                session_id: "sess-normal".to_owned(),
                turn_index: 2,
                prompt: Some("status?".to_owned()),
                response: Some(code_dump.to_owned()),
                timestamp_ms: Some(1_798_300_120_000),
                response_timestamp_ms: Some(1_798_300_130_000),
                host: Some("antigravity".to_owned()),
                modality: None,
            },
            NormalizedTurn {
                session_id: "sess-normal".to_owned(),
                turn_index: 3,
                prompt: Some("Now compare latency budgets across datasets.".to_owned()),
                response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                timestamp_ms: Some(1_798_300_180_000),
                response_timestamp_ms: Some(1_798_300_190_000),
                host: Some("antigravity".to_owned()),
                modality: None,
            },
        ];
        let opts = IngestOptions {
            prompts_only: true,
            ..Default::default()
        };
        let (prepared, filtered) = prepare_normalized_turns(
            turns,
            "antigravity",
            Visibility::Public,
            &opts,
            "root-pub",
            "bot-pub",
            "Peter Wei",
            None,
        );
        assert_eq!(filtered, 0);
        // Only turn 0's substantive reply (followed by a real user turn) is emitted as
        // `context_only` dialogue context; turn 1 (before ops polling "status?"), turn 2
        // (code dump), and turn 3 (trailing reply with no follow-up) are skipped.
        assert_eq!(prepared.len(), 5);
        assert_eq!(prepared[0].node.kind, NodeKind::TurnUser);
        assert_eq!(prepared[1].node.kind, NodeKind::TurnAssistant);
        assert_eq!(prepared[2].node.kind, NodeKind::TurnUser);
        assert_eq!(prepared[3].node.kind, NodeKind::TurnUser);
        assert_eq!(prepared[4].node.kind, NodeKind::TurnUser);

        assert!(is_context_only_local_meta(&prepared[1].local_meta_json));
        let asst_lm: Value = serde_json::from_str(&prepared[1].local_meta_json).unwrap();
        assert_eq!(asst_lm["ui_state"], "canon");
        assert_eq!(asst_lm["context_only"], true);
        assert_eq!(asst_lm["selective_capture_reason"], "dialogue_context");
        let asst_meta: Value =
            serde_json::from_str(prepared[1].node.meta_json.as_deref().unwrap()).unwrap();
        assert!(asst_meta.get("selective_capture_reason").is_none());
        assert!(prepared[1].node.created_at <= prepared[2].node.created_at);

        for p in prepared
            .iter()
            .filter(|p| p.node.kind == NodeKind::TurnUser)
        {
            let lm: Value = serde_json::from_str(&p.local_meta_json).unwrap();
            assert!(lm.get("micro_stance").is_none());
        }
    }

    #[test]
    fn prompts_only_captures_dialogue_context_for_anaphoric_and_medium_turns() {
        let anaphoric_prompts = [
            "it clicks; hmm harder and cooler",
            "yes, start with 1B text",
            "set it up for stet",
        ];

        for next_prompt in anaphoric_prompts {
            let same_ts = 1_798_305_000_000i64;
            let turns = vec![
                NormalizedTurn {
                    session_id: "sess-dialogue-ctx".to_owned(),
                    turn_index: 0,
                    prompt: Some("Give me three directions for the experiment.".to_owned()),
                    response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                    timestamp_ms: Some(same_ts),
                    response_timestamp_ms: Some(same_ts + 50_000),
                    host: Some("claude".to_owned()),
                    modality: None,
                },
                NormalizedTurn {
                    session_id: "sess-dialogue-ctx".to_owned(),
                    turn_index: 1,
                    prompt: Some(next_prompt.to_owned()),
                    response: None,
                    timestamp_ms: Some(same_ts),
                    response_timestamp_ms: None,
                    host: Some("claude".to_owned()),
                    modality: None,
                },
            ];
            let opts = IngestOptions {
                prompts_only: true,
                ..Default::default()
            };
            let (prepared, filtered) = prepare_normalized_turns(
                turns,
                "claude",
                Visibility::Public,
                &opts,
                "root-pub",
                "bot-pub",
                "Peter Wei",
                None,
            );
            assert_eq!(filtered, 0);
            assert_eq!(
                prepared.len(),
                3,
                "expected TurnUser -> context_only TurnAssistant -> TurnUser for `{next_prompt}`"
            );
            assert_eq!(prepared[0].node.kind, NodeKind::TurnUser);
            assert_eq!(prepared[0].node.parent_id, None);
            assert_eq!(prepared[1].node.kind, NodeKind::TurnAssistant);
            assert!(is_context_only_local_meta(&prepared[1].local_meta_json));
            let asst_lm: Value = serde_json::from_str(&prepared[1].local_meta_json).unwrap();
            assert_eq!(asst_lm["ui_state"], "canon");
            assert_eq!(asst_lm["context_only"], true);
            assert_eq!(asst_lm["selective_capture_reason"], "dialogue_context");
            let asst_meta: Value =
                serde_json::from_str(prepared[1].node.meta_json.as_deref().unwrap()).unwrap();
            assert!(asst_meta.get("selective_capture_reason").is_none());
            assert!(
                prepared[1].node.created_at <= prepared[2].node.created_at,
                "Case B assistant_ts ({}) must clamp <= next_ts ({})",
                prepared[1].node.created_at,
                prepared[2].node.created_at
            );

            // JCS parity: TurnUser keeps parent_id=None, exact turn_index, timestamp, and no micro_stance.
            assert_eq!(prepared[2].node.kind, NodeKind::TurnUser);
            assert_eq!(prepared[2].node.parent_id, None);
            assert_eq!(prepared[2].node.created_at, same_ts);
            let u_meta: Value =
                serde_json::from_str(prepared[2].node.meta_json.as_deref().unwrap()).unwrap();
            assert_eq!(u_meta["turn_index"], 1);
            assert_eq!(u_meta["provenance_source"], "prompt_capture");
            let u_lm: Value = serde_json::from_str(&prepared[2].local_meta_json).unwrap();
            assert!(u_lm.get("micro_stance").is_none());
        }
    }

    #[test]
    fn prompts_only_skips_ops_polling_followups() {
        for ops_turn in [
            "status",
            "status?",
            "eta",
            "eta?",
            "report",
            "check",
            "ping",
            "?",
            "thanks",
            "thank you",
        ] {
            let turns = vec![
                NormalizedTurn {
                    session_id: "sess-ops".to_owned(),
                    turn_index: 0,
                    prompt: Some("Start the training run on H100.".to_owned()),
                    response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                    timestamp_ms: Some(1_798_308_000_000),
                    response_timestamp_ms: Some(1_798_308_005_000),
                    host: Some("codex".to_owned()),
                    modality: None,
                },
                NormalizedTurn {
                    session_id: "sess-ops".to_owned(),
                    turn_index: 1,
                    prompt: Some(ops_turn.to_owned()),
                    response: None,
                    timestamp_ms: Some(1_798_308_060_000),
                    response_timestamp_ms: None,
                    host: Some("codex".to_owned()),
                    modality: None,
                },
            ];
            let opts = IngestOptions {
                prompts_only: true,
                ..Default::default()
            };
            let (prepared, _) = prepare_normalized_turns(
                turns,
                "codex",
                Visibility::Public,
                &opts,
                "root-pub",
                "bot-pub",
                "Peter Wei",
                None,
            );
            assert_eq!(
                prepared.len(),
                2,
                "ops-polling turn `{ops_turn}` must not capture TurnAssistant"
            );
            assert!(prepared.iter().all(|p| p.node.kind == NodeKind::TurnUser));
        }
    }

    #[test]
    fn prompts_only_selectively_captures_substantive_proposals_and_stamps_micro_stance() {
        let cases = [
            ("drop it", "reject", "micro_reject"),
            ("yes", "endorse", "micro_endorse"),
            ("go with your rec", "endorse", "micro_endorse"),
        ];

        for (micro_reply, expected_stance, expected_reason) in cases {
            let turns = vec![
                NormalizedTurn {
                    session_id: "sess-decide".to_owned(),
                    turn_index: 0,
                    prompt: Some("Compare Option A and Option B for selective capture.".to_owned()),
                    response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                    timestamp_ms: Some(1_798_310_000_000),
                    response_timestamp_ms: None,
                    host: Some("claude".to_owned()),
                    modality: None,
                },
                NormalizedTurn {
                    session_id: "sess-decide".to_owned(),
                    turn_index: 1,
                    prompt: Some(micro_reply.to_owned()),
                    response: None,
                    timestamp_ms: Some(1_798_310_030_000),
                    response_timestamp_ms: None,
                    host: Some("claude".to_owned()),
                    modality: None,
                },
            ];
            let opts = IngestOptions {
                prompts_only: true,
                // Even with an explicit min_chars floor, stance-bearing micro decision turns
                // paired with a substantive proposal must never be filtered out as noise.
                min_chars: Some(20),
                ..Default::default()
            };
            let (prepared, filtered) = prepare_normalized_turns(
                turns,
                "claude",
                Visibility::Public,
                &opts,
                "root-pub",
                "bot-pub",
                "Peter Wei",
                None,
            );
            assert_eq!(
                filtered, 0,
                "micro decision turn `{micro_reply}` must not be dropped"
            );
            assert_eq!(
                prepared.len(),
                3,
                "expected TurnUser -> TurnAssistant -> TurnUser for `{micro_reply}`"
            );
            assert_eq!(prepared[0].node.kind, NodeKind::TurnUser);
            assert_eq!(prepared[1].node.kind, NodeKind::TurnAssistant);
            assert_eq!(prepared[1].node.author_pubkey, "bot-pub");
            assert!(prepared[1].replies_to_prev_in_session);
            assert_eq!(prepared[1].node.created_at, 1_798_310_000_001);
            assert!(
                prepared[1].node.content.chars().count() <= SELECTIVE_ASSISTANT_PROPOSAL_MAX_CHARS
            );
            let asst_meta: Value =
                serde_json::from_str(prepared[1].node.meta_json.as_deref().unwrap()).unwrap();
            assert_eq!(asst_meta["provenance_role"], "bot");
            assert_eq!(asst_meta["provenance_label"], "stet-ingest");
            assert_eq!(asst_meta["provenance_source"], "actor_signature");
            assert_eq!(asst_meta["host"], "claude");
            assert!(asst_meta.get("selective_capture_reason").is_none());
            assert!(
                !is_context_only_local_meta(&prepared[1].local_meta_json),
                "Case A micro-stance TurnAssistant must NOT be marked context_only"
            );
            let asst_lm: Value = serde_json::from_str(&prepared[1].local_meta_json).unwrap();
            assert_eq!(asst_lm["ui_state"], "canon");
            assert_eq!(asst_lm["selective_capture_reason"], expected_reason);

            assert_eq!(prepared[2].node.kind, NodeKind::TurnUser);
            assert_eq!(prepared[2].node.content, micro_reply);
            let micro_lm: Value = serde_json::from_str(&prepared[2].local_meta_json).unwrap();
            assert_eq!(micro_lm["micro_stance"], expected_stance);
        }
    }

    #[test]
    fn prompts_only_skips_trivial_and_code_dump_assistant_replies_even_when_endorsed() {
        let code_dump = concat!(
            "```rust\n",
            "fn add(a: i32, b: i32) -> i32 {\n",
            "    a + b\n",
            "}\n",
            "fn sub(a: i32, b: i32) -> i32 {\n",
            "    a - b\n",
            "}\n",
            "```"
        );
        let turns = vec![
            NormalizedTurn {
                session_id: "sess-trivial".to_owned(),
                turn_index: 0,
                prompt: Some("Run cargo check.".to_owned()),
                response: Some("Done.".to_owned()),
                timestamp_ms: Some(1_798_320_000_000),
                response_timestamp_ms: None,
                host: Some("codex".to_owned()),
                modality: None,
            },
            NormalizedTurn {
                session_id: "sess-trivial".to_owned(),
                turn_index: 1,
                prompt: Some("yes".to_owned()),
                response: Some(code_dump.to_owned()),
                timestamp_ms: Some(1_798_320_010_000),
                response_timestamp_ms: None,
                host: Some("codex".to_owned()),
                modality: None,
            },
            NormalizedTurn {
                session_id: "sess-trivial".to_owned(),
                turn_index: 2,
                prompt: Some("yes".to_owned()),
                response: None,
                timestamp_ms: Some(1_798_320_020_000),
                response_timestamp_ms: None,
                host: Some("codex".to_owned()),
                modality: None,
            },
        ];
        let opts = IngestOptions {
            prompts_only: true,
            ..Default::default()
        };
        let (prepared, _) = prepare_normalized_turns(
            turns,
            "codex",
            Visibility::Public,
            &opts,
            "root-pub",
            "bot-pub",
            "Peter Wei",
            None,
        );
        assert_eq!(prepared.len(), 3);
        assert!(prepared.iter().all(|p| p.node.kind == NodeKind::TurnUser));
        for p in &prepared {
            let lm: Value = serde_json::from_str(&p.local_meta_json).unwrap();
            assert!(lm.get("micro_stance").is_none());
        }
    }

    #[test]
    fn prompts_only_handles_standalone_assistant_turn_before_micro_decision() {
        let turns = vec![
            NormalizedTurn {
                session_id: "sess-standalone".to_owned(),
                turn_index: 0,
                prompt: None,
                response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                timestamp_ms: Some(1_798_330_000_000),
                response_timestamp_ms: None,
                host: Some("hermes".to_owned()),
                modality: None,
            },
            NormalizedTurn {
                session_id: "sess-standalone".to_owned(),
                turn_index: 1,
                prompt: Some("drop it".to_owned()),
                response: None,
                timestamp_ms: Some(1_798_330_015_000),
                response_timestamp_ms: None,
                host: Some("hermes".to_owned()),
                modality: None,
            },
        ];
        let opts = IngestOptions {
            prompts_only: true,
            ..Default::default()
        };
        let (prepared, _) = prepare_normalized_turns(
            turns,
            "hermes",
            Visibility::Public,
            &opts,
            "root-pub",
            "bot-pub",
            "Peter Wei",
            None,
        );
        assert_eq!(prepared.len(), 2);
        assert_eq!(prepared[0].node.kind, NodeKind::TurnAssistant);
        assert_eq!(prepared[0].node.created_at, 1_798_330_000_000);
        let asst_meta: Value =
            serde_json::from_str(prepared[0].node.meta_json.as_deref().unwrap()).unwrap();
        assert!(asst_meta.get("selective_capture_reason").is_none());
        let asst_lm: Value = serde_json::from_str(&prepared[0].local_meta_json).unwrap();
        assert_eq!(asst_lm["ui_state"], "canon");
        assert_eq!(asst_lm["selective_capture_reason"], "micro_reject");
        assert_eq!(prepared[1].node.kind, NodeKind::TurnUser);
        let micro_lm: Value = serde_json::from_str(&prepared[1].local_meta_json).unwrap();
        assert_eq!(micro_lm["micro_stance"], "reject");
    }

    #[test]
    fn antigravity_planner_response_and_hermes_pairing_preserve_response_for_selective_capture() {
        let agy_jsonl = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-12-26T10:00:00Z",
                "content": "<USER_REQUEST>\nCompare Option A and Option B.\n</USER_REQUEST>"
            }),
            json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-26T10:00:05Z",
                "content": "Checking the codebase first..."
            }),
            json!({
                "step_index": 2,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-26T10:00:10Z",
                "content": SUBSTANTIVE_PROPOSAL
            }),
            json!({
                "step_index": 3,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-12-26T10:00:25Z",
                "content": "<USER_REQUEST>\ngo with your rec\n</USER_REQUEST>"
            }),
        );
        let agy_turns = parse_turns(&agy_jsonl, "conv-agy", true).unwrap();
        assert_eq!(agy_turns.len(), 2);
        assert_eq!(agy_turns[0].turn_index, 0);
        assert_eq!(agy_turns[0].response.as_deref(), Some(SUBSTANTIVE_PROPOSAL));
        assert_eq!(agy_turns[1].turn_index, 3);
        assert_eq!(agy_turns[1].prompt.as_deref(), Some("go with your rec"));

        // Hermes sequential pairing preserves per-user turn_index even across interleaved sessions.
        let hermes_rows = vec![
            HermesMessageRow {
                session_id: "h-1".to_owned(),
                role: "user".to_owned(),
                content: "Compare Option A and Option B.".to_owned(),
                timestamp: Some(json!(1_798_340_000.0)),
            },
            HermesMessageRow {
                session_id: "h-2".to_owned(),
                role: "user".to_owned(),
                content: "Unrelated session turn.".to_owned(),
                timestamp: Some(json!(1_798_340_005.0)),
            },
            HermesMessageRow {
                session_id: "h-1".to_owned(),
                role: "assistant".to_owned(),
                content: SUBSTANTIVE_PROPOSAL.to_owned(),
                timestamp: Some(json!(1_798_340_010.0)),
            },
            HermesMessageRow {
                session_id: "h-1".to_owned(),
                role: "user".to_owned(),
                content: "drop it".to_owned(),
                timestamp: Some(json!(1_798_340_020.0)),
            },
        ];
        let hermes_turns = pair_hermes_message_rows(hermes_rows);
        assert_eq!(hermes_turns.len(), 3);
        assert_eq!(hermes_turns[0].turn_index, 0);
        assert_eq!(
            hermes_turns[0].response.as_deref(),
            Some(SUBSTANTIVE_PROPOSAL)
        );
        assert_eq!(hermes_turns[1].turn_index, 1);
        assert_eq!(hermes_turns[2].turn_index, 2);

        let opts = IngestOptions {
            prompts_only: true,
            ..Default::default()
        };
        let (prepared, _) = prepare_normalized_turns(
            hermes_turns,
            "hermes",
            Visibility::Public,
            &opts,
            "root-pub",
            "bot-pub",
            "Peter Wei",
            None,
        );
        assert_eq!(prepared.len(), 4);
        assert_eq!(prepared[0].node.kind, NodeKind::TurnUser);
        assert_eq!(prepared[1].node.kind, NodeKind::TurnAssistant);
        assert_eq!(prepared[2].node.kind, NodeKind::TurnUser);
        assert_eq!(prepared[3].node.kind, NodeKind::TurnUser);
        let lm: Value = serde_json::from_str(&prepared[3].local_meta_json).unwrap();
        assert_eq!(lm["micro_stance"], "reject");
    }

    #[test]
    fn equal_timestamp_turns_clamp_assistant_at_or_before_next_user_turn() {
        let same_ts = 1_798_350_000_000i64;
        for prompts_only in [true, false] {
            let turns = vec![
                NormalizedTurn {
                    session_id: "sess-grok-equal".to_owned(),
                    turn_index: 0,
                    prompt: Some("Compare Option A and Option B for selective capture.".to_owned()),
                    response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                    timestamp_ms: Some(same_ts),
                    response_timestamp_ms: None,
                    host: Some("grok".to_owned()),
                    modality: None,
                },
                NormalizedTurn {
                    session_id: "sess-grok-equal".to_owned(),
                    turn_index: 1,
                    prompt: Some("yes".to_owned()),
                    response: None,
                    timestamp_ms: Some(same_ts),
                    response_timestamp_ms: None,
                    host: Some("grok".to_owned()),
                    modality: None,
                },
            ];
            let opts = IngestOptions {
                prompts_only,
                ..Default::default()
            };
            let (prepared, _) = prepare_normalized_turns(
                turns,
                "grok",
                Visibility::Public,
                &opts,
                "root-pub",
                "bot-pub",
                "Peter Wei",
                None,
            );
            assert_eq!(prepared.len(), 3);
            assert_eq!(prepared[0].node.kind, NodeKind::TurnUser);
            assert_eq!(prepared[1].node.kind, NodeKind::TurnAssistant);
            assert_eq!(prepared[2].node.kind, NodeKind::TurnUser);
            assert_eq!(prepared[0].node.created_at, same_ts);
            assert_eq!(prepared[2].node.created_at, same_ts);
            assert!(
                prepared[1].node.created_at <= prepared[2].node.created_at,
                "prompts_only={prompts_only}: TurnAssistant ts ({}) must never exceed next TurnUser ts ({})",
                prepared[1].node.created_at,
                prepared[2].node.created_at
            );
            assert_eq!(prepared[1].node.created_at, same_ts);
        }
    }

    #[test]
    fn planner_response_and_jsonl_preserve_real_assistant_timestamp_between_turns() {
        let u0_ts = parse_iso8601_ms("2026-12-26T10:00:00Z").unwrap();
        let resp_ts = parse_iso8601_ms("2026-12-26T10:20:00Z").unwrap();
        let u1_ts = parse_iso8601_ms("2026-12-26T10:21:00Z").unwrap();
        assert_eq!(resp_ts - u0_ts, 20 * 60 * 1_000);
        assert_eq!(u1_ts - resp_ts, 60 * 1_000);

        let agy_jsonl = format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-12-26T10:00:00Z",
                "content": "<USER_REQUEST>\nCompare Option A and Option B.\n</USER_REQUEST>"
            }),
            json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-26T10:05:00Z",
                "content": "Checking the codebase first..."
            }),
            json!({
                "step_index": 2,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-26T10:20:00Z",
                "content": SUBSTANTIVE_PROPOSAL
            }),
            json!({
                "step_index": 3,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-12-26T10:21:00Z",
                "content": "<USER_REQUEST>\ngo with your rec\n</USER_REQUEST>"
            }),
        );
        let agy_turns = parse_turns(&agy_jsonl, "conv-long-work", true).unwrap();
        assert_eq!(agy_turns.len(), 2);
        assert_eq!(agy_turns[0].turn_index, 0);
        assert_eq!(agy_turns[0].timestamp_ms, Some(u0_ts));
        assert_eq!(agy_turns[0].response_timestamp_ms, Some(resp_ts));
        assert_eq!(agy_turns[1].turn_index, 3);
        assert_eq!(agy_turns[1].timestamp_ms, Some(u1_ts));

        let opts = IngestOptions {
            prompts_only: true,
            ..Default::default()
        };
        let (prepared, _) = prepare_normalized_turns(
            agy_turns,
            "antigravity",
            Visibility::Public,
            &opts,
            "root-pub",
            "bot-pub",
            "Peter Wei",
            None,
        );
        assert_eq!(prepared.len(), 3);
        assert_eq!(prepared[0].node.kind, NodeKind::TurnUser);
        assert_eq!(prepared[0].node.created_at, u0_ts);
        assert_eq!(prepared[1].node.kind, NodeKind::TurnAssistant);
        assert_eq!(prepared[1].node.created_at, resp_ts);
        assert_eq!(prepared[2].node.kind, NodeKind::TurnUser);
        assert_eq!(prepared[2].node.created_at, u1_ts);

        // JSONL turn records carrying `response_timestamp_ms` (from sync_all.py) also preserve it.
        let sync_jsonl = format!(
            "{}\n{}\n",
            json!({
                "session_id": "sess-sync",
                "turn_index": 0,
                "timestamp": u0_ts,
                "response_timestamp_ms": resp_ts,
                "host": "claude",
                "prompt": "Compare Option A and Option B.",
                "response": SUBSTANTIVE_PROPOSAL
            }),
            json!({
                "session_id": "sess-sync",
                "turn_index": 1,
                "timestamp": u1_ts,
                "host": "claude",
                "prompt": "yes"
            }),
        );
        let sync_turns = parse_turns(&sync_jsonl, "claude", true).unwrap();
        assert_eq!(sync_turns.len(), 2);
        assert_eq!(sync_turns[0].timestamp_ms, Some(u0_ts));
        assert_eq!(sync_turns[0].response_timestamp_ms, Some(resp_ts));
        let (sync_prepared, _) = prepare_normalized_turns(
            sync_turns,
            "claude",
            Visibility::Public,
            &opts,
            "root-pub",
            "bot-pub",
            "Peter Wei",
            None,
        );
        assert_eq!(sync_prepared.len(), 3);
        assert_eq!(sync_prepared[0].node.created_at, u0_ts);
        assert_eq!(sync_prepared[1].node.created_at, resp_ts);
        assert_eq!(sync_prepared[2].node.created_at, u1_ts);
    }

    #[test]
    fn turn_assistant_meta_json_and_jcs_id_are_identical_between_case_a_and_case_b() {
        let base_ts = 1_798_360_000_000i64;
        let resp_ts = 1_798_360_020_000i64;
        let next_ts = 1_798_360_040_000i64;

        let make_turns = |followup: &str| {
            vec![
                NormalizedTurn {
                    session_id: "sess-jcs-parity".to_owned(),
                    turn_index: 7,
                    prompt: Some("Compare Option A and Option B for selective capture.".to_owned()),
                    response: Some(SUBSTANTIVE_PROPOSAL.to_owned()),
                    timestamp_ms: Some(base_ts),
                    response_timestamp_ms: Some(resp_ts),
                    host: Some("antigravity".to_owned()),
                    modality: Some("voice".to_owned()),
                },
                NormalizedTurn {
                    session_id: "sess-jcs-parity".to_owned(),
                    turn_index: 8,
                    prompt: Some(followup.to_owned()),
                    response: None,
                    timestamp_ms: Some(next_ts),
                    response_timestamp_ms: None,
                    host: Some("antigravity".to_owned()),
                    modality: Some("voice".to_owned()),
                },
            ]
        };

        let opts = IngestOptions {
            prompts_only: true,
            ..Default::default()
        };
        let (case_a, _) = prepare_normalized_turns(
            make_turns("yes"),
            "antigravity",
            Visibility::Public,
            &opts,
            "root-pub",
            "bot-pub",
            "Peter Wei",
            None,
        );
        let (case_b, _) = prepare_normalized_turns(
            make_turns("yes, start with 1B text"),
            "antigravity",
            Visibility::Public,
            &opts,
            "root-pub",
            "bot-pub",
            "Peter Wei",
            None,
        );

        assert_eq!(case_a.len(), 3);
        assert_eq!(case_b.len(), 3);
        let asst_a = &case_a[1];
        let asst_b = &case_b[1];
        assert_eq!(asst_a.node.kind, NodeKind::TurnAssistant);
        assert_eq!(asst_b.node.kind, NodeKind::TurnAssistant);

        let meta_a_str = asst_a.node.meta_json.as_deref().unwrap();
        let meta_b_str = asst_b.node.meta_json.as_deref().unwrap();
        assert_eq!(
            meta_a_str, meta_b_str,
            "signed TurnAssistant meta_json must be identical between Case A and Case B"
        );
        let meta_a: Value = serde_json::from_str(meta_a_str).unwrap();
        assert!(meta_a.get("selective_capture_reason").is_none());
        assert_eq!(meta_a["session_id"], "sess-jcs-parity");
        assert_eq!(meta_a["turn_index"], 7);
        assert_eq!(meta_a["host"], "antigravity");
        assert_eq!(meta_a["modality"], "voice");

        let id_a = compute_node_id(&asst_a.node, AuthorRole::Bot, meta_a_str);
        let id_b = compute_node_id(&asst_b.node, AuthorRole::Bot, meta_b_str);
        assert_eq!(
            id_a, id_b,
            "TurnAssistant JCS content-addressed ID must stay 100% identical across Case A and Case B"
        );

        let lm_a: Value = serde_json::from_str(&asst_a.local_meta_json).unwrap();
        assert_eq!(lm_a["ui_state"], "canon");
        assert_eq!(lm_a["selective_capture_reason"], "micro_endorse");
        assert!(lm_a.get("context_only").is_none());

        let lm_b: Value = serde_json::from_str(&asst_b.local_meta_json).unwrap();
        assert_eq!(lm_b["ui_state"], "canon");
        assert_eq!(lm_b["context_only"], true);
        assert_eq!(lm_b["selective_capture_reason"], "dialogue_context");
    }
}
