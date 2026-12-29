//! Portable, privacy-first keystroke-timing burst staging (`stet.trace.v1`) for cross-host
//! prompt capture (Antigravity, Hermes, Terminal, Cursor, Obsidian, browsers).
//!
//! Privacy invariant: [`SensorKeyEvent`] NEVER records typed characters or text — only anonymous
//! timing categories (`insert`, `delete`, `paste`, `undo`, `submit`) and the normalized host app.
//! Bursts are compiled into a zero-knowledge `stet.trace.v1` [`TraceCommitment`] inside encrypted
//! SQLCipher (`v8_staged_prompt_traces`, 5-minute TTL) and consumed once when the host's prompt
//! hook commits the signed `TurnUser` node.

use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::StoreError;

use super::schema::sha256_hex;
use super::trace::{TraceCommitment, TraceLeaf};
use super::{now_ms, Vault};

const STAGED_SENSOR_TTL_MS: i64 = 5 * 60 * 1_000;
const MATCH_LOOKBACK_MS: i64 = 30_000;
const MATCH_LOOKAHEAD_MS: i64 = 5_000;
const MAX_STAGED_SENSOR_ROWS: i64 = 64;
/// Pause boundary (8.2 seconds) separating keystroke bursts and driving throttled checkpoints.
pub const BURST_PAUSE_US: u64 = 8_200_000;
/// Lossless keystroke floor: any non-empty genuinely typed burst (`>= 1` char, `paste_ratio <= 0.50`)
/// qualifies for a `stet.trace.v1` commitment, while bare `Enter` presses with 0 keys never stage.
const MIN_SENSOR_TYPED_CHARS: u32 = 1;
const MAX_SENSOR_PASTE_RATIO: f64 = 0.50;
const MIN_SENSOR_DELETED_CHARS: u32 = 1;

const STAGED_SENSOR_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS v8_staged_prompt_traces (
  id                   TEXT PRIMARY KEY CHECK (length(id) > 0),
  host_app             TEXT NOT NULL,
  submitted_at_ms      INTEGER NOT NULL CHECK (submitted_at_ms >= 0),
  typed_chars          INTEGER NOT NULL CHECK (typed_chars >= 0),
  paste_chars          INTEGER NOT NULL CHECK (paste_chars >= 0),
  deleted_chars        INTEGER NOT NULL CHECK (deleted_chars >= 0),
  undo_count           INTEGER NOT NULL CHECK (undo_count >= 0),
  burst_count          INTEGER NOT NULL CHECK (burst_count >= 0),
  high_friction_bursts INTEGER NOT NULL CHECK (high_friction_bursts >= 0),
  flight_mean_ms       INTEGER NOT NULL CHECK (flight_mean_ms >= 0),
  paste_ratio          REAL NOT NULL CHECK (paste_ratio >= 0.0 AND paste_ratio <= 1.0),
  trace_root_hash      TEXT NOT NULL CHECK (length(trace_root_hash) = 64),
  commitment_json      TEXT NOT NULL CHECK (json_valid(commitment_json)),
  created_at           INTEGER NOT NULL CHECK (created_at >= 0)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_staged_sensor_submitted
  ON v8_staged_prompt_traces(submitted_at_ms DESC);
"#;

/// Anonymous keystroke category emitted by any OS or editor timing sensor (never carries letters).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensorKeyKind {
    Insert,
    Delete,
    Paste,
    Undo,
    Submit,
}

fn default_one() -> u32 {
    1
}

/// One portable, character-free keystroke timing event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SensorKeyEvent {
    /// Monotonic or epoch timestamp in microseconds.
    pub t_us: u64,
    pub kind: SensorKeyKind,
    #[serde(default = "default_one")]
    pub chars: u32,
    #[serde(default)]
    pub app: String,
}

/// Request to evaluate and stage one completed or burst-checkpointed prompt-typing session into SQLCipher.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageSensorBurstRequest {
    #[serde(default)]
    pub host_app: String,
    #[serde(default)]
    pub submitted_at_ms: Option<i64>,
    pub events: Vec<SensorKeyEvent>,
    /// Optional per-prompt session identifier used to upsert burst-idle checkpoints in-place when
    /// subsequent bursts or final `Submit` complete the same prompt.
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Result of evaluating and optionally staging a sensor prompt burst.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StageSensorBurstOutcome {
    pub staged: bool,
    pub qualifies_for_trace: bool,
    pub host_app: String,
    pub submitted_at_ms: i64,
    pub typed_chars: u32,
    pub paste_chars: u32,
    pub deleted_chars: u32,
    pub undo_count: u32,
    pub burst_count: u32,
    pub high_friction_bursts: u32,
    pub flight_mean_ms: u32,
    pub paste_ratio: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_commitment: Option<TraceCommitment>,
}

/// One staged trace consumed atomically when a matching `TurnUser` prompt arrives.
#[derive(Clone, Debug, PartialEq)]
pub struct ConsumedSensorTrace {
    pub host_app: String,
    pub typed_chars: u32,
    pub deleted_chars: u32,
    pub flight_mean_ms: u32,
    pub high_friction_bursts: u32,
    pub commitment: TraceCommitment,
}

/// Normalize a macOS/Windows/Linux focused application name into a canonical Stet host tag.
pub fn normalize_sensor_host_app(raw: &str) -> String {
    let low = raw.trim().to_ascii_lowercase();
    if low.is_empty() || low == "any" || low == "*" {
        return "any".to_owned();
    }
    if low.contains("antigravity") || low.contains("agy") {
        return "antigravity".to_owned();
    }
    if low.contains("hermes") {
        return "hermes".to_owned();
    }
    if low.contains("cursor") {
        return "cursor".to_owned();
    }
    if low.contains("claude") {
        return "claude-code".to_owned();
    }
    if low.contains("codex") {
        return "codex".to_owned();
    }
    if low.contains("gemini") {
        return "gemini".to_owned();
    }
    if low.contains("dsh") || low.contains("deepseek") {
        return "dsh".to_owned();
    }
    if low.contains("obsidian") {
        return "obsidian".to_owned();
    }
    if low.contains("terminal")
        || low.contains("iterm")
        || low.contains("ghostty")
        || low.contains("warp")
        || low.contains("alacritty")
        || low.contains("wezterm")
        || low.contains("kitty")
        || low.contains("tmux")
    {
        return "terminal".to_owned();
    }
    low
}

/// Check whether a staged trace's `host_app` is compatible with a prompt's `host` tag.
pub fn sensor_host_matches(staged_host: &str, prompt_host: Option<&str>) -> bool {
    let staged = normalize_sensor_host_app(staged_host);
    if staged == "any" {
        return true;
    }
    let Some(prompt_raw) = prompt_host.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let prompt = normalize_sensor_host_app(prompt_raw);
    if staged == prompt {
        return true;
    }
    // Terminal-hosted agents (Hermes CLI/TUI, Claude Code, Codex, Gemini CLI, Antigravity CLI)
    // run inside Terminal / iTerm2 / Ghostty / Warp.
    staged == "terminal"
        && matches!(
            prompt.as_str(),
            "hermes" | "claude-code" | "codex" | "gemini" | "antigravity"
        )
}

#[derive(Default)]
struct SensorBurstBucket {
    t_start_us: u64,
    t_end_us: u64,
    typed_chars: u32,
    paste_chars: u32,
    deleted_chars: u32,
    undo_count: u32,
}

impl SensorBurstBucket {
    fn is_high_friction(&self) -> bool {
        self.undo_count >= 1
            || (self.deleted_chars >= 6
                && self.deleted_chars.saturating_mul(3) >= self.typed_chars.max(1))
    }

    fn is_revision(&self) -> bool {
        self.deleted_chars >= 3 || self.undo_count >= 1
    }
}

/// Pure, deterministic burst segmentation + `stet.trace.v1` commitment builder over anonymous
/// [`SensorKeyEvent`]s.
pub fn evaluate_sensor_burst(
    host_app: &str,
    submitted_at_ms: i64,
    events: &[SensorKeyEvent],
) -> Result<StageSensorBurstOutcome, StoreError> {
    let normalized_host = normalize_sensor_host_app(host_app);
    let mut ordered: Vec<&SensorKeyEvent> = events
        .iter()
        .filter(|e| e.kind != SensorKeyKind::Submit)
        .collect();
    ordered.sort_by_key(|e| e.t_us);

    if ordered.is_empty() {
        return Ok(StageSensorBurstOutcome {
            staged: false,
            qualifies_for_trace: false,
            host_app: normalized_host,
            submitted_at_ms,
            typed_chars: 0,
            paste_chars: 0,
            deleted_chars: 0,
            undo_count: 0,
            burst_count: 0,
            high_friction_bursts: 0,
            flight_mean_ms: 0,
            paste_ratio: 0.0,
            trace_commitment: None,
        });
    }

    let mut buckets: Vec<SensorBurstBucket> = Vec::new();
    let mut flight_sum_us: u128 = 0;
    let mut flight_count: u64 = 0;
    let mut prev_ts: Option<u64> = None;

    for ev in &ordered {
        let chars = ev.chars.max(1);
        let start_new = match prev_ts {
            None => true,
            Some(p) => ev.t_us.saturating_sub(p) >= BURST_PAUSE_US,
        };
        if let Some(p) = prev_ts {
            let dt = ev.t_us.saturating_sub(p);
            if dt > 0 && dt < BURST_PAUSE_US {
                flight_sum_us += u128::from(dt);
                flight_count += 1;
            }
        }
        prev_ts = Some(ev.t_us);

        if start_new || buckets.is_empty() {
            buckets.push(SensorBurstBucket {
                t_start_us: ev.t_us,
                t_end_us: ev.t_us,
                ..SensorBurstBucket::default()
            });
        }
        let cur = buckets.last_mut().expect("non-empty buckets");
        cur.t_end_us = ev.t_us;
        match ev.kind {
            SensorKeyKind::Insert => cur.typed_chars = cur.typed_chars.saturating_add(chars),
            SensorKeyKind::Delete => cur.deleted_chars = cur.deleted_chars.saturating_add(chars),
            SensorKeyKind::Paste => cur.paste_chars = cur.paste_chars.saturating_add(chars),
            SensorKeyKind::Undo => cur.undo_count = cur.undo_count.saturating_add(1),
            SensorKeyKind::Submit => {}
        }
    }

    let typed_chars: u32 = buckets.iter().map(|b| b.typed_chars).sum();
    let paste_chars: u32 = buckets.iter().map(|b| b.paste_chars).sum();
    let deleted_chars: u32 = buckets.iter().map(|b| b.deleted_chars).sum();
    let undo_count: u32 = buckets.iter().map(|b| b.undo_count).sum();
    let high_friction_bursts = buckets.iter().filter(|b| b.is_high_friction()).count() as u32;
    let revision_bursts = buckets.iter().filter(|b| b.is_revision()).count() as u32;
    let total_input = u64::from(typed_chars) + u64::from(paste_chars);
    let paste_ratio = if total_input == 0 {
        0.0
    } else {
        TraceCommitment::round_paste_ratio(
            (f64::from(paste_chars) / total_input as f64).clamp(0.0, 1.0),
        )
    };
    let flight_mean_ms = if flight_count == 0 {
        0
    } else {
        ((flight_sum_us / u128::from(flight_count)) / 1_000).min(u128::from(u32::MAX)) as u32
    };

    let qualifies = paste_ratio <= MAX_SENSOR_PASTE_RATIO
        && (typed_chars >= MIN_SENSOR_TYPED_CHARS
            || deleted_chars >= MIN_SENSOR_DELETED_CHARS
            || undo_count >= 1
            || high_friction_bursts >= 1);

    if !qualifies {
        return Ok(StageSensorBurstOutcome {
            staged: false,
            qualifies_for_trace: false,
            host_app: normalized_host,
            submitted_at_ms,
            typed_chars,
            paste_chars,
            deleted_chars,
            undo_count,
            burst_count: buckets.len() as u32,
            high_friction_bursts,
            flight_mean_ms,
            paste_ratio,
            trace_commitment: None,
        });
    }

    let max_us = buckets.last().map(|b| b.t_end_us).unwrap_or(0);
    let min_us = buckets.first().map(|b| b.t_start_us).unwrap_or(0);
    let span_ms = ((max_us.saturating_sub(min_us)) / 1_000) as i64;
    let base_ms = submitted_at_ms.saturating_sub(span_ms).max(1);

    let mut leaves = Vec::with_capacity(buckets.len());
    let mut next_seq: u64 = 0;
    for (idx, b) in buckets.iter().enumerate() {
        let offset_ms = ((b.t_end_us.saturating_sub(min_us)) / 1_000) as i64;
        let ts_ms = base_ms + offset_ms;
        if b.typed_chars > 0 && b.paste_chars > 0 {
            let typed_seed = format!(
                "sensor:{}:{idx}:typed:{}:{}:{}",
                normalized_host, b.t_end_us, b.typed_chars, b.deleted_chars
            );
            leaves.push(TraceLeaf {
                seq: next_seq,
                timestamp_ms: ts_ms,
                chars_inserted: b.typed_chars,
                chars_deleted: b.deleted_chars,
                pasted: false,
                head_hash: sha256_hex(typed_seed.as_bytes()),
            });
            next_seq += 1;

            let pasted_seed = format!(
                "sensor:{}:{idx}:pasted:{}:{}:0",
                normalized_host, b.t_end_us, b.paste_chars
            );
            leaves.push(TraceLeaf {
                seq: next_seq,
                timestamp_ms: ts_ms,
                chars_inserted: b.paste_chars,
                chars_deleted: 0,
                pasted: true,
                head_hash: sha256_hex(pasted_seed.as_bytes()),
            });
            next_seq += 1;
        } else {
            let inserted = b.typed_chars.saturating_add(b.paste_chars);
            let pasted = b.paste_chars > 0 && b.typed_chars == 0;
            let seed = format!(
                "sensor:{}:{idx}:{}:{}:{}:{}",
                normalized_host, b.t_end_us, b.typed_chars, b.paste_chars, b.deleted_chars
            );
            leaves.push(TraceLeaf {
                seq: next_seq,
                timestamp_ms: ts_ms,
                chars_inserted: inserted,
                chars_deleted: b.deleted_chars,
                pasted,
                head_hash: sha256_hex(seed.as_bytes()),
            });
            next_seq += 1;
        }
    }
    let commitment = TraceCommitment::from_leaves(&leaves, revision_bursts)?;

    Ok(StageSensorBurstOutcome {
        staged: false,
        qualifies_for_trace: true,
        host_app: normalized_host,
        submitted_at_ms,
        typed_chars,
        paste_chars,
        deleted_chars,
        undo_count,
        burst_count: buckets.len() as u32,
        high_friction_bursts,
        flight_mean_ms,
        paste_ratio,
        trace_commitment: Some(commitment),
    })
}

fn ensure_staged_sensor_table(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute_batch(STAGED_SENSOR_DDL)?;
    Ok(())
}

fn staged_sensor_table_exists(conn: &rusqlite::Connection) -> Result<bool, StoreError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'v8_staged_prompt_traces'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

/// Atomically match and consume at most one staged OS/stdin sensor trace for an incoming human
/// `TurnUser` prompt inside the same SQLCipher write transaction.
pub(crate) fn consume_matching_sensor_trace_in_tx(
    tx: &Transaction<'_>,
    prompt_host: Option<&str>,
    prompt_created_at_ms: i64,
    prompt_chars: usize,
) -> Result<Option<ConsumedSensorTrace>, StoreError> {
    if !staged_sensor_table_exists(tx)? {
        return Ok(None);
    }
    let now = now_ms();
    let expiry = now.saturating_sub(STAGED_SENSOR_TTL_MS);
    tx.execute(
        "DELETE FROM v8_staged_prompt_traces WHERE submitted_at_ms < ?1",
        params![expiry],
    )?;

    let min_ts = prompt_created_at_ms.saturating_sub(MATCH_LOOKBACK_MS);
    let max_ts = prompt_created_at_ms.saturating_add(MATCH_LOOKAHEAD_MS);

    let mut stmt = tx.prepare(
        "SELECT id, host_app, typed_chars, deleted_chars, flight_mean_ms, \
                high_friction_bursts, commitment_json \
         FROM v8_staged_prompt_traces \
         WHERE submitted_at_ms >= ?1 AND submitted_at_ms <= ?2 \
         ORDER BY submitted_at_ms DESC, created_at DESC LIMIT 16",
    )?;
    let candidates: Vec<(String, String, u32, u32, u32, u32, String)> = stmt
        .query_map(params![min_ts, max_ts], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, u32>(2)?,
                r.get::<_, u32>(3)?,
                r.get::<_, u32>(4)?,
                r.get::<_, u32>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);

    for (id, host_app, typed_chars, deleted_chars, flight_mean_ms, high_friction_bursts, c_json) in
        candidates
    {
        if !sensor_host_matches(&host_app, prompt_host) {
            continue;
        }
        // Guard against mouse-pasted mega-prompts falsely claiming a brief typing trace:
        // if the prompt is >= 60 chars, require at least 25% of its length in typed/edited keystrokes.
        let effort_chars = (typed_chars as usize).saturating_add(deleted_chars as usize);
        if prompt_chars >= 60 && effort_chars.saturating_mul(4) < prompt_chars {
            continue;
        }
        let Ok(commitment) = serde_json::from_str::<TraceCommitment>(&c_json) else {
            continue;
        };
        if !commitment.is_valid() {
            continue;
        }
        tx.execute(
            "DELETE FROM v8_staged_prompt_traces WHERE id = ?1",
            params![id],
        )?;
        return Ok(Some(ConsumedSensorTrace {
            host_app,
            typed_chars,
            deleted_chars,
            flight_mean_ms,
            high_friction_bursts,
            commitment,
        }));
    }

    Ok(None)
}

/// Embed a consumed [`ConsumedSensorTrace`] into a `TurnUser` node's `meta_json` before signing.
pub(crate) fn attach_sensor_trace_to_meta_json(
    existing_meta: Option<&str>,
    consumed: &ConsumedSensorTrace,
) -> Result<String, StoreError> {
    let mut obj = match existing_meta {
        Some(raw) => serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default(),
        None => serde_json::Map::new(),
    };
    obj.insert(
        "trace".to_owned(),
        serde_json::to_value(&consumed.commitment)
            .map_err(|e| StoreError::Internal(e.to_string()))?,
    );
    obj.insert(
        "trace_root_hash".to_owned(),
        Value::String(consumed.commitment.trace_root_hash.clone()),
    );
    obj.insert(
        "trace_modality".to_owned(),
        Value::String("os_timing_sensor".to_owned()),
    );
    obj.insert(
        "trace_stats".to_owned(),
        json!({
            "host_app": consumed.host_app,
            "typed_chars": consumed.typed_chars,
            "deleted_chars": consumed.deleted_chars,
            "flight_mean_ms": consumed.flight_mean_ms,
            "high_friction_bursts": consumed.high_friction_bursts,
        }),
    );
    Ok(Value::Object(obj).to_string())
}

impl Vault {
    /// Evaluate a character-free timing burst from `stet sensor` (native OS or `--backend stdin`)
    /// and persist its `stet.trace.v1` commitment into the short-TTL SQLCipher staging ring so the
    /// next matching prompt hook stamps the `TurnUser` node as `human_traced`.
    pub fn stage_sensor_burst(
        &self,
        request: StageSensorBurstRequest,
    ) -> Result<StageSensorBurstOutcome, StoreError> {
        let now = now_ms();
        let submitted_at = request.submitted_at_ms.unwrap_or(now).max(0);
        let mut outcome = evaluate_sensor_burst(&request.host_app, submitted_at, &request.events)?;
        let Some(ref commitment) = outcome.trace_commitment else {
            return Ok(outcome);
        };
        let commitment_json =
            serde_json::to_string(commitment).map_err(|e| StoreError::Internal(e.to_string()))?;
        let id = match request
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(sid) => {
                sha256_hex(format!("staged_sensor_session:{}:{sid}", outcome.host_app).as_bytes())
            }
            None => sha256_hex(
                format!(
                    "staged_sensor:{}:{}:{}",
                    outcome.host_app, outcome.submitted_at_ms, commitment.trace_root_hash
                )
                .as_bytes(),
            ),
        };
        let host_app = outcome.host_app.clone();
        let typed_chars = outcome.typed_chars;
        let paste_chars = outcome.paste_chars;
        let deleted_chars = outcome.deleted_chars;
        let undo_count = outcome.undo_count;
        let burst_count = outcome.burst_count;
        let high_friction_bursts = outcome.high_friction_bursts;
        let flight_mean_ms = outcome.flight_mean_ms;
        let paste_ratio = outcome.paste_ratio;
        let trace_root_hash = commitment.trace_root_hash.clone();

        self.writer.write(move |tx| {
            ensure_staged_sensor_table(tx)?;
            let expiry = now.saturating_sub(STAGED_SENSOR_TTL_MS);
            tx.execute(
                "DELETE FROM v8_staged_prompt_traces WHERE submitted_at_ms < ?1",
                params![expiry],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO v8_staged_prompt_traces(\
                    id, host_app, submitted_at_ms, typed_chars, paste_chars, deleted_chars, \
                    undo_count, burst_count, high_friction_bursts, flight_mean_ms, paste_ratio, \
                    trace_root_hash, commitment_json, created_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    id,
                    host_app,
                    submitted_at,
                    typed_chars,
                    paste_chars,
                    deleted_chars,
                    undo_count,
                    burst_count,
                    high_friction_bursts,
                    flight_mean_ms,
                    paste_ratio,
                    trace_root_hash,
                    commitment_json,
                    now,
                ],
            )?;
            // Cap table rows so stale bursts never accumulate.
            tx.execute(
                "DELETE FROM v8_staged_prompt_traces \
                 WHERE id NOT IN (\
                   SELECT id FROM v8_staged_prompt_traces \
                   ORDER BY submitted_at_ms DESC, created_at DESC LIMIT ?1\
                 )",
                params![MAX_STAGED_SENSOR_ROWS],
            )?;
            Ok(())
        })?;
        outcome.staged = true;
        Ok(outcome)
    }

    /// Count currently active (unexpired) staged prompt traces waiting for hook consumption.
    pub fn staged_sensor_trace_count(&self) -> Result<usize, StoreError> {
        let cutoff = now_ms().saturating_sub(STAGED_SENSOR_TTL_MS);
        self.read_only(move |conn| {
            if !staged_sensor_table_exists(conn)? {
                return Ok(0);
            }
            let cnt: i64 = conn.query_row(
                "SELECT COUNT(*) FROM v8_staged_prompt_traces WHERE submitted_at_ms >= ?1",
                params![cutoff],
                |r| r.get(0),
            )?;
            Ok(cnt.max(0) as usize)
        })
    }
}
