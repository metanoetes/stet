//! Antigravity transcript/voice-chat and Hermes SQLite source collectors & parsers.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;
use serde_json::Value;
use stet_vault::v8::posture::normalize_model_id;
use stet_vault::v8::read_hermes_user_prompts_readonly;

use super::turns::{parse_flexible_timestamp_ms, parse_iso8601_ms};
use super::NormalizedTurn;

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

pub(super) fn extract_antigravity_user_request(raw: &str) -> Option<String> {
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

pub(super) fn pair_voice_utterances(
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
                    model: None,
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
                model: None,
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
                model: None,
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
            model: None,
        });
    }

    out
}

pub(super) fn parse_antigravity_voice_chat_file(
    raw: &str,
    session_id: &str,
) -> Option<Vec<NormalizedTurn>> {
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
pub(super) fn extract_antigravity_voice_call_context(
    raw: &str,
) -> Vec<(bool, String, Option<i64>)> {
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

pub(super) fn collect_antigravity_transcripts(root: &Path, out: &mut Vec<(String, PathBuf)>) {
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

pub(super) fn collect_antigravity_voice_chats(root: &Path, out: &mut Vec<(String, PathBuf)>) {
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
pub(super) struct HermesMessageRow {
    pub(super) session_id: String,
    pub(super) role: String,
    pub(super) content: String,
    #[serde(default)]
    pub(super) timestamp: Option<Value>,
    #[serde(default)]
    pub(super) model: Option<String>,
}

pub(super) fn pair_hermes_message_rows(rows: Vec<HermesMessageRow>) -> Vec<NormalizedTurn> {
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
        let row_model = row
            .model
            .as_deref()
            .and_then(|m| normalize_model_id(m).ok())
            .filter(|m| m != "default");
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
                    model: None,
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
                    if row_model.is_some() {
                        turns[tidx].model = row_model;
                    }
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
                        model: row_model,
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
pub(super) fn read_hermes_turns_readonly(db_path: &Path) -> Result<Vec<NormalizedTurn>, String> {
    if !db_path.is_file() {
        return Err(format!(
            "Hermes state database not found at {}",
            db_path.display()
        ));
    }
    const HERMES_SQL_WITH_MODEL: &str = "\
        SELECT m.session_id, m.role, m.content, m.timestamp, s.model \
        FROM messages m \
        LEFT JOIN sessions s ON s.id = m.session_id \
        WHERE COALESCE(m.active, 1) = 1 \
          AND m.content IS NOT NULL \
          AND length(trim(m.content)) > 0 \
          AND ( \
            m.role = 'user' \
            OR ( \
              m.role = 'assistant' \
              AND ( \
                m.tool_calls IS NULL \
                OR trim(m.tool_calls) IN ('', '[]', 'null') \
                OR length(trim(m.content)) >= 120 \
              ) \
            ) \
          ) \
        ORDER BY m.timestamp ASC, m.id ASC";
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

    if let Some(rows) = query_hermes_messages_sqlite_cli(db_path, HERMES_SQL_WITH_MODEL)
        .or_else(|| query_hermes_messages_sqlite_cli(db_path, HERMES_SQL_WITH_TOOLS))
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
            model: None,
        })
        .collect())
}
