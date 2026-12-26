//! `stet ingest` — deterministic, idempotent RFC 8785 JCS content-addressed ingestion for harness
//! turns, Markdown documents, and raw text streams.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use stet_vault::v8::{
    extract_inline_quote_attribution, extract_markdown_authored_at_ms, extract_markdown_provenance,
    extract_mermaid_flowchart_block, is_credo_frontmatter, is_micro_prompt_text, now_ms,
    parse_mermaid_credo, prompt_signal_class, read_hermes_user_prompts_readonly, AuthorRole,
    NewNode, NodeKind, PreparedTurnNode, QuoteProvenance, Vault, Visibility,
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
                out.push(NormalizedTurn {
                    session_id: sess,
                    turn_index: idx,
                    prompt: user_msg,
                    response: assistant_resp,
                    timestamp_ms: Some(ts_ms.unwrap_or_else(now_ms)),
                    host: Some("hermes".to_owned()),
                    modality: norm_modality,
                });
            }
            continue;
        }

        // 3. Antigravity transcript.jsonl entry (`USER_INPUT` + `<voice_call_context>` `SYSTEM_MESSAGE`)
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
                        host: Some("antigravity".to_owned()),
                        modality: norm_modality,
                    });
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
                    host: prev.host,
                    modality: prev.modality,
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
                timestamp_ms: ts_ms,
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
    let min_chars = options.min_chars.unwrap_or(if options.prompts_only {
        DEFAULT_PROMPTS_ONLY_MIN_CHARS
    } else {
        0
    });
    let author_label = options
        .provenance_override
        .as_ref()
        .map(|(_, l)| l.clone())
        .unwrap_or_else(|| "Peter Wei".to_owned());

    let mut prepared: Vec<PreparedTurnNode> = Vec::with_capacity(turns.len() * 2);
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
    for turn in turns {
        let base_ts = turn.timestamp_ms.unwrap_or_else(|| {
            if options.hook_mode {
                now_ms()
            } else {
                INGEST_BASE_EPOCH_MS + (turn.turn_index as i64) * 2
            }
        });
        let effective_host = turn.host.clone().or_else(|| {
            if options.hook_mode {
                fallback_host.clone()
            } else {
                None
            }
        });
        let is_voice = turn.modality.as_deref() == Some("voice");
        let session_key = if is_voice {
            format!("{}:voice", turn.session_id)
        } else {
            turn.session_id.clone()
        };

        if let Some(prompt_text) = turn.prompt {
            if options.prompts_only && !is_substantive_prompt(&prompt_text, min_chars) {
                report.filtered_noise += 1;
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
                let local_meta_json = json!({
                    "ui_state": "canon",
                    "prompt_signal": prompt_signal,
                })
                .to_string();
                prepared.push(PreparedTurnNode {
                    node: NewNode {
                        id: String::new(),
                        kind: NodeKind::TurnUser,
                        author_pubkey: root.pubkey.clone(),
                        parent_id: None,
                        span: None,
                        content: prompt_text,
                        visibility,
                        publish_after: None,
                        heads: vec![],
                        meta_json: Some(meta_obj.to_string()),
                        created_at: base_ts,
                    },
                    local_meta_json,
                    replies_to_prev_in_session: !options.prompts_only,
                    session_key: session_key.clone(),
                });
            }
        }

        if !options.prompts_only {
            if let Some(resp_text) = turn.response {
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
                if let Some(ref h) = turn.host {
                    meta_obj["host"] = json!(h);
                }
                prepared.push(PreparedTurnNode {
                    node: NewNode {
                        id: String::new(),
                        kind: NodeKind::TurnAssistant,
                        author_pubkey: bot.pubkey.clone(),
                        parent_id: None,
                        span: None,
                        content: resp_text,
                        visibility,
                        publish_after: None,
                        heads: vec![],
                        meta_json: Some(meta_obj.to_string()),
                        created_at: base_ts + 1,
                    },
                    local_meta_json: r#"{"ui_state":"canon"}"#.to_owned(),
                    replies_to_prev_in_session: true,
                    session_key,
                });
            }
        }
    }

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
                let rows = read_hermes_user_prompts_readonly(&db_path)
                    .map_err(|e| format!("failed to read Hermes prompts: {e}"))?;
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
                let turns: Vec<NormalizedTurn> = rows
                    .into_iter()
                    .enumerate()
                    .map(|(idx, r)| NormalizedTurn {
                        session_id: r.session_id,
                        turn_index: idx,
                        prompt: Some(r.content),
                        response: None,
                        timestamp_ms: Some(r.timestamp_ms),
                        host: Some("hermes".to_owned()),
                        modality: None,
                    })
                    .collect();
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
        extract_antigravity_voice_call_context, is_substantive_prompt,
        parse_antigravity_voice_chat_file, parse_iso8601_ms, parse_turns, prompt_signal_class,
        DEFAULT_PROMPTS_ONLY_MIN_CHARS,
    };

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
}
