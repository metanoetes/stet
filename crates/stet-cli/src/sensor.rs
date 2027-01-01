//! `stet sensor` — portable, privacy-first keystroke-timing capture for prompt provenance
//! (`stet.trace.v1`).
//!
//! Architecture:
//! - **Portable core (all OSes):** [`SensorAccumulator`] segments character-free
//!   [`SensorKeyEvent`]s into bursts and stages `stet.trace.v1` commitments via `stet-vaultd` IPC
//!   (`stage_sensor_burst`) or direct SQLCipher access, where Antigravity/Hermes prompt hooks
//!   consume them once on submit.
//! - **Portable `--backend stdin` (macOS / Linux / Windows / Wayland / browsers / Obsidian):**
//!   reads newline-delimited JSON [`SensorKeyEvent`]s with zero OS permissions.
//! - **Native `--backend macos`:** listen-only `CGEventTap` linked directly against Apple system
//!   frameworks (zero external crates), hard-disabled whenever `IsSecureEventInputEnabled()` is
//!   active, strictly allowlisted by frontmost application, and never reading typed characters.

use std::collections::BTreeSet;
use std::io::{self, BufRead};
use std::path::Path;
use std::time::{Duration, Instant};

use serde::Serialize;

use stet_vault::v8::daemon::{
    open_configured_vault, resolve_vault_runtime_config, VaultRuntimeConfig,
};
use stet_vault::v8::{
    normalize_sensor_host_app, now_ms, SensorKeyEvent, SensorKeyKind, StageSensorBurstOutcome,
    StageSensorBurstRequest, BURST_PAUSE_US,
};

const DEFAULT_ALLOWLIST: &[&str] = &[
    "antigravity",
    "claude-code",
    "codex",
    "cursor",
    "dsh",
    "gemini",
    "grok",
    "hermes",
    "obsidian",
    "terminal",
    "z.ai",
];

const MAX_BUFFER_EVENTS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SensorBackend {
    Auto,
    MacOs,
    Stdin,
}

impl SensorBackend {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "macos" | "os" | "native" => Some(Self::MacOs),
            "stdin" | "jsonl" | "pipe" => Some(Self::Stdin),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct SensorStatusReport {
    pub platform: &'static str,
    pub native_backend_available: bool,
    pub stdin_backend_available: bool,
    pub input_monitoring_granted: Option<bool>,
    pub secure_input_active: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frontmost_app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frontmost_bundle_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frontmost_host: Option<String>,
    pub allowlisted_apps: Vec<String>,
    pub vault_db: String,
    pub ipc_socket: String,
    pub staged_traces_pending: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct StdinSensorSummary {
    pub backend: &'static str,
    pub events_processed: usize,
    pub bursts_evaluated: usize,
    pub bursts_staged: usize,
    pub outcomes: Vec<StageSensorBurstOutcome>,
}

/// One burst-aligned batch ready to be staged into SQLCipher (`v8_staged_prompt_traces`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedBurstBatch {
    pub host_app: String,
    pub events: Vec<SensorKeyEvent>,
    /// Per-prompt session identifier so burst-idle checkpoints upsert in-place until `Submit`.
    pub session_id: String,
}

/// Stateful per-session accumulator for character-free [`SensorKeyEvent`]s.
///
/// Throttling model:
/// - Keystrokes accumulate strictly in RAM (zero IPC/SQLite writes while actively typing).
/// - A write fires only at a **burst boundary**: `Submit`, app switch (flushing any dirty draft
///   instead of discarding it), or a `>= 8.2s` (`BURST_PAUSE_US`) idle pause checkpoint.
/// - Idle checkpoints keep the buffer intact under the same `session_id` so multi-burst prompts
///   stay unified into a single multi-leaf `TraceCommitment` when `Submit` arrives, while mouse-
///   submitted or abandoned drafts are never lost.
pub struct SensorAccumulator {
    allowlist: BTreeSet<String>,
    current_app: String,
    buffer: Vec<SensorKeyEvent>,
    pid: u32,
    session_seq: u64,
    dirty: bool,
    last_event_us: Option<u64>,
    last_event_instant: Option<Instant>,
}

impl SensorAccumulator {
    pub fn new(allowlist: BTreeSet<String>) -> Self {
        Self {
            allowlist,
            current_app: String::new(),
            buffer: Vec::new(),
            pid: std::process::id(),
            session_seq: 1,
            dirty: false,
            last_event_us: None,
            last_event_instant: None,
        }
    }

    pub fn is_allowed(&self, app: &str) -> bool {
        if self.allowlist.is_empty() || self.allowlist.contains("any") {
            return true;
        }
        let norm = normalize_sensor_host_app(app);
        norm == "any" || self.allowlist.contains(&norm)
    }

    /// True when buffered events have not yet been checkpointed or submitted.
    pub fn has_dirty_pending(&self) -> bool {
        self.dirty && !self.buffer.is_empty()
    }

    fn current_session_id(&self) -> String {
        format!("p{}-{}", self.pid, self.session_seq)
    }

    fn effective_host(&self, norm_app: &str) -> String {
        if !norm_app.is_empty() && norm_app != "any" {
            norm_app.to_owned()
        } else if !self.current_app.is_empty() {
            self.current_app.clone()
        } else {
            "any".to_owned()
        }
    }

    fn drain_batch(&mut self, host_app: String) -> StagedBurstBatch {
        let session_id = self.current_session_id();
        let events = std::mem::take(&mut self.buffer);
        self.current_app.clear();
        self.dirty = false;
        self.last_event_us = None;
        self.last_event_instant = None;
        self.session_seq = self.session_seq.saturating_add(1);
        StagedBurstBatch {
            host_app,
            events,
            session_id,
        }
    }

    /// Discard in-progress timing state without flushing (used for password / Secure Input and
    /// explicit `Ctrl+C` / `Ctrl+D` cancellation).
    pub fn clear(&mut self) {
        self.buffer.clear();
        self.current_app.clear();
        self.dirty = false;
        self.last_event_us = None;
        self.last_event_instant = None;
        self.session_seq = self.session_seq.saturating_add(1);
    }

    /// Push one timing event. Returns `Some(StagedBurstBatch)` when a `Submit` completes a prompt
    /// or when switching apps flushes a dirty in-progress draft from the previous allowlisted app.
    pub fn push(&mut self, ev: SensorKeyEvent) -> Option<StagedBurstBatch> {
        let norm_app = normalize_sensor_host_app(&ev.app);
        if !self.is_allowed(&norm_app) {
            if self.dirty && !self.buffer.is_empty() {
                let prev_host = self.effective_host("");
                return Some(self.drain_batch(prev_host));
            }
            if !self.buffer.is_empty() {
                self.clear();
            }
            return None;
        }
        if ev.kind == SensorKeyKind::Submit {
            if self.buffer.is_empty() {
                return None;
            }
            let host = self.effective_host(&norm_app);
            return Some(self.drain_batch(host));
        }
        // Stray key-ups before any active typing or from a different app never start a burst.
        if ev.kind == SensorKeyKind::KeyUp {
            if self.buffer.is_empty() {
                return None;
            }
            if !self.current_app.is_empty()
                && self.current_app != "any"
                && norm_app != "any"
                && self.current_app != norm_app
            {
                return None;
            }
            if self.buffer.len() < MAX_BUFFER_EVENTS {
                self.buffer.push(ev);
            }
            return None;
        }

        // Switching to a different allowlisted app flushes any dirty draft from the previous app
        // instead of discarding it, then starts a clean prompt buffer for the new app.
        let mut flushed_prev = None;
        if !self.current_app.is_empty()
            && self.current_app != "any"
            && norm_app != "any"
            && self.current_app != norm_app
        {
            if self.dirty && !self.buffer.is_empty() {
                let prev_host = self.effective_host("");
                flushed_prev = Some(self.drain_batch(prev_host));
            } else {
                self.clear();
            }
        }
        if norm_app != "any" || self.current_app.is_empty() {
            self.current_app = norm_app;
        }
        if self.buffer.len() >= MAX_BUFFER_EVENTS {
            let drain_n = MAX_BUFFER_EVENTS / 4;
            self.buffer.drain(0..drain_n);
        }
        self.last_event_us = Some(ev.t_us);
        self.last_event_instant = Some(Instant::now());
        self.dirty = true;
        self.buffer.push(ev);
        flushed_prev
    }

    /// Emit at most one throttled burst-idle checkpoint once `now_us - last_event_us >= BURST_PAUSE_US`.
    /// Preserves the buffer under the same `session_id` so subsequent bursts merge into one trace.
    pub fn flush_if_burst_idle(&mut self, now_us: u64) -> Option<StagedBurstBatch> {
        if !self.dirty || self.buffer.is_empty() {
            return None;
        }
        let last = self.last_event_us?;
        if now_us.saturating_sub(last) < BURST_PAUSE_US {
            return None;
        }
        self.dirty = false;
        Some(StagedBurstBatch {
            host_app: self.effective_host(""),
            events: self.buffer.clone(),
            session_id: self.current_session_id(),
        })
    }

    /// Wall-clock equivalent of [`Self::flush_if_burst_idle`] for OS event-tap worker threads whose
    /// event timestamps originate from a separate hardware clock domain.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn flush_if_wall_idle(&mut self, now: Instant) -> Option<StagedBurstBatch> {
        if !self.dirty || self.buffer.is_empty() {
            return None;
        }
        let last = self.last_event_instant?;
        if now.saturating_duration_since(last) < Duration::from_micros(BURST_PAUSE_US) {
            return None;
        }
        self.dirty = false;
        Some(StagedBurstBatch {
            host_app: self.effective_host(""),
            events: self.buffer.clone(),
            session_id: self.current_session_id(),
        })
    }

    pub fn flush_remaining(&mut self) -> Option<StagedBurstBatch> {
        if self.buffer.is_empty() {
            return None;
        }
        let host = self.effective_host("");
        Some(self.drain_batch(host))
    }
}

fn try_stage_via_daemon(
    socket_path: &Path,
    req: &StageSensorBurstRequest,
) -> Option<Result<StageSensorBurstOutcome, String>> {
    let params = serde_json::to_value(req).ok()?;
    crate::try_daemon_rpc_with_timeout(
        socket_path,
        "stage_sensor_burst",
        params,
        Some(Duration::from_secs(5)),
    )
}

pub(crate) fn stage_burst_to_vault(
    cfg: &VaultRuntimeConfig,
    req: StageSensorBurstRequest,
) -> Result<StageSensorBurstOutcome, String> {
    if let Some(res) = try_stage_via_daemon(&cfg.socket_path, &req) {
        return res;
    }
    let vault = open_configured_vault(cfg)?;
    let res = vault
        .stage_sensor_burst(req)
        .map_err(|e| format!("failed to stage sensor burst: {e}"));
    let _ = vault.close();
    res
}

fn parse_allowlist(raw: Option<&str>) -> BTreeSet<String> {
    match raw {
        Some(list) => list
            .split(',')
            .map(normalize_sensor_host_app)
            .filter(|s| !s.is_empty())
            .collect(),
        None => DEFAULT_ALLOWLIST.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn run_stdin_sensor(
    cfg: &VaultRuntimeConfig,
    allowlist: BTreeSet<String>,
    flush_on_eof: bool,
    json_out: bool,
) -> Result<(), String> {
    let mut acc = SensorAccumulator::new(allowlist);
    let mut events_processed = 0usize;
    let mut bursts_evaluated = 0usize;
    let mut bursts_staged = 0usize;
    let mut outcomes = Vec::new();

    let stdin = io::stdin();
    for (line_idx, line_res) in stdin.lock().lines().enumerate() {
        let line = line_res.map_err(|e| format!("stdin read failed: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let ev: SensorKeyEvent = serde_json::from_str(trimmed)
            .map_err(|e| format!("invalid sensor event JSON at line {}: {e}", line_idx + 1))?;
        events_processed += 1;
        if let Some(batch) = acc.push(ev) {
            let outcome = stage_burst_to_vault(
                cfg,
                StageSensorBurstRequest {
                    host_app: batch.host_app,
                    submitted_at_ms: Some(now_ms()),
                    events: batch.events,
                    session_id: Some(batch.session_id),
                },
            )?;
            bursts_evaluated += 1;
            if outcome.staged {
                bursts_staged += 1;
            }
            outcomes.push(outcome);
        }
    }

    if flush_on_eof {
        if let Some(batch) = acc.flush_remaining() {
            let outcome = stage_burst_to_vault(
                cfg,
                StageSensorBurstRequest {
                    host_app: batch.host_app,
                    submitted_at_ms: Some(now_ms()),
                    events: batch.events,
                    session_id: Some(batch.session_id),
                },
            )?;
            bursts_evaluated += 1;
            if outcome.staged {
                bursts_staged += 1;
            }
            outcomes.push(outcome);
        }
    }

    let summary = StdinSensorSummary {
        backend: "stdin",
        events_processed,
        bursts_evaluated,
        bursts_staged,
        outcomes,
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "Processed {} sensor events -> {} bursts evaluated, {} staged (human_traced ready)",
            summary.events_processed, summary.bursts_evaluated, summary.bursts_staged
        );
    }
    Ok(())
}

// ---- Native macOS Listen-Only CGEventTap Backend (Zero External Crates) ---------------------

#[cfg(target_os = "macos")]
mod macos_backend {
    use std::collections::{BTreeSet, HashMap};
    use std::ffi::{c_char, c_void, CStr};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use stet_vault::v8::daemon::VaultRuntimeConfig;
    use stet_vault::v8::{
        now_ms, resolve_sensor_host_app, SensorKeyEvent, SensorKeyKind, StageSensorBurstRequest,
    };

    use super::{stage_burst_to_vault, SensorAccumulator, StagedBurstBatch};

    type CGEventTapProxy = *mut c_void;
    type CGEventRef = *mut c_void;
    type CFMachPortRef = *mut c_void;
    type CFRunLoopSourceRef = *mut c_void;
    type CFRunLoopRef = *mut c_void;
    type CFStringRef = *const c_void;

    type CGEventTapCallBack = extern "C" fn(
        proxy: CGEventTapProxy,
        event_type: u32,
        event: CGEventRef,
        user_info: *mut c_void,
    ) -> CGEventRef;

    const K_CG_SESSION_EVENT_TAP: u32 = 1;
    const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
    const K_CG_EVENT_TAP_OPTION_LISTEN_ONLY: u32 = 1;
    const K_CG_EVENT_KEY_DOWN: u32 = 10;
    const K_CG_EVENT_KEY_UP: u32 = 11;
    const K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
    const K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
    const K_CG_KEYBOARD_EVENT_AUTOREPEAT: u32 = 8;
    const K_CG_KEYBOARD_EVENT_KEYCODE: u32 = 9;
    const MAX_HELD_SLOTS: u8 = 32;

    const FLAG_SHIFT: u64 = 0x0002_0000;
    const FLAG_CONTROL: u64 = 0x0004_0000;
    const FLAG_COMMAND: u64 = 0x0010_0000;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPreflightListenEventAccess() -> bool;
        fn CGRequestListenEventAccess() -> bool;
        fn CGEventTapCreate(
            tap: u32,
            place: u32,
            options: u32,
            events_of_interest: u64,
            callback: CGEventTapCallBack,
            user_info: *mut c_void,
        ) -> CFMachPortRef;
        fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
        fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
        fn CGEventGetFlags(event: CGEventRef) -> u64;
        fn CGEventGetTimestamp(event: CGEventRef) -> u64;
    }

    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn IsSecureEventInputEnabled() -> u8;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopCommonModes: CFStringRef;
        fn CFMachPortCreateRunLoopSource(
            allocator: *const c_void,
            port: CFMachPortRef,
            order: isize,
        ) -> CFRunLoopSourceRef;
        fn CFRunLoopGetCurrent() -> CFRunLoopRef;
        fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
        fn CFRunLoopRun();
    }

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {}

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
        fn objc_msgSend();
    }

    pub fn input_monitoring_granted() -> bool {
        unsafe { CGPreflightListenEventAccess() }
    }

    pub fn request_input_monitoring() -> bool {
        unsafe { CGRequestListenEventAccess() }
    }

    pub fn secure_input_enabled() -> bool {
        unsafe { IsSecureEventInputEnabled() != 0 }
    }

    unsafe fn nsstring_to_rust(ns_str: *mut c_void) -> Option<String> {
        if ns_str.is_null() {
            return None;
        }
        let send_cstr: extern "C" fn(*mut c_void, *mut c_void) -> *const c_char =
            std::mem::transmute(objc_msgSend as *const ());
        let cstr = send_cstr(ns_str, sel_registerName(c"UTF8String".as_ptr()));
        if cstr.is_null() {
            return None;
        }
        let s = CStr::from_ptr(cstr).to_string_lossy().into_owned();
        if s.trim().is_empty() {
            None
        } else {
            Some(s)
        }
    }

    /// Read the focused macOS application's localized display name and bundle identifier via
    /// `NSWorkspace` without spawning any subprocess.
    pub fn frontmost_app_identity() -> (Option<String>, Option<String>) {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let send_obj: extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());

            let cls = objc_getClass(c"NSWorkspace".as_ptr());
            let mut app_name = None;
            let mut bundle_id = None;
            if !cls.is_null() {
                let ws = send_obj(cls, sel_registerName(c"sharedWorkspace".as_ptr()));
                if !ws.is_null() {
                    let app = send_obj(ws, sel_registerName(c"frontmostApplication".as_ptr()));
                    if !app.is_null() {
                        let name_obj = send_obj(app, sel_registerName(c"localizedName".as_ptr()));
                        app_name = nsstring_to_rust(name_obj);
                        let bid_obj = send_obj(app, sel_registerName(c"bundleIdentifier".as_ptr()));
                        bundle_id = nsstring_to_rust(bid_obj);
                    }
                }
            }
            objc_autoreleasePoolPop(pool);
            (app_name, bundle_id)
        }
    }

    pub fn frontmost_host_tag() -> Option<String> {
        let (name, bundle_id) = frontmost_app_identity();
        resolve_sensor_host_app(name.as_deref(), bundle_id.as_deref())
    }

    /// Map a macOS virtual keycode + modifier flags strictly to an anonymous timing category.
    /// NEVER decodes or records typed letters/characters.
    fn classify_macos_key(keycode: i64, flags: u64) -> Option<(SensorKeyKind, u32)> {
        let cmd = (flags & FLAG_COMMAND) != 0;
        let ctrl = (flags & FLAG_CONTROL) != 0;
        let shift = (flags & FLAG_SHIFT) != 0;

        // Backspace (51) or Forward Delete (117)
        if keycode == 51 || keycode == 117 {
            return Some((SensorKeyKind::Delete, 1));
        }
        // Cmd+V (keycode 9) -> Paste
        if cmd && keycode == 9 {
            return Some((SensorKeyKind::Paste, 32));
        }
        // Cmd+Shift+Z (keycode 6 + shift) -> Redo; Cmd+Z -> Undo
        if cmd && keycode == 6 {
            return if shift {
                Some((SensorKeyKind::Redo, 1))
            } else {
                Some((SensorKeyKind::Undo, 1))
            };
        }
        // Return (36) or Keypad Enter (76) without Shift -> Submit
        if (keycode == 36 || keycode == 76) && !shift && !cmd && !ctrl {
            return Some((SensorKeyKind::Submit, 1));
        }
        // Ignore Command/Control shortcuts and navigation/function/escape/modifier keys.
        if cmd || ctrl {
            return None;
        }
        if matches!(
            keycode,
            48 | 53 | 54..=63 | 71 | 96..=116 | 118..=126
        ) {
            return None;
        }
        Some((SensorKeyKind::Insert, 1))
    }

    enum TapMessage {
        Event(SensorKeyEvent),
        SecureInputReset,
    }

    struct TapContext {
        tap: CFMachPortRef,
        tx: mpsc::SyncSender<TapMessage>,
        last_app_check: Instant,
        cached_app: String,
        /// Ephemeral in-RAM map of currently physically depressed keycode -> anonymous slot
        /// (`0..32`). Never persisted or serialized; cleared on Secure Input, app switch, or Submit.
        held_slots: HashMap<i64, u8>,
    }

    fn alloc_anonymous_slot(held: &HashMap<i64, u8>) -> Option<u8> {
        let mut used = 0u32;
        for &slot in held.values() {
            if slot < MAX_HELD_SLOTS {
                used |= 1u32 << slot;
            }
        }
        (0..MAX_HELD_SLOTS).find(|&s| (used & (1u32 << s)) == 0)
    }

    extern "C" fn tap_callback(
        _proxy: CGEventTapProxy,
        event_type: u32,
        event: CGEventRef,
        user_info: *mut c_void,
    ) -> CGEventRef {
        if user_info.is_null() {
            return event;
        }
        let ctx = unsafe { &mut *(user_info as *mut TapContext) };

        if event_type == K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT
            || event_type == K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT
        {
            if !ctx.tap.is_null() {
                unsafe { CGEventTapEnable(ctx.tap, true) };
            }
            return event;
        }
        if event_type != K_CG_EVENT_KEY_DOWN && event_type != K_CG_EVENT_KEY_UP {
            return event;
        }

        // Hard privacy gate: NEVER time events while macOS Secure Input (password/sudo/Keychain)
        // is active, and reset any partial prompt buffer + held key slots immediately.
        if secure_input_enabled() {
            ctx.held_slots.clear();
            let _ = ctx.tx.try_send(TapMessage::SecureInputReset);
            return event;
        }

        let keycode = unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) };
        let t_us = unsafe { CGEventGetTimestamp(event) } / 1_000;

        if event_type == K_CG_EVENT_KEY_UP {
            if let Some(slot) = ctx.held_slots.remove(&keycode) {
                if !ctx.cached_app.is_empty() {
                    let _ = ctx.tx.try_send(TapMessage::Event(SensorKeyEvent {
                        t_us,
                        kind: SensorKeyKind::KeyUp,
                        chars: 0,
                        app: ctx.cached_app.clone(),
                        slot: Some(slot),
                    }));
                }
            }
            return event;
        }

        let is_autorepeat =
            unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_AUTOREPEAT) } != 0;
        let flags = unsafe { CGEventGetFlags(event) };
        let Some((kind, chars)) = classify_macos_key(keycode, flags) else {
            return event;
        };

        // Ignore OS key auto-repeats on typing inserts for dwell/flight integrity (TRACE_SCHEMA §4).
        if is_autorepeat && kind == SensorKeyKind::Insert {
            return event;
        }

        if ctx.last_app_check.elapsed().as_millis() >= 200 || ctx.cached_app.is_empty() {
            let next_app = frontmost_host_tag().unwrap_or_default();
            if next_app != ctx.cached_app {
                ctx.held_slots.clear();
                ctx.cached_app = next_app;
            }
            ctx.last_app_check = Instant::now();
        }
        if ctx.cached_app.is_empty() {
            return event;
        }

        let slot = if kind == SensorKeyKind::Insert {
            if ctx.held_slots.len() >= usize::from(MAX_HELD_SLOTS) {
                ctx.held_slots.clear();
            }
            if let Some(&existing) = ctx.held_slots.get(&keycode) {
                Some(existing)
            } else if let Some(fresh) = alloc_anonymous_slot(&ctx.held_slots) {
                ctx.held_slots.insert(keycode, fresh);
                Some(fresh)
            } else {
                None
            }
        } else {
            if kind == SensorKeyKind::Submit {
                ctx.held_slots.clear();
            }
            None
        };

        let _ = ctx.tx.try_send(TapMessage::Event(SensorKeyEvent {
            t_us,
            kind,
            chars,
            app: ctx.cached_app.clone(),
            slot,
        }));
        event
    }

    pub fn run_macos_sensor(
        cfg: VaultRuntimeConfig,
        allowlist: BTreeSet<String>,
        request_permission: bool,
    ) -> Result<(), String> {
        if !input_monitoring_granted() {
            if request_permission {
                let _ = request_input_monitoring();
            }
            return Err(
                "macOS Input Monitoring permission is not yet granted for this terminal / `stet` binary.\n\
                 Grant access in: System Settings -> Privacy & Security -> Input Monitoring,\n\
                 then re-run `stet sensor` (or use `stet sensor --backend stdin` with zero OS permissions)."
                    .into(),
            );
        }

        let (tx, rx) = mpsc::sync_channel::<TapMessage>(2048);
        let allow_display: Vec<String> = allowlist.iter().cloned().collect();
        let worker_cfg = cfg.clone();

        thread::spawn(move || {
            let mut acc = SensorAccumulator::new(allowlist);
            let log_and_stage = |batch: StagedBurstBatch| {
                let host_app = batch.host_app.clone();
                match stage_burst_to_vault(
                    &worker_cfg,
                    StageSensorBurstRequest {
                        host_app: batch.host_app,
                        submitted_at_ms: Some(now_ms()),
                        events: batch.events,
                        session_id: Some(batch.session_id),
                    },
                ) {
                    Ok(out) if out.staged => {
                        let hash_short = out
                            .trace_commitment
                            .as_ref()
                            .map(|c| &c.trace_root_hash[..12])
                            .unwrap_or("-");
                        if let Some(ref bio) = out.biometrics {
                            let dwell_ms = bio
                                .dwell
                                .p50_us
                                .map(|us| format!("{}ms", us / 1_000))
                                .unwrap_or_else(|| "-".to_owned());
                            let flight_ms = bio
                                .flight
                                .p50_us
                                .map(|us| format!("{}ms", us / 1_000))
                                .unwrap_or_else(|| "-".to_owned());
                            let rollover_pct = bio
                                .rollover_rate
                                .map(|r| format!("{:.0}%", r * 100.0))
                                .unwrap_or_else(|| "-".to_owned());
                            eprintln!(
                                "[stet-sensor] staged {} burst ({host_app}): typed={} del={} bursts={} dwell_p50={dwell_ms} flight_p50={flight_ms} rollover={rollover_pct} rbreaks={} stalls={} posture={} hash={hash_short}…",
                                bio.biometric_level,
                                out.typed_chars,
                                out.deleted_chars,
                                out.burst_count,
                                bio.rhythm_breaks,
                                bio.stall_gaps,
                                bio.posture,
                            );
                        } else {
                            eprintln!(
                                "[stet-sensor] staged human_traced burst ({host_app}): typed={} del={} bursts={} friction={} hash={hash_short}…",
                                out.typed_chars,
                                out.deleted_chars,
                                out.burst_count,
                                out.high_friction_bursts
                            );
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        eprintln!("[stet-sensor] stage warning: {err}");
                    }
                }
            };

            loop {
                // Zero-CPU block when idle; wake every 500ms only while a burst is pending so
                // 4.1s idle checkpoints flush cleanly for mouse-submitted or abandoned drafts.
                let next_msg = if acc.has_dirty_pending() {
                    match rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(msg) => Some(msg),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Some(batch) = acc.flush_if_wall_idle(Instant::now()) {
                                log_and_stage(batch);
                            }
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match rx.recv() {
                        Ok(msg) => Some(msg),
                        Err(_) => break,
                    }
                };

                if let Some(msg) = next_msg {
                    match msg {
                        TapMessage::SecureInputReset => acc.clear(),
                        TapMessage::Event(ev) => {
                            if let Some(batch) = acc.push(ev) {
                                log_and_stage(batch);
                            }
                        }
                    }
                }
            }
        });

        let ctx_box = Box::new(TapContext {
            tap: std::ptr::null_mut(),
            tx,
            last_app_check: Instant::now(),
            cached_app: frontmost_host_tag().unwrap_or_default(),
            held_slots: HashMap::new(),
        });
        let ctx_ptr = Box::into_raw(ctx_box);

        let mask = (1u64 << K_CG_EVENT_KEY_DOWN) | (1u64 << K_CG_EVENT_KEY_UP);
        let tap = unsafe {
            CGEventTapCreate(
                K_CG_SESSION_EVENT_TAP,
                K_CG_HEAD_INSERT_EVENT_TAP,
                K_CG_EVENT_TAP_OPTION_LISTEN_ONLY,
                mask,
                tap_callback,
                ctx_ptr as *mut c_void,
            )
        };
        if tap.is_null() {
            unsafe {
                drop(Box::from_raw(ctx_ptr));
            }
            return Err(
                "CGEventTapCreate returned null — verify Input Monitoring permission in System Settings -> Privacy & Security -> Input Monitoring."
                    .into(),
            );
        }
        unsafe {
            (*ctx_ptr).tap = tap;
            let source = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
            let rl = CFRunLoopGetCurrent();
            CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
            CGEventTapEnable(tap, true);
            eprintln!(
                "stet sensor listening (macOS CGEventTap keyDown+keyUp L0 biometrics, listen-only, secure-input guarded, apps=[{}]) — Ctrl+C to stop",
                allow_display.join(", ")
            );
            CFRunLoopRun();
        }
        Ok(())
    }
}

pub fn run_sensor_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut backend = SensorBackend::Auto;
    let mut status_only = false;
    let mut request_permission = false;
    let mut flush_on_eof = false;
    let mut apps_raw: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: stet sensor [--status] [--backend <auto|macos|stdin>] \
                     [--apps <comma,separated,apps>] [--request-permission] [--flush-on-eof]\n\n\
                     Privacy-first prompt keystroke-timing sensor (`stet.trace.v1`). Never records typed\n\
                     characters; hard-disabled on password fields; stages short-TTL Merkle commitments\n\
                     in SQLCipher consumed automatically by Antigravity, Hermes & Codex prompt hooks."
                );
                return Ok(());
            }
            "--status" => {
                status_only = true;
                i += 1;
            }
            "--request-permission" => {
                request_permission = true;
                i += 1;
            }
            "--flush-on-eof" => {
                flush_on_eof = true;
                i += 1;
            }
            "--backend" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--backend requires auto|macos|stdin")?;
                backend = SensorBackend::parse(v).ok_or_else(|| {
                    format!("unknown --backend `{v}` (expected auto|macos|stdin)")
                })?;
                i += 2;
            }
            "--apps" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--apps requires a comma-separated list")?;
                apps_raw = Some(v.clone());
                i += 2;
            }
            other => return Err(format!("unknown `stet sensor` flag `{other}`")),
        }
    }

    let allowlist = parse_allowlist(apps_raw.as_deref());
    let cfg = resolve_vault_runtime_config(vault_override, None, true)?;

    if status_only {
        let vault = open_configured_vault(&cfg)?;
        let pending = vault
            .staged_sensor_trace_count()
            .map_err(|e| e.to_string())?;
        let _ = vault.close();

        #[cfg(target_os = "macos")]
        let (native_avail, granted, secure, frontmost, frontmost_bundle, frontmost_host) = {
            let (name, bid) = macos_backend::frontmost_app_identity();
            let host = stet_vault::v8::resolve_sensor_host_app(name.as_deref(), bid.as_deref());
            (
                true,
                Some(macos_backend::input_monitoring_granted()),
                Some(macos_backend::secure_input_enabled()),
                name,
                bid,
                host,
            )
        };
        #[cfg(not(target_os = "macos"))]
        let (native_avail, granted, secure, frontmost, frontmost_bundle, frontmost_host) =
            (false, None, None, None, None, None);

        let report = SensorStatusReport {
            platform: std::env::consts::OS,
            native_backend_available: native_avail,
            stdin_backend_available: true,
            input_monitoring_granted: granted,
            secure_input_active: secure,
            frontmost_app: frontmost,
            frontmost_bundle_id: frontmost_bundle,
            frontmost_host,
            allowlisted_apps: allowlist.into_iter().collect(),
            vault_db: cfg.db_path.display().to_string(),
            ipc_socket: cfg.socket_path.display().to_string(),
            staged_traces_pending: pending,
        };
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
            );
        } else {
            println!(
                "platform={} native_backend={} stdin_backend=true input_monitoring={:?} secure_input={:?} frontmost={:?} bundle={:?} host={:?} staged_pending={}",
                report.platform,
                report.native_backend_available,
                report.input_monitoring_granted,
                report.secure_input_active,
                report.frontmost_app,
                report.frontmost_bundle_id,
                report.frontmost_host,
                report.staged_traces_pending
            );
            println!("allowlisted_apps={}", report.allowlisted_apps.join(", "));
        }
        return Ok(());
    }

    match backend {
        SensorBackend::Stdin => run_stdin_sensor(&cfg, allowlist, flush_on_eof, json_out),
        SensorBackend::Auto | SensorBackend::MacOs => {
            #[cfg(target_os = "macos")]
            {
                macos_backend::run_macos_sensor(cfg, allowlist, request_permission)
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = request_permission;
                Err(format!(
                    "native OS keystroke backend is not yet implemented on `{}`; use `stet sensor --backend stdin` to feed portable JSONL timing events from any editor, terminal wrapper, or browser plugin.",
                    std::env::consts::OS
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_ev(t_us: u64, kind: SensorKeyKind, app: &str) -> SensorKeyEvent {
        SensorKeyEvent {
            t_us,
            kind,
            chars: if kind == SensorKeyKind::KeyUp { 0 } else { 1 },
            app: app.to_owned(),
            slot: None,
        }
    }

    #[test]
    fn burst_idle_checkpoint_throttles_and_merges_with_submit_under_same_session() {
        let mut allow = BTreeSet::new();
        allow.insert("antigravity".to_owned());
        let mut acc = SensorAccumulator::new(allow);

        // Typing burst 1 ("go" -> 2 keys): zero writes during active typing.
        assert!(acc
            .push(key_ev(1_000_000, SensorKeyKind::Insert, "Antigravity"))
            .is_none());
        assert!(acc
            .push(key_ev(1_080_000, SensorKeyKind::Insert, "Antigravity"))
            .is_none());
        assert!(acc.has_dirty_pending());

        // Before 4.1s pause: throttled (no checkpoint yet).
        assert!(acc
            .flush_if_burst_idle(1_080_000 + BURST_PAUSE_US - 1)
            .is_none());

        // At 4.1s pause: emits exactly ONE checkpoint while retaining the buffer.
        let cp1 = acc
            .flush_if_burst_idle(1_080_000 + BURST_PAUSE_US)
            .expect("burst idle checkpoint must fire once");
        assert_eq!(cp1.host_app, "antigravity");
        assert_eq!(cp1.events.len(), 2);
        assert!(!acc.has_dirty_pending());

        // Repeated idle ticks without new keys emit nothing (throttled!).
        assert!(acc
            .flush_if_burst_idle(1_080_000 + BURST_PAUSE_US * 3)
            .is_none());

        // Burst 2 resumes, then Submit emits ALL events across both bursts under the SAME session_id
        // so SQLCipher replaces the checkpoint in-place instead of fragmenting rows.
        assert!(acc
            .push(key_ev(6_000_000, SensorKeyKind::Insert, "Antigravity"))
            .is_none());
        let submitted = acc
            .push(key_ev(6_100_000, SensorKeyKind::Submit, "Antigravity"))
            .expect("submit must drain full multi-burst buffer");
        assert_eq!(submitted.session_id, cp1.session_id);
        assert_eq!(submitted.events.len(), 3);
        assert!(!acc.has_dirty_pending());

        // Next prompt gets a fresh session_id.
        assert!(acc
            .push(key_ev(7_000_000, SensorKeyKind::Insert, "Antigravity"))
            .is_none());
        let next = acc
            .push(key_ev(7_050_000, SensorKeyKind::Submit, "Antigravity"))
            .expect("1-char prompt must emit cleanly");
        assert_ne!(next.session_id, submitted.session_id);
        assert_eq!(next.events.len(), 1);
    }

    #[test]
    fn app_switch_flushes_dirty_draft_and_clear_suppresses_passwords() {
        let mut allow = BTreeSet::new();
        allow.insert("antigravity".to_owned());
        allow.insert("hermes".to_owned());
        let mut acc = SensorAccumulator::new(allow);

        // Type short prompt in Antigravity, then switch to Hermes without pressing Enter.
        assert!(acc
            .push(key_ev(1_000_000, SensorKeyKind::Insert, "Antigravity"))
            .is_none());
        assert!(acc
            .push(key_ev(1_050_000, SensorKeyKind::Insert, "Antigravity"))
            .is_none());
        let flushed = acc
            .push(key_ev(2_000_000, SensorKeyKind::Insert, "Hermes"))
            .expect("switching apps must flush dirty previous draft");
        assert_eq!(flushed.host_app, "antigravity");
        assert_eq!(flushed.events.len(), 2);

        // Switching to a non-allowlisted app flushes the Hermes draft without recording the disallowed key.
        let flushed2 = acc
            .push(key_ev(3_000_000, SensorKeyKind::Insert, "1Password"))
            .expect("switching to non-allowlisted app flushes previous allowlisted draft");
        assert_eq!(flushed2.host_app, "hermes");
        assert_eq!(flushed2.events.len(), 1);
        assert!(!acc.has_dirty_pending());

        // Secure Input / password `clear()` must discard without flushing.
        assert!(acc
            .push(key_ev(4_000_000, SensorKeyKind::Insert, "Hermes"))
            .is_none());
        acc.clear();
        assert!(!acc.has_dirty_pending());
        assert!(acc
            .flush_if_burst_idle(4_000_000 + BURST_PAUSE_US * 2)
            .is_none());
        assert!(acc.flush_remaining().is_none());
    }

    #[test]
    fn default_allowlist_includes_all_harnesses_and_stages_codex_and_keyup_bursts() {
        let allow = parse_allowlist(None);
        for host in [
            "antigravity",
            "claude-code",
            "codex",
            "cursor",
            "dsh",
            "gemini",
            "grok",
            "hermes",
            "obsidian",
            "terminal",
            "z.ai",
        ] {
            assert!(
                allow.contains(host),
                "missing default allowlist host {host}"
            );
        }
        let mut acc = SensorAccumulator::new(allow);
        // Stray key_up before any typing is safely ignored.
        assert!(acc
            .push(SensorKeyEvent {
                t_us: 900_000,
                kind: SensorKeyKind::KeyUp,
                chars: 0,
                app: "com.openai.codex".into(),
                slot: Some(0),
            })
            .is_none());
        assert!(!acc.has_dirty_pending());

        assert!(acc
            .push(SensorKeyEvent {
                t_us: 1_000_000,
                kind: SensorKeyKind::Insert,
                chars: 1,
                app: "com.openai.codex".into(),
                slot: Some(0),
            })
            .is_none());
        assert!(acc
            .push(SensorKeyEvent {
                t_us: 1_070_000,
                kind: SensorKeyKind::KeyUp,
                chars: 0,
                app: "com.openai.codex".into(),
                slot: Some(0),
            })
            .is_none());
        assert!(acc
            .push(SensorKeyEvent {
                t_us: 1_120_000,
                kind: SensorKeyKind::Insert,
                chars: 1,
                app: "com.openai.codex".into(),
                slot: Some(0),
            })
            .is_none());
        assert!(acc
            .push(SensorKeyEvent {
                t_us: 1_195_000,
                kind: SensorKeyKind::KeyUp,
                chars: 0,
                app: "com.openai.codex".into(),
                slot: Some(0),
            })
            .is_none());
        let batch = acc
            .push(key_ev(1_250_000, SensorKeyKind::Submit, "com.openai.codex"))
            .expect("codex burst must emit on submit");
        assert_eq!(batch.host_app, "codex");
        assert_eq!(batch.events.len(), 4);
    }
}
