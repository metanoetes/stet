//! Portable, privacy-first keystroke-timing & L0 biometric burst staging (`stet.trace.v1` +
//! `stet.burst.v1`) for cross-host prompt capture across all harnesses (Antigravity, Codex,
//! Claude Code, Cursor, Hermes, ZCode, Grok, Obsidian, Terminal, DSH).
//!
//! Privacy invariant: [`SensorKeyEvent`] NEVER records typed characters, text, or raw keycodes —
//! only anonymous timing categories (`insert`, `delete`, `paste`, `undo`, `redo`, `key_up`,
//! `submit`), an optional ephemeral held-key slot (`0..=31`, valid only while a key is held down),
//! and the normalized host app.
//!
//! Bursts are compiled into a zero-knowledge `stet.trace.v1` [`TraceCommitment`] plus full
//! `docs/TRACE_SCHEMA.md` §5 biometric summaries (`dwell`, signed `flight`, `rollover_rate`,
//! `rhythm_breaks`, `stall_gaps`, `max_gap_us`, `undo_redo_oscillations`, `posture`) inside
//! encrypted SQLCipher (`v8_staged_prompt_traces`, 15-minute TTL) and consumed once when the
//! host's prompt hook (or autosync backfill) commits the signed `TurnUser` node.

use std::collections::HashMap;

use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::burst::{BurstThresholds, Summary, SNAPSHOT_SCHEMA};
use crate::store::StoreError;

use super::schema::sha256_hex;
use super::signing::canonicalize_jcs;
use super::trace::{TraceCommitment, TraceLeaf};
use super::{now_ms, Vault};

/// 15-minute staging TTL so even hookless apps synced every 10 minutes by autosync match their
/// exact prompt timestamps (`[-30s, +5s]`) cleanly without expanding cross-prompt match windows.
const STAGED_SENSOR_TTL_MS: i64 = 15 * 60 * 1_000;
const MATCH_LOOKBACK_MS: i64 = 30_000;
const MATCH_LOOKAHEAD_MS: i64 = 5_000;
const SIBLING_DEDUP_WINDOW_MS: i64 = 2_500;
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
  biometrics_json      TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(biometrics_json)),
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
    Redo,
    KeyUp,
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
    /// Optional ephemeral held-key slot (`0..=31`) used solely to pair `insert` and `key_up`
    /// timestamps inside one burst for dwell/rollover biometrics; NEVER a keycode or character.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<u8>,
}

/// Deterministic `docs/TRACE_SCHEMA.md` §5 biometric summary for a single sensor burst.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SensorBurstBiometrics {
    pub t_start_us: u64,
    pub t_end_us: u64,
    pub duration_ms: u64,
    pub typed_chars: u32,
    pub paste_chars: u32,
    pub deleted_chars: u32,
    pub undo_count: u32,
    pub redo_count: u32,
    pub undo_redo_oscillations: u32,
    pub dwell: Summary,
    pub flight: Summary,
    pub rollover_count: u64,
    pub rollover_rate: Option<f64>,
    pub rhythm_breaks: u64,
    pub stall_gaps: u64,
    pub max_gap_us: u64,
    pub high_friction: bool,
    pub is_revision: bool,
    pub posture: String,
}

/// Prompt-level L0 biometric aggregate plus per-burst snapshots stored in SQLCipher and attached
/// to `TurnUser.meta_json.trace_stats` and `v8_bursts`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SensorBiometricSummary {
    pub has_keyup_biometrics: bool,
    pub biometric_level: String,
    pub dwell: Summary,
    pub flight: Summary,
    pub rollover_count: u64,
    pub rollover_rate: Option<f64>,
    pub rhythm_breaks: u64,
    pub stall_gaps: u64,
    pub max_gap_us: u64,
    pub undo_count: u32,
    pub redo_count: u32,
    pub undo_redo_oscillations: u32,
    pub posture: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bursts: Vec<SensorBurstBiometrics>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub biometrics: Option<SensorBiometricSummary>,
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
    pub biometrics: Option<SensorBiometricSummary>,
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

/// Normalize a macOS/Windows/Linux focused application name or bundle identifier into a canonical
/// Stet host tag.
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
    if low.contains("cursor") || low == "com.todesktop.230313mzl4w4u92" {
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
    if low.contains("zcode") || low == "z.ai" || low.contains("dev.zcode") {
        return "z.ai".to_owned();
    }
    if low.contains("grok") || low == "com.anysphere.sand" {
        return "grok".to_owned();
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

/// Known canonical Stet host tags recognized by [`normalize_sensor_host_app`].
fn is_known_sensor_host(norm: &str) -> bool {
    matches!(
        norm,
        "antigravity"
            | "hermes"
            | "cursor"
            | "claude-code"
            | "codex"
            | "gemini"
            | "grok"
            | "z.ai"
            | "dsh"
            | "obsidian"
            | "terminal"
    )
}

/// Resolve a frontmost GUI application's display name and optional OS bundle identifier (e.g.
/// macOS `NSWorkspace.frontmostApplication.bundleIdentifier`) into a canonical Stet host tag.
///
/// Prefers a recognized canonical host from `bundle_id` when the user-facing display name is more
/// generic or renamed (for example, Codex Desktop runs as `ChatGPT.app` with bundle ID
/// `com.openai.codex`, and Cursor uses `com.todesktop.230313mzl4w4u92`).
pub fn resolve_sensor_host_app(app_name: Option<&str>, bundle_id: Option<&str>) -> Option<String> {
    if let Some(bid) = bundle_id.map(str::trim).filter(|s| !s.is_empty()) {
        let norm_bid = normalize_sensor_host_app(bid);
        if is_known_sensor_host(&norm_bid) {
            return Some(norm_bid);
        }
    }
    if let Some(name) = app_name.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(normalize_sensor_host_app(name));
    }
    bundle_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_sensor_host_app)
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
    // run inside Terminal / iTerm2 / Ghostty / Warp, and IDE-hosted extensions (Codex / Claude
    // Code) can run inside Cursor.
    (staged == "terminal"
        && matches!(
            prompt.as_str(),
            "hermes" | "claude-code" | "codex" | "gemini" | "antigravity"
        ))
        || (staged == "cursor" && matches!(prompt.as_str(), "codex" | "claude-code"))
}

fn kind_sort_rank(kind: SensorKeyKind) -> u8 {
    match kind {
        SensorKeyKind::Insert => 0,
        SensorKeyKind::Delete => 1,
        SensorKeyKind::Paste => 2,
        SensorKeyKind::Undo => 3,
        SensorKeyKind::Redo => 4,
        SensorKeyKind::KeyUp => 5,
        SensorKeyKind::Submit => 6,
    }
}

/// Exact `docs/TRACE_SCHEMA.md` §5 rhythm-break counter: non-rollover flights strictly greater
/// than `max(rhythm_break_floor_us, rhythm_break_factor * p50(positive_flights))`.
fn count_rhythm_breaks(flights: &[i64], thresholds: &BurstThresholds) -> u64 {
    let positives: Vec<i64> = flights.iter().copied().filter(|f| *f > 0).collect();
    let median = Summary::from_samples(positives).p50_us.unwrap_or(0);
    let threshold = u128::from(thresholds.rhythm_break_floor_us)
        .max(u128::from(thresholds.rhythm_break_factor) * median.max(0) as u128);
    flights
        .iter()
        .filter(|f| **f >= 0 && (**f as u128) > threshold)
        .count() as u64
}

fn classify_posture(
    typed_chars: u32,
    deleted_chars: u32,
    high_friction: bool,
    is_revision: bool,
    rollover_rate: Option<f64>,
) -> &'static str {
    if typed_chars == 0 && deleted_chars > 0 {
        "cut"
    } else if high_friction {
        "friction"
    } else if is_revision {
        "revision"
    } else if rollover_rate.unwrap_or(0.0) >= 0.20 {
        "rollover"
    } else {
        "fluent"
    }
}

#[derive(Default)]
struct RawBurstBucket<'a> {
    t_start_us: u64,
    t_end_us: u64,
    events: Vec<&'a SensorKeyEvent>,
}

/// Pure, deterministic burst segmentation + full `docs/TRACE_SCHEMA.md` §5 biometric computation +
/// `stet.trace.v1` commitment builder over anonymous [`SensorKeyEvent`]s.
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
    ordered.sort_by_key(|e| (e.t_us, kind_sort_rank(e.kind)));

    if ordered.is_empty() || ordered.iter().all(|e| e.kind == SensorKeyKind::KeyUp) {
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
            biometrics: None,
        });
    }

    let thresholds = BurstThresholds::default();
    let mut raw_buckets: Vec<RawBurstBucket<'_>> = Vec::new();
    let mut prev_active_ts: Option<u64> = None;

    for ev in &ordered {
        if ev.kind == SensorKeyKind::KeyUp {
            if let Some(cur) = raw_buckets.last_mut() {
                if ev.t_us.saturating_sub(cur.t_end_us) < BURST_PAUSE_US {
                    cur.t_end_us = cur.t_end_us.max(ev.t_us);
                    cur.events.push(ev);
                }
            }
            continue;
        }
        let start_new = match prev_active_ts {
            None => true,
            Some(p) => ev.t_us.saturating_sub(p) >= BURST_PAUSE_US,
        };
        prev_active_ts = Some(ev.t_us);
        if start_new || raw_buckets.is_empty() {
            raw_buckets.push(RawBurstBucket {
                t_start_us: ev.t_us,
                t_end_us: ev.t_us,
                events: vec![ev],
            });
        } else {
            let cur = raw_buckets.last_mut().expect("non-empty buckets");
            cur.t_end_us = cur.t_end_us.max(ev.t_us);
            cur.events.push(ev);
        }
    }

    let mut burst_metrics: Vec<SensorBurstBiometrics> = Vec::with_capacity(raw_buckets.len());
    let mut all_dwell_us: Vec<i64> = Vec::new();
    let mut all_true_flights_us: Vec<i64> = Vec::new();
    let mut all_iki_flights_us: Vec<i64> = Vec::new();
    let mut total_flight_sum_us: i128 = 0;
    let mut total_flight_count: u64 = 0;
    let mut prompt_last_undo_redo: Option<bool> = None; // Some(true) = Undo, Some(false) = Redo
    let mut prompt_oscillations: u32 = 0;

    for raw in &raw_buckets {
        let mut typed_chars: u32 = 0;
        let mut paste_chars: u32 = 0;
        let mut deleted_chars: u32 = 0;
        let mut undo_count: u32 = 0;
        let mut redo_count: u32 = 0;
        let mut burst_last_undo_redo: Option<bool> = None;
        let mut burst_oscillations: u32 = 0;

        // Per-burst keydown/keyup pairing (docs/TRACE_SCHEMA.md §5: cross-burst pairs excluded).
        let mut downs: Vec<(u64, Option<u64>)> = Vec::new();
        let mut held: HashMap<u8, usize> = HashMap::new();
        let mut flight_pairs: Vec<(usize, u64)> = Vec::new();
        let mut prev_slotted_down: Option<usize> = None;
        let mut prev_any_down_ts: Option<u64> = None;
        let mut prev_active_ev_ts: Option<u64> = None;

        let mut burst_dwell: Vec<i64> = Vec::new();
        let mut burst_iki: Vec<i64> = Vec::new();
        let mut stall_gaps: u64 = 0;
        let mut max_gap_us: u64 = 0;

        for ev in &raw.events {
            if ev.kind != SensorKeyKind::KeyUp {
                if let Some(p) = prev_active_ev_ts {
                    let dt = ev.t_us.saturating_sub(p);
                    if dt > max_gap_us {
                        max_gap_us = dt;
                    }
                    if dt >= thresholds.stall_gap_us {
                        stall_gaps += 1;
                    }
                }
                prev_active_ev_ts = Some(ev.t_us);
            }

            let chars = ev.chars.max(1);
            match ev.kind {
                SensorKeyKind::Insert => {
                    typed_chars = typed_chars.saturating_add(chars);
                    if let Some(p) = prev_any_down_ts {
                        let dt = ev.t_us.saturating_sub(p);
                        if dt < BURST_PAUSE_US {
                            burst_iki.push(dt as i64);
                        }
                    }
                    prev_any_down_ts = Some(ev.t_us);
                    if let Some(slot) = ev.slot {
                        if let Some(prev_idx) = prev_slotted_down {
                            flight_pairs.push((prev_idx, ev.t_us));
                        }
                        let idx = downs.len();
                        downs.push((ev.t_us, None));
                        held.insert(slot, idx);
                        prev_slotted_down = Some(idx);
                    }
                }
                SensorKeyKind::KeyUp => {
                    if let Some(slot) = ev.slot {
                        if let Some(idx) = held.remove(&slot) {
                            downs[idx].1 = Some(ev.t_us);
                            let dwell_us = ev.t_us.saturating_sub(downs[idx].0) as i64;
                            burst_dwell.push(dwell_us);
                        }
                    }
                }
                SensorKeyKind::Delete => {
                    deleted_chars = deleted_chars.saturating_add(chars);
                    prev_slotted_down = None;
                    prev_any_down_ts = None;
                }
                SensorKeyKind::Paste => {
                    paste_chars = paste_chars.saturating_add(chars);
                    prev_slotted_down = None;
                    prev_any_down_ts = None;
                }
                SensorKeyKind::Undo => {
                    undo_count = undo_count.saturating_add(1);
                    if burst_last_undo_redo == Some(false) {
                        burst_oscillations = burst_oscillations.saturating_add(1);
                    }
                    burst_last_undo_redo = Some(true);
                    if prompt_last_undo_redo == Some(false) {
                        prompt_oscillations = prompt_oscillations.saturating_add(1);
                    }
                    prompt_last_undo_redo = Some(true);
                    prev_slotted_down = None;
                    prev_any_down_ts = None;
                }
                SensorKeyKind::Redo => {
                    redo_count = redo_count.saturating_add(1);
                    if burst_last_undo_redo == Some(true) {
                        burst_oscillations = burst_oscillations.saturating_add(1);
                    }
                    burst_last_undo_redo = Some(false);
                    if prompt_last_undo_redo == Some(true) {
                        prompt_oscillations = prompt_oscillations.saturating_add(1);
                    }
                    prompt_last_undo_redo = Some(false);
                    prev_slotted_down = None;
                    prev_any_down_ts = None;
                }
                SensorKeyKind::Submit => {}
            }
        }

        let mut burst_true_flights: Vec<i64> = Vec::with_capacity(flight_pairs.len());
        for (prev_idx, later_down_us) in flight_pairs {
            if let Some(prev_up_us) = downs[prev_idx].1 {
                burst_true_flights.push(later_down_us as i64 - prev_up_us as i64);
            }
        }

        let has_true_flights = !burst_true_flights.is_empty();
        let effective_flights = if has_true_flights {
            &burst_true_flights
        } else {
            &burst_iki
        };
        for &f in effective_flights {
            total_flight_sum_us += i128::from(f);
            total_flight_count += 1;
        }

        all_dwell_us.extend_from_slice(&burst_dwell);
        all_true_flights_us.extend_from_slice(&burst_true_flights);
        all_iki_flights_us.extend_from_slice(&burst_iki);

        let dwell_summary = Summary::from_samples(burst_dwell);
        let flight_summary = Summary::from_samples(effective_flights.clone());
        let (rollover_count, rollover_rate) = if has_true_flights {
            let rc = burst_true_flights.iter().filter(|&&f| f < 0).count() as u64;
            (
                rc,
                Some(round4(rc as f64 / burst_true_flights.len() as f64)),
            )
        } else {
            (0, None)
        };
        let rhythm_breaks = count_rhythm_breaks(effective_flights, &thresholds);
        let is_revision = deleted_chars >= 3 || undo_count >= 1 || redo_count >= 1;
        let high_friction = undo_count >= 1
            || u64::from(burst_oscillations) >= thresholds.high_friction_oscillations
            || rhythm_breaks >= thresholds.high_friction_rhythm_breaks
            || stall_gaps >= thresholds.high_friction_stall_gaps
            || (deleted_chars >= 6 && deleted_chars.saturating_mul(3) >= typed_chars.max(1));
        let posture = classify_posture(
            typed_chars,
            deleted_chars,
            high_friction,
            is_revision,
            rollover_rate,
        )
        .to_owned();

        burst_metrics.push(SensorBurstBiometrics {
            t_start_us: raw.t_start_us,
            t_end_us: raw.t_end_us,
            duration_ms: raw.t_end_us.saturating_sub(raw.t_start_us) / 1_000,
            typed_chars,
            paste_chars,
            deleted_chars,
            undo_count,
            redo_count,
            undo_redo_oscillations: burst_oscillations,
            dwell: dwell_summary,
            flight: flight_summary,
            rollover_count,
            rollover_rate,
            rhythm_breaks,
            stall_gaps,
            max_gap_us,
            high_friction,
            is_revision,
            posture,
        });
    }

    let typed_chars: u32 = burst_metrics.iter().map(|b| b.typed_chars).sum();
    let paste_chars: u32 = burst_metrics.iter().map(|b| b.paste_chars).sum();
    let deleted_chars: u32 = burst_metrics.iter().map(|b| b.deleted_chars).sum();
    let undo_count: u32 = burst_metrics.iter().map(|b| b.undo_count).sum();
    let redo_count: u32 = burst_metrics.iter().map(|b| b.redo_count).sum();
    let high_friction_bursts = burst_metrics.iter().filter(|b| b.high_friction).count() as u32;
    let revision_bursts = burst_metrics.iter().filter(|b| b.is_revision).count() as u32;
    let total_input = u64::from(typed_chars) + u64::from(paste_chars);
    let paste_ratio = if total_input == 0 {
        0.0
    } else {
        TraceCommitment::round_paste_ratio(
            (f64::from(paste_chars) / total_input as f64).clamp(0.0, 1.0),
        )
    };
    let flight_mean_ms = if total_flight_count == 0 {
        0
    } else {
        ((total_flight_sum_us / i128::from(total_flight_count)) / 1_000)
            .clamp(0, i128::from(u32::MAX)) as u32
    };

    let prompt_dwell = Summary::from_samples(all_dwell_us);
    let has_keyup_biometrics = prompt_dwell.n > 0;
    let prompt_flight_samples = if !all_true_flights_us.is_empty() {
        &all_true_flights_us
    } else {
        &all_iki_flights_us
    };
    let prompt_flight = Summary::from_samples(prompt_flight_samples.clone());
    let (prompt_rollover_count, prompt_rollover_rate) = if !all_true_flights_us.is_empty() {
        let rc = all_true_flights_us.iter().filter(|&&f| f < 0).count() as u64;
        (
            rc,
            Some(round4(rc as f64 / all_true_flights_us.len() as f64)),
        )
    } else {
        (0, None)
    };
    let prompt_rhythm_breaks: u64 = burst_metrics.iter().map(|b| b.rhythm_breaks).sum();
    let prompt_stall_gaps: u64 = burst_metrics.iter().map(|b| b.stall_gaps).sum();
    let prompt_max_gap_us: u64 = burst_metrics
        .iter()
        .map(|b| b.max_gap_us)
        .max()
        .unwrap_or(0);
    let prompt_posture = classify_posture(
        typed_chars,
        deleted_chars,
        high_friction_bursts >= 1
            || u64::from(prompt_oscillations) >= thresholds.high_friction_oscillations,
        revision_bursts >= 1,
        prompt_rollover_rate,
    )
    .to_owned();

    let biometrics = SensorBiometricSummary {
        has_keyup_biometrics,
        biometric_level: if has_keyup_biometrics {
            "l0_hardware".to_owned()
        } else {
            "timing_only".to_owned()
        },
        dwell: prompt_dwell,
        flight: prompt_flight,
        rollover_count: prompt_rollover_count,
        rollover_rate: prompt_rollover_rate,
        rhythm_breaks: prompt_rhythm_breaks,
        stall_gaps: prompt_stall_gaps,
        max_gap_us: prompt_max_gap_us,
        undo_count,
        redo_count,
        undo_redo_oscillations: prompt_oscillations,
        posture: prompt_posture,
        bursts: burst_metrics.clone(),
    };

    let qualifies = paste_ratio <= MAX_SENSOR_PASTE_RATIO
        && (typed_chars >= MIN_SENSOR_TYPED_CHARS
            || deleted_chars >= MIN_SENSOR_DELETED_CHARS
            || undo_count >= 1
            || redo_count >= 1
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
            burst_count: burst_metrics.len() as u32,
            high_friction_bursts,
            flight_mean_ms,
            paste_ratio,
            trace_commitment: None,
            biometrics: Some(biometrics),
        });
    }

    let max_us = burst_metrics.last().map(|b| b.t_end_us).unwrap_or(0);
    let min_us = burst_metrics.first().map(|b| b.t_start_us).unwrap_or(0);
    let span_ms = ((max_us.saturating_sub(min_us)) / 1_000) as i64;
    let base_ms = submitted_at_ms.saturating_sub(span_ms).max(1);

    let mut leaves = Vec::with_capacity(burst_metrics.len());
    let mut next_seq: u64 = 0;
    for (idx, b) in burst_metrics.iter().enumerate() {
        let offset_ms = ((b.t_end_us.saturating_sub(min_us)) / 1_000) as i64;
        let ts_ms = base_ms + offset_ms;
        if b.typed_chars > 0 && b.paste_chars > 0 {
            let typed_seed = format!(
                "sensor:{}:{idx}:typed:{}:{}:{}:{}:{:?}",
                normalized_host,
                b.t_end_us,
                b.typed_chars,
                b.deleted_chars,
                b.dwell.p50_us.unwrap_or(0),
                b.rollover_count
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
                "sensor:{}:{idx}:{}:{}:{}:{}:{}:{:?}",
                normalized_host,
                b.t_end_us,
                b.typed_chars,
                b.paste_chars,
                b.deleted_chars,
                b.dwell.p50_us.unwrap_or(0),
                b.rollover_count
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
        burst_count: burst_metrics.len() as u32,
        high_friction_bursts,
        flight_mean_ms,
        paste_ratio,
        trace_commitment: Some(commitment),
        biometrics: Some(biometrics),
    })
}

fn ensure_staged_sensor_table(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute_batch(STAGED_SENSOR_DDL)?;
    let has_biometrics_col: bool = {
        let mut stmt = tx.prepare("PRAGMA table_info(v8_staged_prompt_traces)")?;
        let cols: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        cols.iter().any(|c| c == "biometrics_json")
    };
    if !has_biometrics_col {
        tx.execute_batch(
            "ALTER TABLE v8_staged_prompt_traces \
             ADD COLUMN biometrics_json TEXT NOT NULL DEFAULT '{}';",
        )?;
    }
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

fn table_exists(conn: &rusqlite::Connection, name: &str) -> Result<bool, StoreError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![name],
            |r| r.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

/// Atomically match and consume at most one staged OS/stdin sensor trace for an incoming human
/// `TurnUser` prompt inside the same SQLCipher write transaction.
///
/// When both a hardware `keyUp` biometric trace (`stet sensor`) and a timing-only PTY trace
/// (`stet wrap`) match the same prompt, prefers the richer `l0_hardware` trace and retires any
/// redundant sibling trace within `±2.5s` so it cannot leak onto a later pasted prompt.
pub(crate) fn consume_matching_sensor_trace_in_tx(
    tx: &Transaction<'_>,
    prompt_host: Option<&str>,
    prompt_created_at_ms: i64,
    prompt_chars: usize,
) -> Result<Option<ConsumedSensorTrace>, StoreError> {
    if !staged_sensor_table_exists(tx)? {
        return Ok(None);
    }
    ensure_staged_sensor_table(tx)?;
    let now = now_ms();
    let expiry = now.saturating_sub(STAGED_SENSOR_TTL_MS);
    tx.execute(
        "DELETE FROM v8_staged_prompt_traces WHERE submitted_at_ms < ?1",
        params![expiry],
    )?;

    let min_ts = prompt_created_at_ms.saturating_sub(MATCH_LOOKBACK_MS);
    let max_ts = prompt_created_at_ms.saturating_add(MATCH_LOOKAHEAD_MS);

    let mut stmt = tx.prepare(
        "SELECT id, host_app, submitted_at_ms, typed_chars, deleted_chars, flight_mean_ms, \
                high_friction_bursts, commitment_json, biometrics_json \
         FROM v8_staged_prompt_traces \
         WHERE submitted_at_ms >= ?1 AND submitted_at_ms <= ?2 \
         ORDER BY submitted_at_ms DESC, created_at DESC LIMIT 16",
    )?;
    struct RawStagedRow {
        id: String,
        host_app: String,
        submitted_at_ms: i64,
        typed_chars: u32,
        deleted_chars: u32,
        flight_mean_ms: u32,
        high_friction_bursts: u32,
        commitment_json: String,
        biometrics_json: String,
    }
    struct StagedRow {
        id: String,
        host_app: String,
        submitted_at_ms: i64,
        typed_chars: u32,
        deleted_chars: u32,
        flight_mean_ms: u32,
        high_friction_bursts: u32,
        commitment: TraceCommitment,
        biometrics: Option<SensorBiometricSummary>,
    }

    let raw_rows: Vec<RawStagedRow> = stmt
        .query_map(params![min_ts, max_ts], |r| {
            Ok(RawStagedRow {
                id: r.get(0)?,
                host_app: r.get(1)?,
                submitted_at_ms: r.get(2)?,
                typed_chars: r.get(3)?,
                deleted_chars: r.get(4)?,
                flight_mean_ms: r.get(5)?,
                high_friction_bursts: r.get(6)?,
                commitment_json: r.get(7)?,
                biometrics_json: r.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);

    let mut eligible: Vec<StagedRow> = Vec::new();
    for raw in raw_rows {
        let RawStagedRow {
            id,
            host_app,
            submitted_at_ms,
            typed_chars,
            deleted_chars,
            flight_mean_ms,
            high_friction_bursts,
            commitment_json: c_json,
            biometrics_json: b_json,
        } = raw;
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
        let biometrics = serde_json::from_str::<SensorBiometricSummary>(&b_json)
            .ok()
            .filter(|b| !b.biometric_level.is_empty());
        eligible.push(StagedRow {
            id,
            host_app,
            submitted_at_ms,
            typed_chars,
            deleted_chars,
            flight_mean_ms,
            high_friction_bursts,
            commitment,
            biometrics,
        });
    }

    if eligible.is_empty() {
        return Ok(None);
    }

    // Prefer full hardware `keyUp` biometrics (`l0_hardware`) over timing-only PTY rows (`stet wrap`)
    // when both capture the same prompt, preserving newest-first order within each tier.
    let best_idx = eligible
        .iter()
        .enumerate()
        .find(|(_, r)| {
            r.biometrics
                .as_ref()
                .is_some_and(|b| b.has_keyup_biometrics)
        })
        .map(|(i, _)| i)
        .unwrap_or(0);
    let chosen = eligible.swap_remove(best_idx);

    tx.execute(
        "DELETE FROM v8_staged_prompt_traces WHERE id = ?1",
        params![chosen.id],
    )?;

    // Also clear any redundant sibling trace (e.g. `stet wrap` alongside `stet sensor`) that
    // fired within ±2.5s for the exact same prompt so it cannot attach to a later pasted turn.
    for sibling in eligible {
        if (sibling.submitted_at_ms - chosen.submitted_at_ms).abs() <= SIBLING_DEDUP_WINDOW_MS {
            tx.execute(
                "DELETE FROM v8_staged_prompt_traces WHERE id = ?1",
                params![sibling.id],
            )?;
        }
    }

    Ok(Some(ConsumedSensorTrace {
        host_app: chosen.host_app,
        typed_chars: chosen.typed_chars,
        deleted_chars: chosen.deleted_chars,
        flight_mean_ms: chosen.flight_mean_ms,
        high_friction_bursts: chosen.high_friction_bursts,
        commitment: chosen.commitment,
        biometrics: chosen.biometrics,
    }))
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
    let mut stats = json!({
        "host_app": consumed.host_app,
        "typed_chars": consumed.typed_chars,
        "deleted_chars": consumed.deleted_chars,
        "flight_mean_ms": consumed.flight_mean_ms,
        "burst_count": consumed.commitment.burst_count,
        "high_friction_bursts": consumed.high_friction_bursts,
    });
    if let (Some(map), Some(ref bio)) = (stats.as_object_mut(), &consumed.biometrics) {
        map.insert(
            "has_keyup_biometrics".to_owned(),
            Value::Bool(bio.has_keyup_biometrics),
        );
        map.insert(
            "biometric_level".to_owned(),
            Value::String(bio.biometric_level.clone()),
        );
        map.insert(
            "dwell".to_owned(),
            serde_json::to_value(bio.dwell).map_err(|e| StoreError::Internal(e.to_string()))?,
        );
        map.insert(
            "flight".to_owned(),
            serde_json::to_value(bio.flight).map_err(|e| StoreError::Internal(e.to_string()))?,
        );
        map.insert("rollover_count".to_owned(), json!(bio.rollover_count));
        map.insert("rollover_rate".to_owned(), json!(bio.rollover_rate));
        map.insert("rhythm_breaks".to_owned(), json!(bio.rhythm_breaks));
        map.insert("stall_gaps".to_owned(), json!(bio.stall_gaps));
        map.insert("max_gap_us".to_owned(), json!(bio.max_gap_us));
        map.insert("undo_count".to_owned(), json!(bio.undo_count));
        map.insert("redo_count".to_owned(), json!(bio.redo_count));
        map.insert(
            "undo_redo_oscillations".to_owned(),
            json!(bio.undo_redo_oscillations),
        );
        map.insert("posture".to_owned(), Value::String(bio.posture.clone()));
    }
    obj.insert("trace_stats".to_owned(), stats);
    Ok(Value::Object(obj).to_string())
}

/// Persist per-burst `stet.burst.v1` biometric rows into `v8_bursts` keyed by the committed
/// `TurnUser` node ID so `get_recent_friction_events` and L2 biometric audits work identically
/// across all external harnesses (Codex, Antigravity, Claude Code, Cursor, Hermes, ZCode, Grok).
pub(crate) fn persist_sensor_bursts_in_tx(
    tx: &Transaction<'_>,
    doc_id: &str,
    consumed: &ConsumedSensorTrace,
) -> Result<(), StoreError> {
    let Some(ref bio) = consumed.biometrics else {
        return Ok(());
    };
    if bio.bursts.is_empty() || !table_exists(tx, "v8_bursts")? {
        return Ok(());
    }
    let thresholds = BurstThresholds::default();
    let thresholds_val =
        serde_json::to_value(thresholds).map_err(|e| StoreError::Internal(e.to_string()))?;
    let now = now_ms();
    let total = bio.bursts.len();

    for (idx, b) in bio.bursts.iter().enumerate() {
        let close_reason = if idx + 1 == total { "submit" } else { "pause" };
        let del_ins_ratio = if b.typed_chars > 0 {
            Some(round4(
                f64::from(b.deleted_chars) / f64::from(b.typed_chars),
            ))
        } else {
            None
        };
        let snapshot_val = json!({
            "schema": SNAPSHOT_SCHEMA,
            "post_id": doc_id,
            "node_id": Value::Null,
            "host_app": consumed.host_app,
            "biometric_level": bio.biometric_level,
            "tx_first": idx as i64,
            "tx_last": idx as i64,
            "t_start_hw_us": b.t_start_us,
            "t_end_hw_us": b.t_end_us,
            "duration_ms": b.duration_ms,
            "close_reason": close_reason,
            "chars_inserted": b.typed_chars.saturating_add(b.paste_chars),
            "chars_deleted": b.deleted_chars,
            "del_ins_ratio": del_ins_ratio,
            "rewrite_count": u64::from(b.is_revision),
            "undo_count": b.undo_count,
            "redo_count": b.redo_count,
            "undo_redo_oscillations": b.undo_redo_oscillations,
            "dwell": b.dwell,
            "flight": b.flight,
            "rollover_count": b.rollover_count,
            "rollover_rate": b.rollover_rate,
            "rhythm_breaks": b.rhythm_breaks,
            "stall_gaps": b.stall_gaps,
            "max_gap_us": b.max_gap_us,
            "high_friction": b.high_friction,
            "posture": b.posture,
            "thresholds": thresholds_val,
        });
        let snapshot_json = canonicalize_jcs(&snapshot_val);
        let t_start = i64::try_from(b.t_start_us).unwrap_or(i64::MAX);
        let t_end = i64::try_from(b.t_end_us.max(b.t_start_us)).unwrap_or(i64::MAX);
        tx.execute(
            "INSERT INTO v8_bursts(doc_id, block_id, tx_first, tx_last, t_start_hw_us, \
                                   t_end_hw_us, close_reason, high_friction, is_revision, \
                                   paste_bytes, snapshot_json, created_at) \
             VALUES (?1, '', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                doc_id,
                idx as i64,
                idx as i64,
                t_start,
                t_end,
                close_reason,
                i64::from(b.high_friction),
                i64::from(b.is_revision),
                i64::from(b.paste_chars),
                snapshot_json,
                now + idx as i64,
            ],
        )?;
    }
    Ok(())
}

impl Vault {
    /// Evaluate a character-free timing/biometric burst from `stet sensor` (native OS or
    /// `--backend stdin`) and persist its `stet.trace.v1` commitment + L0 biometric summary into
    /// the encrypted SQLCipher staging ring so the next matching prompt hook or autosync stamps
    /// the `TurnUser` node as `human_traced` and records `v8_bursts`.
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
        let biometrics_json = match outcome.biometrics {
            Some(ref bio) => {
                serde_json::to_string(bio).map_err(|e| StoreError::Internal(e.to_string()))?
            }
            None => "{}".to_owned(),
        };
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
                    trace_root_hash, commitment_json, biometrics_json, created_at\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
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
                    biometrics_json,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn slotted(t_us: u64, kind: SensorKeyKind, slot: u8, app: &str) -> SensorKeyEvent {
        SensorKeyEvent {
            t_us,
            kind,
            chars: if kind == SensorKeyKind::KeyUp { 0 } else { 1 },
            app: app.to_owned(),
            slot: Some(slot),
        }
    }

    #[test]
    fn resolve_sensor_host_app_maps_all_harnesses_and_bundle_ids() {
        assert_eq!(
            resolve_sensor_host_app(Some("ChatGPT"), Some("com.openai.codex")).as_deref(),
            Some("codex")
        );
        assert_eq!(
            resolve_sensor_host_app(Some("ChatGPT"), Some("com.openai.chat")).as_deref(),
            Some("chatgpt")
        );
        assert_eq!(
            resolve_sensor_host_app(Some("Grok Build"), Some("com.todesktop.230313mzl4w4u92"))
                .as_deref(),
            Some("cursor")
        );
        assert_eq!(
            resolve_sensor_host_app(Some("Grok Bot"), Some("com.anysphere.sand")).as_deref(),
            Some("grok")
        );
        assert_eq!(
            resolve_sensor_host_app(Some("ZCode"), Some("dev.zcode.app")).as_deref(),
            Some("z.ai")
        );
        assert_eq!(
            resolve_sensor_host_app(Some("Hermes"), Some("com.nousresearch.hermes")).as_deref(),
            Some("hermes")
        );
        assert_eq!(
            resolve_sensor_host_app(Some("Antigravity"), Some("com.google.antigravity")).as_deref(),
            Some("antigravity")
        );
        assert_eq!(
            resolve_sensor_host_app(Some("1Password"), Some("com.1password.1password")).as_deref(),
            Some("1password")
        );
        assert_eq!(resolve_sensor_host_app(None, None), None);
    }

    #[test]
    fn sensor_host_matches_supports_codex_desktop_terminal_and_cursor_extension() {
        assert!(sensor_host_matches("codex", Some("codex")));
        assert!(sensor_host_matches("com.openai.codex", Some("codex")));
        assert!(sensor_host_matches("terminal", Some("codex")));
        assert!(sensor_host_matches("cursor", Some("codex")));
        assert!(sensor_host_matches("cursor", Some("claude-code")));
        assert!(sensor_host_matches("dev.zcode.app", Some("z.ai")));
        assert!(sensor_host_matches("com.anysphere.sand", Some("grok")));
        assert!(!sensor_host_matches("antigravity", Some("codex")));
        assert!(!sensor_host_matches("codex", Some("antigravity")));
    }

    #[test]
    fn evaluate_sensor_burst_computes_true_dwell_negative_rollover_rhythm_breaks_and_stalls() {
        // Key 0: down 1_000_000, up 1_080_000 (dwell 80ms)
        // Key 1: down 1_060_000 (rollover! flight = -20ms), up 1_130_000 (dwell 70ms)
        // Key 2: down 1_230_000 (flight = +100ms), up 1_300_000 (dwell 70ms)
        // Key 3: down 2_900_000 (flight = +1600ms -> rhythm break + stall gap!), up 2_990_000 (dwell 90ms)
        let events = vec![
            slotted(1_000_000, SensorKeyKind::Insert, 0, "com.openai.codex"),
            slotted(1_060_000, SensorKeyKind::Insert, 1, "com.openai.codex"),
            slotted(1_080_000, SensorKeyKind::KeyUp, 0, "com.openai.codex"),
            slotted(1_130_000, SensorKeyKind::KeyUp, 1, "com.openai.codex"),
            slotted(1_230_000, SensorKeyKind::Insert, 0, "com.openai.codex"),
            slotted(1_300_000, SensorKeyKind::KeyUp, 0, "com.openai.codex"),
            slotted(2_900_000, SensorKeyKind::Insert, 0, "com.openai.codex"),
            slotted(2_990_000, SensorKeyKind::KeyUp, 0, "com.openai.codex"),
        ];
        let out = evaluate_sensor_burst("com.openai.codex", 50_000, &events).unwrap();
        assert!(out.qualifies_for_trace);
        let bio = out.biometrics.expect("biometrics summary");
        assert!(bio.has_keyup_biometrics);
        assert_eq!(bio.biometric_level, "l0_hardware");
        assert_eq!(bio.dwell.n, 4);
        assert_eq!(bio.dwell.min_us, Some(70_000));
        assert_eq!(bio.dwell.p50_us, Some(70_000));
        assert_eq!(bio.dwell.max_us, Some(90_000));
        assert_eq!(bio.flight.n, 3);
        assert_eq!(bio.flight.min_us, Some(-20_000));
        assert_eq!(bio.flight.p50_us, Some(100_000));
        assert_eq!(bio.flight.max_us, Some(1_600_000));
        assert_eq!(bio.rollover_count, 1);
        assert!((bio.rollover_rate.unwrap() - 0.3333).abs() < 1e-4);
        assert_eq!(bio.rhythm_breaks, 1);
        assert_eq!(bio.stall_gaps, 1);
        assert_eq!(bio.max_gap_us, 1_670_000);
        assert_eq!(bio.posture, "rollover");
        assert_eq!(bio.bursts.len(), 1);
    }

    #[test]
    fn timing_only_pty_events_stay_honest_with_null_rollover_and_zero_dwell() {
        let events = vec![
            SensorKeyEvent {
                t_us: 1_000_000,
                kind: SensorKeyKind::Insert,
                chars: 1,
                app: "codex".into(),
                slot: None,
            },
            SensorKeyEvent {
                t_us: 1_120_000,
                kind: SensorKeyKind::Insert,
                chars: 1,
                app: "codex".into(),
                slot: None,
            },
            SensorKeyEvent {
                t_us: 1_240_000,
                kind: SensorKeyKind::Insert,
                chars: 1,
                app: "codex".into(),
                slot: None,
            },
        ];
        let out = evaluate_sensor_burst("codex", 50_000, &events).unwrap();
        let bio = out.biometrics.expect("biometrics summary");
        assert!(!bio.has_keyup_biometrics);
        assert_eq!(bio.biometric_level, "timing_only");
        assert_eq!(bio.dwell.n, 0);
        assert_eq!(bio.dwell.p50_us, None);
        assert_eq!(bio.flight.n, 2);
        assert_eq!(bio.flight.p50_us, Some(120_000));
        assert_eq!(bio.rollover_count, 0);
        assert_eq!(bio.rollover_rate, None);
    }
}
