//! Turn parsing, timestamp normalization, and `--prompts-only` selective decision preparation.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{json, Value};
use stet_vault::v8::credo_prompts::is_ops_polling_prompt;
use stet_vault::v8::posture::normalize_model_id;
use stet_vault::v8::{
    classify_micro_turn_stance, compact_assistant_proposal_excerpt, is_micro_prompt_text,
    is_substantive_assistant_proposal, now_ms, prompt_signal_class, NewNode, NodeKind,
    PreparedTurnNode, Visibility,
};

use super::sources::{
    extract_antigravity_user_request, extract_antigravity_voice_call_context,
    pair_voice_utterances, parse_antigravity_voice_chat_file,
};
use super::{
    IngestOptions, NormalizedTurn, DEFAULT_PROMPTS_ONLY_MIN_CHARS, INGEST_BASE_EPOCH_MS,
    MAX_PROMPT_QUOTE_CHARS, SELECTIVE_ASSISTANT_PROPOSAL_MAX_CHARS,
};

struct PendingRolePrompt {
    session_id: String,
    prompt: String,
    timestamp_ms: Option<i64>,
    host: Option<String>,
    modality: Option<String>,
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
    #[serde(default)]
    model: Option<String>,
    // Native Antigravity PreInvocation / Stop hook fields (camelCase protojson)
    #[serde(default, rename = "conversationId")]
    conversation_id: Option<String>,
    #[serde(default, rename = "lastUserInput")]
    last_user_input: Option<String>,
    #[serde(default, rename = "invocationNum")]
    invocation_num: Option<u64>,
    #[serde(default, rename = "hookEventName")]
    hook_event_name_camel: Option<String>,
    // Native Hermes / Codex / Claude Code / Cursor shell hook fields
    #[serde(default)]
    hook_event_name: Option<String>,
    #[serde(default, rename = "conversation_id")]
    conversation_id_snake: Option<String>,
    #[serde(default)]
    last_assistant_message: Option<String>,
    #[serde(default)]
    agent_id: Option<String>,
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

pub(super) fn parse_iso8601_ms(raw: &str) -> Option<i64> {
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

pub(super) fn parse_flexible_timestamp_ms(val: Option<&Value>) -> Option<i64> {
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

/// Strip optional Codex IDE / clipboard context wrappers so live `UserPromptSubmit` hook text
/// matches `sync_all.py`'s `harvest_codex` normalization and keeps keystroke effort ratios exact.
fn extract_codex_user_prompt(raw: &str) -> Option<String> {
    let mut txt = raw.trim();
    if txt.is_empty() {
        return None;
    }
    for hdr in ["## My request for Codex:", "## My request:"] {
        if let Some((_, tail)) = txt.split_once(hdr) {
            txt = tail.trim();
            break;
        }
    }
    if txt.starts_with("# Files mentioned by the user:") && txt.contains("\n\n") {
        let kept: Vec<&str> = txt
            .split("\n\n")
            .filter(|p| {
                !p.starts_with("# Files mentioned by the user:")
                    && !p.starts_with("## codex-clipboard-")
            })
            .collect();
        let joined = kept.join("\n\n");
        let trimmed = joined.trim();
        return if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        };
    }
    if txt.is_empty() {
        None
    } else {
        Some(txt.to_owned())
    }
}

pub(super) fn is_substantive_prompt(text: &str, min_chars: usize) -> bool {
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

pub(super) fn parse_turns(
    raw: &str,
    default_session: &str,
    allow_empty_hook: bool,
) -> Result<Vec<NormalizedTurn>, String> {
    parse_turns_with_options(raw, default_session, allow_empty_hook, true)
}

pub(super) fn parse_turns_with_options(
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
        let rec_model = rec
            .model
            .as_deref()
            .and_then(|m| normalize_model_id(m).ok())
            .filter(|m| m != "default");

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
                    model: None,
                });
            }
            continue;
        }

        // 2. Native shell hook JSON payloads with snake_case `hook_event_name`:
        //    - Codex / Claude Code (`UserPromptSubmit`, `Stop`, plus ignored lifecycle events)
        //    - Cursor (`beforeSubmitPrompt`)
        //    - Hermes (`pre_llm_call` / `post_llm_call`)
        if let Some(ref event_name) = rec.hook_event_name {
            let sess = rec
                .conversation_id_snake
                .as_deref()
                .or(rec.session_id.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default_session)
                .to_owned();
            let ev_low = event_name.trim().to_ascii_lowercase();
            let is_subagent = rec
                .agent_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());

            if matches!(
                ev_low.as_str(),
                "userpromptsubmit"
                    | "user_prompt_submit"
                    | "beforesubmitprompt"
                    | "before_submit_prompt"
            ) {
                if !is_subagent {
                    if let Some(prompt) = rec
                        .prompt
                        .as_deref()
                        .and_then(extract_codex_user_prompt)
                        .or_else(|| {
                            rec.extra
                                .as_ref()
                                .and_then(|e| e.get("user_message").and_then(Value::as_str))
                                .and_then(extract_codex_user_prompt)
                        })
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
                            host: rec.host,
                            modality: norm_modality,
                            model: None,
                        });
                    }
                }
                continue;
            }

            if ev_low == "stop" {
                if !is_subagent {
                    if let Some(reply) = rec
                        .last_assistant_message
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                    {
                        let idx = rec.turn_index.unwrap_or(auto_idx);
                        auto_idx = idx + 1;
                        let now_ts = ts_ms.unwrap_or_else(now_ms);
                        out.push(NormalizedTurn {
                            session_id: sess,
                            turn_index: idx,
                            prompt: None,
                            response: Some(reply),
                            timestamp_ms: Some(now_ts),
                            response_timestamp_ms: Some(resp_ts_ms.unwrap_or(now_ts)),
                            host: rec.host,
                            modality: norm_modality,
                            model: rec_model,
                        });
                    }
                }
                continue;
            }

            if matches!(ev_low.as_str(), "pre_llm_call" | "post_llm_call") || rec.extra.is_some() {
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
                let hook_model = rec_model.or_else(|| {
                    rec.extra
                        .as_ref()
                        .and_then(|e| e.get("model").and_then(Value::as_str))
                        .and_then(|m| normalize_model_id(m).ok())
                        .filter(|m| m != "default")
                });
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
                        model: hook_model,
                    });
                }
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
                        model: None,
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
                        if rec_model.is_some() {
                            last.model = rec_model;
                        }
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
                            model: rec_model,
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
                    model: None,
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
                model: rec_model,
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
                        model: None,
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
                        model: rec_model,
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
                        model: rec_model,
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
            model: None,
        });
    }

    if out.is_empty() && !allow_empty_hook {
        return Err("no non-empty turns found to ingest".into());
    }
    Ok(out)
}

fn turn_session_key(turn: &NormalizedTurn) -> String {
    if turn.modality.as_deref() == Some("voice") {
        format!("{}:voice", turn.session_id)
    } else {
        turn.session_id.clone()
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_normalized_turns(
    turns: Vec<NormalizedTurn>,
    source_ref: &str,
    visibility: Visibility,
    options: &IngestOptions,
    root_pubkey: &str,
    bot_pubkey: &str,
    author_label: &str,
    fallback_host: Option<&str>,
) -> (Vec<PreparedTurnNode>, usize) {
    prepare_normalized_turns_with_models(
        turns,
        source_ref,
        visibility,
        options,
        root_pubkey,
        bot_pubkey,
        &HashMap::new(),
        author_label,
        fallback_host,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_normalized_turns_with_models(
    turns: Vec<NormalizedTurn>,
    source_ref: &str,
    visibility: Visibility,
    options: &IngestOptions,
    root_pubkey: &str,
    bot_pubkey: &str,
    model_bots: &HashMap<String, (String, String)>,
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
            reason: &'static str,
            compacted: String,
        },
    }

    let mut selective_capture: Vec<Option<SelectiveAssistantCapture>> = vec![None; turns.len()];
    let mut micro_turn_stance: Vec<Option<&'static str>> = vec![None; turns.len()];
    for i in 0..turns.len() {
        let Some(ref resp) = turns[i].response else {
            continue;
        };
        if !is_substantive_assistant_proposal(resp) {
            continue;
        }
        let next_idx_opt = next_in_session[i];
        let next_prompt_opt = next_idx_opt.and_then(|ni| turns[ni].prompt.as_deref());

        if let (Some(next_idx), Some(next_prompt)) = (next_idx_opt, next_prompt_opt) {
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
                continue;
            }
        }

        if options.prompts_only {
            let next_is_substantive = next_prompt_opt.is_some_and(|next_prompt| {
                !is_ops_polling_prompt(next_prompt) && is_substantive_prompt(next_prompt, min_chars)
            });
            let self_prompt_is_substantive = turns[i]
                .prompt
                .as_deref()
                .is_some_and(|p| !is_ops_polling_prompt(p) && is_substantive_prompt(p, min_chars));
            let is_trailing = next_prompt_opt.is_none();
            let capture_reason = if next_is_substantive {
                Some("dialogue_context")
            } else if is_trailing && (turns[i].prompt.is_none() || self_prompt_is_substantive) {
                Some("trailing_context")
            } else if self_prompt_is_substantive {
                Some("dialogue_context")
            } else {
                None
            };
            if let Some(reason) = capture_reason {
                let compacted = compact_assistant_proposal_excerpt(
                    resp,
                    SELECTIVE_ASSISTANT_PROPOSAL_MAX_CHARS,
                );
                if !compacted.trim().is_empty() {
                    selective_capture[i] =
                        Some(SelectiveAssistantCapture::DialogueContext { reason, compacted });
                }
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
                SelectiveAssistantCapture::DialogueContext { reason, compacted } => {
                    (compacted, Some(reason.to_owned()), true)
                }
            })
        };

        if let Some((resp_text, selective_reason, is_context_only)) = response_to_emit {
            let norm_model = turn
                .model
                .as_deref()
                .and_then(|m| normalize_model_id(m).ok())
                .filter(|m| m != "default");
            let (asst_author_pubkey, asst_prov_label) = norm_model
                .as_deref()
                .and_then(|m| model_bots.get(m))
                .map(|(pk, lbl)| (pk.as_str(), lbl.as_str()))
                .unwrap_or((bot_pubkey, "stet-ingest"));
            let mut meta_obj = json!({
                "source_ref": source_ref,
                "session_id": turn.session_id,
                "turn_index": turn.turn_index,
                "provenance_role": "bot",
                "provenance_label": asst_prov_label,
                "provenance_source": "actor_signature",
            });
            if let Some(ref model_id) = norm_model {
                meta_obj["model"] = json!(model_id);
            }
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
                    author_pubkey: asst_author_pubkey.to_owned(),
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
