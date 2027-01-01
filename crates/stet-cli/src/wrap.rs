//! `stet wrap` — zero-permission portable POSIX PTY wrapper for CLI AI agents (`hermes`,
//! `claude`, `codex`, `gemini`, etc.).
//!
//! Transparency & privacy invariants:
//! - Allocates a real PTY so interactive TUIs (`prompt_toolkit`, `ink`, `ratatui`, readline) work
//!   identically, including raw mode, window resize (`SIGWINCH`), and exact child exit codes.
//! - NEVER records, logs, or persists typed characters — only anonymous timing categories
//!   (`SensorKeyKind::{Insert, Delete, Paste, Undo, Submit}`) compiled into zero-knowledge
//!   `stet.trace.v1` commitments via `stage_sensor_burst`.
//! - Automatically detects canonical no-echo password prompts (`ICANON && !ECHO`, e.g. `sudo`,
//!   `ssh`, `getpass`, `read -s`) and clears/pauses timing capture while active.
//! - Distinguishes bracketed pastes (`ESC[200~...ESC[201~`) and bulk unbracketed pastes from
//!   genuine typing, ignores navigation/mouse/focus/OSC escape sequences, and keeps multiline
//!   keys (`Shift+Enter`, `Alt+Enter`, `Ctrl+J`) from prematurely splitting a prompt burst.

use std::path::Path;

use stet_vault::v8::{normalize_sensor_host_app, SensorKeyEvent, SensorKeyKind};

const BULK_PASTE_THRESHOLD_CHARS: u32 = 8;
const MAX_ESC_PARAMS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WrapArgs {
    pub host_override: Option<String>,
    pub quiet: bool,
    pub force_nest: bool,
    pub show_help: bool,
    pub program: String,
    pub program_args: Vec<String>,
}

pub(crate) fn parse_wrap_args(args: &[String]) -> Result<WrapArgs, String> {
    let mut host_override = None;
    let mut quiet = false;
    let mut force_nest = false;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                return Ok(WrapArgs {
                    host_override,
                    quiet,
                    force_nest,
                    show_help: true,
                    program: String::new(),
                    program_args: Vec::new(),
                });
            }
            "--host" => {
                let v = args
                    .get(i + 1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .ok_or("`--host` requires a non-empty host name")?;
                host_override = Some(v.to_owned());
                i += 2;
            }
            "--quiet" | "-q" => {
                quiet = true;
                i += 1;
            }
            "--force-nest" => {
                force_nest = true;
                i += 1;
            }
            "--" => {
                i += 1;
                break;
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown `stet wrap` flag `{other}` (use `--` before child flags)"
                ));
            }
            _ => break,
        }
    }

    let Some(program) = args.get(i).cloned() else {
        return Err("usage: stet wrap [--host <name>] [--quiet] [--] <command> [args...]".into());
    };
    if program.trim().is_empty() {
        return Err("wrapped command must not be empty".into());
    }
    let program_args = args[i + 1..].to_vec();
    Ok(WrapArgs {
        host_override,
        quiet,
        force_nest,
        show_help: false,
        program,
        program_args,
    })
}

/// Infer canonical Stet host tag from an explicit `--host` override or the wrapped binary name.
pub(crate) fn infer_wrap_host(host_override: Option<&str>, program: &str) -> String {
    if let Some(explicit) = host_override.map(str::trim).filter(|s| !s.is_empty()) {
        return normalize_sensor_host_app(explicit);
    }
    let base = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program);
    let norm = normalize_sensor_host_app(base);
    if norm.is_empty() || norm == "any" {
        "terminal".to_owned()
    } else {
        norm
    }
}

/// Action emitted by [`PtyKeyParser`] for one terminal input sequence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PtyParseAction {
    Event(SensorKeyEvent),
    /// User aborted/cancelled the in-progress prompt (`Ctrl+C` / `Ctrl+D`).
    CancelLine,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ParserState {
    Normal,
    Esc,
    Csi(Vec<u8>),
    Ss3,
    Osc {
        saw_esc: bool,
    },
    BracketedPaste {
        chars: u32,
        esc_buf: Vec<u8>,
        utf8_remaining: u8,
    },
}

/// Deterministic, character-free ANSI/VT stdin parser for [`stet wrap`].
///
/// Consumes raw terminal input bytes and emits only anonymous [`SensorKeyEvent`] timing categories
/// (plus `CancelLine` on `Ctrl+C`/`Ctrl+D`). Never buffers or retains user text.
pub(crate) struct PtyKeyParser {
    host_app: String,
    stdin_is_tty: bool,
    state: ParserState,
    utf8_remaining: u8,
    last_was_cr: bool,
}

impl PtyKeyParser {
    pub(crate) fn new(host_app: impl Into<String>, stdin_is_tty: bool) -> Self {
        Self {
            host_app: host_app.into(),
            stdin_is_tty,
            state: ParserState::Normal,
            utf8_remaining: 0,
            last_was_cr: false,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.state = ParserState::Normal;
        self.utf8_remaining = 0;
        self.last_was_cr = false;
    }

    fn make_event(&self, t_us: u64, kind: SensorKeyKind, chars: u32) -> PtyParseAction {
        PtyParseAction::Event(SensorKeyEvent {
            t_us,
            kind,
            chars: chars.max(1),
            app: self.host_app.clone(),
            slot: None,
        })
    }

    /// Feed one `read()` chunk from stdin along with its monotonic microsecond timestamp.
    pub(crate) fn feed_chunk(&mut self, bytes: &[u8], t_us: u64) -> Vec<PtyParseAction> {
        if bytes.is_empty() {
            return Vec::new();
        }

        // Fast-path unbracketed bulk-paste detector: when stdin is an interactive TTY in `Normal`
        // state and a single `read()` delivers >= BULK_PASTE_THRESHOLD_CHARS printable/whitespace
        // chars (excluding one optional trailing CR/LF/CRLF) with no escape or edit/cancel control
        // bytes, classify the pasted body as Paste rather than single-microsecond typing, and emit
        // Submit afterwards only when terminated by a trailing CR (or LF on non-TTY).
        if self.stdin_is_tty
            && self.state == ParserState::Normal
            && self.utf8_remaining == 0
            && !bytes
                .iter()
                .any(|&b| b == 0x7F || (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r')))
        {
            if let Ok(s) = std::str::from_utf8(bytes) {
                let (body, trailing_submit, ends_with_bare_cr) =
                    if let Some(stripped) = s.strip_suffix("\r\n") {
                        (stripped, true, false)
                    } else if let Some(stripped) = s.strip_suffix('\r') {
                        (stripped, true, true)
                    } else if let Some(stripped) = s.strip_suffix('\n') {
                        (stripped, !self.stdin_is_tty, false)
                    } else {
                        (s, false, false)
                    };
                let char_count = u32::try_from(body.chars().count()).unwrap_or(u32::MAX);
                if char_count >= BULK_PASTE_THRESHOLD_CHARS {
                    self.last_was_cr = ends_with_bare_cr;
                    let mut out = vec![self.make_event(t_us, SensorKeyKind::Paste, char_count)];
                    if trailing_submit {
                        out.push(self.make_event(t_us, SensorKeyKind::Submit, 1));
                    }
                    return out;
                }
            }
        }

        let mut out = Vec::new();
        for &b in bytes {
            self.feed_byte(b, t_us, &mut out);
        }
        out
    }

    fn feed_byte(&mut self, b: u8, t_us: u64, out: &mut Vec<PtyParseAction>) {
        match &mut self.state {
            ParserState::BracketedPaste {
                chars,
                esc_buf,
                utf8_remaining,
            } => {
                // Watch for bracketed paste end marker: `ESC [ 2 0 1 ~` (6 bytes).
                const END_SEQ: &[u8] = b"\x1b[201~";
                if esc_buf.is_empty() {
                    if b == 0x1B {
                        esc_buf.push(b);
                        return;
                    }
                } else {
                    let expected = END_SEQ[esc_buf.len()];
                    if b == expected {
                        esc_buf.push(b);
                        if esc_buf.len() == END_SEQ.len() {
                            let paste_chars = *chars;
                            self.state = ParserState::Normal;
                            self.last_was_cr = false;
                            if paste_chars > 0 {
                                out.push(self.make_event(t_us, SensorKeyKind::Paste, paste_chars));
                            }
                            return;
                        }
                        return;
                    } else {
                        // Partial match failed; count buffered bytes conservatively and reset.
                        esc_buf.clear();
                        if b == 0x1B {
                            esc_buf.push(b);
                            return;
                        }
                    }
                }

                if *utf8_remaining > 0 {
                    if (b & 0xC0) == 0x80 {
                        *utf8_remaining -= 1;
                        return;
                    }
                    *utf8_remaining = 0;
                }
                if b == b'\r' || b == b'\n' || b == b'\t' || (0x20..=0x7E).contains(&b) {
                    *chars = chars.saturating_add(1);
                } else if b >= 0xC0 {
                    *utf8_remaining = utf8_trailing_bytes(b);
                    *chars = chars.saturating_add(1);
                }
            }
            ParserState::Esc => {
                self.last_was_cr = false;
                match b {
                    b'[' => {
                        self.state = ParserState::Csi(Vec::with_capacity(16));
                    }
                    b'O' => {
                        self.state = ParserState::Ss3;
                    }
                    b']' => {
                        self.state = ParserState::Osc { saw_esc: false };
                    }
                    // Alt+Enter / Option+Enter -> multiline newline inside prompt (not Submit).
                    b'\r' | b'\n' => {
                        self.state = ParserState::Normal;
                        out.push(self.make_event(t_us, SensorKeyKind::Insert, 1));
                    }
                    // Alt+Backspace / Option+Backspace / Alt+D -> word delete.
                    0x7F | 0x08 | b'd' | b'D' => {
                        self.state = ParserState::Normal;
                        out.push(self.make_event(t_us, SensorKeyKind::Delete, 5));
                    }
                    // Other Alt+key bindings (navigation like Alt+B/Alt+F, etc.) -> ignore.
                    _ => {
                        self.state = ParserState::Normal;
                    }
                }
            }
            ParserState::Csi(params) => {
                if (0x40..=0x7E).contains(&b) {
                    let seq = std::mem::take(params);
                    self.state = ParserState::Normal;
                    self.handle_csi(&seq, b, t_us, out);
                } else if params.len() < MAX_ESC_PARAMS {
                    params.push(b);
                } else {
                    self.state = ParserState::Normal;
                }
            }
            ParserState::Ss3 => {
                // Single trailing byte (arrow/Home/End/F1-F4) — ignore cleanly.
                self.state = ParserState::Normal;
            }
            ParserState::Osc { saw_esc } => {
                if b == 0x07 || (*saw_esc && b == b'\\') {
                    self.state = ParserState::Normal;
                } else {
                    *saw_esc = b == 0x1B;
                }
            }
            ParserState::Normal => {
                if self.utf8_remaining > 0 {
                    if (b & 0xC0) == 0x80 {
                        self.utf8_remaining -= 1;
                        return;
                    }
                    self.utf8_remaining = 0;
                }

                let prev_cr = self.last_was_cr;
                self.last_was_cr = false;

                match b {
                    0x1B => {
                        self.state = ParserState::Esc;
                    }
                    // Enter (CR) -> Submit prompt burst.
                    b'\r' => {
                        self.last_was_cr = true;
                        out.push(self.make_event(t_us, SensorKeyKind::Submit, 1));
                    }
                    // LF: ignore second half of CRLF; on interactive TTY `Ctrl+J` inserts newline,
                    // while on non-TTY pipes LF terminates/submits a line.
                    b'\n' => {
                        if !prev_cr {
                            if self.stdin_is_tty {
                                out.push(self.make_event(t_us, SensorKeyKind::Insert, 1));
                            } else {
                                out.push(self.make_event(t_us, SensorKeyKind::Submit, 1));
                            }
                        }
                    }
                    // Backspace / DEL -> 1-char deletion.
                    0x7F | 0x08 => {
                        out.push(self.make_event(t_us, SensorKeyKind::Delete, 1));
                    }
                    // Ctrl+W (delete previous word).
                    0x17 => {
                        out.push(self.make_event(t_us, SensorKeyKind::Delete, 5));
                    }
                    // Ctrl+U (kill line backward).
                    0x15 => {
                        out.push(self.make_event(t_us, SensorKeyKind::Delete, 8));
                    }
                    // Ctrl+K (kill line forward).
                    0x0B => {
                        out.push(self.make_event(t_us, SensorKeyKind::Delete, 4));
                    }
                    // Ctrl+_ / Ctrl+/ (readline / prompt_toolkit undo).
                    0x1F => {
                        out.push(self.make_event(t_us, SensorKeyKind::Undo, 1));
                    }
                    // Ctrl+C / Ctrl+D -> cancel current prompt buffer.
                    0x03 | 0x04 => {
                        out.push(PtyParseAction::CancelLine);
                    }
                    // Printable ASCII (space through `~`) or Tab.
                    0x20..=0x7E | b'\t' => {
                        out.push(self.make_event(t_us, SensorKeyKind::Insert, 1));
                    }
                    // UTF-8 multi-byte leading byte -> count as 1 character.
                    0xC0..=0xFF => {
                        self.utf8_remaining = utf8_trailing_bytes(b);
                        out.push(self.make_event(t_us, SensorKeyKind::Insert, 1));
                    }
                    // Other control bytes (Ctrl+A, Ctrl+E, Ctrl+L, Ctrl+R, etc.) -> ignore.
                    _ => {}
                }
            }
        }
    }

    fn handle_csi(
        &mut self,
        params: &[u8],
        final_byte: u8,
        t_us: u64,
        out: &mut Vec<PtyParseAction>,
    ) {
        match (params, final_byte) {
            // Bracketed paste start: `ESC [ 2 0 0 ~`.
            (b"200", b'~') => {
                self.state = ParserState::BracketedPaste {
                    chars: 0,
                    esc_buf: Vec::with_capacity(6),
                    utf8_remaining: 0,
                };
            }
            // Forward Delete key: `ESC [ 3 ~` or modified `ESC [ 3 ; <mod> ~`.
            (p, b'~') if p == b"3" || p.starts_with(b"3;") => {
                out.push(self.make_event(t_us, SensorKeyKind::Delete, 1));
            }
            // xterm modifyOtherKeys Shift/Ctrl/Alt+Enter: `ESC [ 2 7 ; <mod> ; 1 3 ~`.
            (p, b'~') if p.starts_with(b"27;") && p.ends_with(b";13") => {
                out.push(self.make_event(t_us, SensorKeyKind::Insert, 1));
            }
            // Kitty keyboard protocol Enter: unmodified `ESC [ 1 3 u` submits;
            // modified `ESC [ 1 3 ; <mod> u` (Shift/Ctrl/Alt+Enter) inserts newline.
            (b"13", b'u') => {
                out.push(self.make_event(t_us, SensorKeyKind::Submit, 1));
            }
            (p, b'u') if p.starts_with(b"13;") => {
                out.push(self.make_event(t_us, SensorKeyKind::Insert, 1));
            }
            // Kitty keyboard protocol Backspace (`127 u` / `127 ; <mod> u`).
            (p, b'u') if p == b"127" || p.starts_with(b"127;") => {
                out.push(self.make_event(t_us, SensorKeyKind::Delete, 1));
            }
            // All other CSI sequences (arrows, Home/End, PageUp/Down, SGR mouse, focus, DA) ignored.
            _ => {}
        }
    }
}

fn utf8_trailing_bytes(lead: u8) -> u8 {
    if (lead & 0xE0) == 0xC0 {
        1
    } else if (lead & 0xF0) == 0xE0 {
        2
    } else if (lead & 0xF8) == 0xF0 {
        3
    } else {
        0
    }
}

fn print_wrap_help() {
    println!(
        "Usage: stet wrap [--host <name>] [--quiet] [--] <command> [args...]\n\n\
         Zero-permission portable POSIX PTY wrapper for CLI agents (Hermes, Claude Code, Codex, Gemini).\n\
         Timestamps anonymous keystroke dynamics in-process and stages zero-knowledge `stet.trace.v1`\n\
         commitments for prompt hooks (`PreInvocation` / `pre_llm_call`) without ever storing typed text.\n\n\
         OPTIONS:\n  \
           --host <name>   Override Stet host tag (default: inferred from <command>, e.g. `hermes`)\n  \
           -q, --quiet     Suppress diagnostic warnings on stderr\n  \
           --force-nest    Wrap even when STET_WRAP_ACTIVE=1 is already set\n  \
           -h, --help      Print this help\n\n\
         EXAMPLES:\n  \
           stet wrap -- hermes\n  \
           stet wrap -- claude --model sonnet\n  \
           alias hermes='stet wrap -- hermes'"
    );
}

#[cfg(unix)]
mod unix_pty {
    use std::collections::BTreeSet;
    use std::env;
    use std::io;
    use std::os::fd::{FromRawFd, OwnedFd, RawFd};
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;

    use stet_vault::v8::daemon::resolve_vault_runtime_config;
    use stet_vault::v8::{now_ms, StageSensorBurstRequest};

    use super::{infer_wrap_host, PtyKeyParser, PtyParseAction, WrapArgs};
    use crate::sensor::{stage_burst_to_vault, SensorAccumulator};

    static WINCH_PENDING: AtomicBool = AtomicBool::new(false);

    extern "C" fn handle_sigwinch(_sig: libc::c_int) {
        WINCH_PENDING.store(true, Ordering::Release);
    }

    struct RawModeGuard {
        fd: RawFd,
        original: Option<libc::termios>,
    }

    impl RawModeGuard {
        fn enter(fd: RawFd) -> Self {
            if unsafe { libc::isatty(fd) } != 1 {
                return Self { fd, original: None };
            }
            let mut orig: libc::termios = unsafe { std::mem::zeroed() };
            if unsafe { libc::tcgetattr(fd, &mut orig) } != 0 {
                return Self { fd, original: None };
            }
            let mut raw = orig;
            unsafe { libc::cfmakeraw(&mut raw) };
            if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &raw) } != 0 {
                return Self { fd, original: None };
            }
            Self {
                fd,
                original: Some(orig),
            }
        }

        fn is_tty(&self) -> bool {
            self.original.is_some()
        }
    }

    impl Drop for RawModeGuard {
        fn drop(&mut self) {
            if let Some(ref orig) = self.original {
                unsafe {
                    let _ = libc::tcsetattr(self.fd, libc::TCSAFLUSH, orig);
                }
            }
        }
    }

    fn current_winsize(fd: RawFd) -> libc::winsize {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        if unsafe { libc::isatty(fd) } == 1
            && unsafe { libc::ioctl(fd, libc::TIOCGWINSZ as _, &mut ws) } == 0
            && ws.ws_col > 0
            && ws.ws_row > 0
        {
            ws
        } else {
            libc::winsize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }
        }
    }

    fn install_sigwinch_handler() {
        WINCH_PENDING.store(false, Ordering::Release);
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = handle_sigwinch as *const () as usize;
            sa.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(libc::SIGWINCH, &sa, std::ptr::null_mut());
        }
    }

    /// True when the PTY is currently in canonical no-echo mode (`ICANON && !ECHO`), the standard
    /// POSIX state for `sudo`, `ssh`, `getpass`, and `read -s` password prompts.
    pub(crate) fn is_pty_password_mode(pty_fd: RawFd) -> bool {
        let mut term: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(pty_fd, &mut term) } != 0 {
            return false;
        }
        let icanon = (term.c_lflag & libc::ICANON) != 0;
        let echo = (term.c_lflag & libc::ECHO) != 0;
        icanon && !echo
    }

    fn write_all_fd(fd: RawFd, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let written =
                unsafe { libc::write(fd, data.as_ptr().cast::<libc::c_void>(), data.len()) };
            if written < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if written == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "zero-byte write on fd",
                ));
            }
            data = &data[written as usize..];
        }
        Ok(())
    }

    fn read_fd(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len()) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            return Ok(n as usize);
        }
    }

    fn status_to_exit_code(status: std::process::ExitStatus) -> i32 {
        if let Some(code) = status.code() {
            code
        } else if let Some(sig) = status.signal() {
            128 + sig
        } else {
            1
        }
    }

    pub(crate) fn run_unix_wrap(
        vault_override: Option<&Path>,
        args: &WrapArgs,
    ) -> Result<i32, String> {
        let host_app = infer_wrap_host(args.host_override.as_deref(), &args.program);

        // Avoid double-wrapping when already inside an active `stet wrap` session unless forced.
        if !args.force_nest && env::var("STET_WRAP_ACTIVE").ok().as_deref() == Some("1") {
            let status = Command::new(&args.program)
                .args(&args.program_args)
                .status()
                .map_err(|e| format!("failed to launch `{}`: {e}", args.program))?;
            return Ok(status_to_exit_code(status));
        }

        let cfg = resolve_vault_runtime_config(vault_override, None, true)?;

        // 1. Allocate PTY pair matching current terminal window dimensions.
        let mut ws = current_winsize(libc::STDIN_FILENO);
        let mut master_raw: RawFd = -1;
        let mut slave_raw: RawFd = -1;
        let rc = unsafe {
            libc::openpty(
                &mut master_raw,
                &mut slave_raw,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ws,
            )
        };
        if rc != 0 {
            return Err(format!("openpty failed: {}", io::Error::last_os_error()));
        }
        let master_fd = unsafe { OwnedFd::from_raw_fd(master_raw) };
        let slave_fd = unsafe { OwnedFd::from_raw_fd(slave_raw) };
        unsafe {
            libc::fcntl(master_raw, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(slave_raw, libc::F_SETFD, libc::FD_CLOEXEC);
        }

        // Duplicate slave fd for child stdin/stdout/stderr before spawning (parent drops all
        // slave fds immediately after spawn so master sees clean EOF/EIO when child exits).
        let slave_in = slave_fd
            .try_clone()
            .map_err(|e| format!("dup slave stdin failed: {e}"))?;
        let slave_out = slave_fd
            .try_clone()
            .map_err(|e| format!("dup slave stdout failed: {e}"))?;
        let slave_err = slave_fd;

        // 2. Spawn wrapped command BEFORE starting any background threads (fork-safety!).
        let mut cmd = Command::new(&args.program);
        cmd.args(&args.program_args)
            .env("STET_WRAP_ACTIVE", "1")
            .env("STET_WRAP_HOST", &host_app)
            .stdin(Stdio::from(slave_in))
            .stdout(Stdio::from(slave_out))
            .stderr(Stdio::from(slave_err));

        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn `{}`: {e}", args.program))?;

        // 3. Start dedicated background staging thread so interactive I/O never stalls.
        let (tx, rx) = mpsc::sync_channel::<StageSensorBurstRequest>(32);
        let quiet = args.quiet;
        let stager_handle = thread::spawn(move || {
            for req in rx {
                if let Err(err) = stage_burst_to_vault(&cfg, req) {
                    if !quiet {
                        eprintln!("stet wrap: failed to stage timing burst: {err}");
                    }
                }
            }
        });

        // 4. Enter raw mode (if stdin is a TTY) and forward SIGWINCH.
        let raw_guard = RawModeGuard::enter(libc::STDIN_FILENO);
        if raw_guard.is_tty() {
            install_sigwinch_handler();
        }

        let mut allow = BTreeSet::new();
        allow.insert(host_app.clone());
        let mut acc = SensorAccumulator::new(allow);
        let mut parser = PtyKeyParser::new(host_app, raw_guard.is_tty());
        let start = Instant::now();

        let mut stdin_open = true;
        let mut in_buf = [0u8; 4096];
        let mut out_buf = [0u8; 8192];

        loop {
            if raw_guard.is_tty() && WINCH_PENDING.swap(false, Ordering::AcqRel) {
                let updated = current_winsize(libc::STDIN_FILENO);
                unsafe {
                    let _ = libc::ioctl(master_raw, libc::TIOCSWINSZ as _, &updated);
                }
            }

            let mut pfds = [
                libc::pollfd {
                    fd: master_raw,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: if stdin_open { libc::STDIN_FILENO } else { -1 },
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let nfds = if stdin_open { 2 } else { 1 };
            let poll_rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, 50) };
            if poll_rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }

            // Forward child PTY output -> stdout.
            if (pfds[0].revents & libc::POLLIN) != 0 {
                match read_fd(master_raw, &mut out_buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let _ = write_all_fd(libc::STDOUT_FILENO, &out_buf[..n]);
                    }
                    Err(e) => {
                        // On Linux, EIO on master_fd signals all slave fds closed (normal EOF).
                        if e.raw_os_error() == Some(libc::EIO) {
                            break;
                        }
                        break;
                    }
                }
            }

            // Forward stdin -> child PTY + record character-free timing metadata.
            if stdin_open && (pfds[1].revents & libc::POLLIN) != 0 {
                match read_fd(libc::STDIN_FILENO, &mut in_buf) {
                    Ok(0) => {
                        stdin_open = false;
                    }
                    Ok(n) => {
                        let chunk = &in_buf[..n];
                        let pw_before = is_pty_password_mode(master_raw);
                        let write_res = write_all_fd(master_raw, chunk);
                        let pw_after = is_pty_password_mode(master_raw);

                        if pw_before || pw_after {
                            parser.reset();
                            acc.clear();
                        } else {
                            let t_us = start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                            for action in parser.feed_chunk(chunk, t_us) {
                                match action {
                                    PtyParseAction::CancelLine => acc.clear(),
                                    PtyParseAction::Event(ev) => {
                                        if let Some(batch) = acc.push(ev) {
                                            let _ = tx.try_send(StageSensorBurstRequest {
                                                host_app: batch.host_app,
                                                submitted_at_ms: Some(now_ms()),
                                                events: batch.events,
                                                session_id: Some(batch.session_id),
                                            });
                                        }
                                    }
                                }
                            }
                        }

                        if write_res.is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        stdin_open = false;
                    }
                }
            } else if stdin_open && (pfds[1].revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
                stdin_open = false;
            }

            if (pfds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0
                && (pfds[0].revents & libc::POLLIN) == 0
            {
                break;
            }

            if poll_rc == 0 {
                // Burst-aligned throttled checkpoint: if typing paused >= 4.1s outside password
                // mode, stage one snapshot in-place (keeping buffer intact for subsequent bursts).
                if acc.has_dirty_pending() {
                    if is_pty_password_mode(master_raw) {
                        parser.reset();
                        acc.clear();
                    } else {
                        let now_us = start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                        if let Some(batch) = acc.flush_if_burst_idle(now_us) {
                            let _ = tx.try_send(StageSensorBurstRequest {
                                host_app: batch.host_app,
                                submitted_at_ms: Some(now_ms()),
                                events: batch.events,
                                session_id: Some(batch.session_id),
                            });
                        }
                    }
                }
                if let Ok(Some(_)) = child.try_wait() {
                    // Drain any final bytes buffered in master PTY before exiting.
                    loop {
                        let mut drain = [libc::pollfd {
                            fd: master_raw,
                            events: libc::POLLIN,
                            revents: 0,
                        }];
                        let drc = unsafe { libc::poll(drain.as_mut_ptr(), 1, 10) };
                        if drc > 0 && (drain[0].revents & libc::POLLIN) != 0 {
                            match read_fd(master_raw, &mut out_buf) {
                                Ok(n) if n > 0 => {
                                    let _ = write_all_fd(libc::STDOUT_FILENO, &out_buf[..n]);
                                }
                                _ => break,
                            }
                        } else {
                            break;
                        }
                    }
                    break;
                }
            }
        }

        // Restore terminal immediately before waiting on background staging & child reap.
        drop(raw_guard);
        drop(master_fd);
        drop(tx);
        let _ = stager_handle.join();

        let status = child
            .wait()
            .map_err(|e| format!("failed waiting for wrapped command: {e}"))?;
        Ok(status_to_exit_code(status))
    }
}

pub fn run_wrap_cmd(vault_override: Option<&Path>, json_out: bool, args: &[String]) -> i32 {
    let parsed = match parse_wrap_args(args) {
        Ok(p) => p,
        Err(err) => {
            if json_out {
                println!("{}", serde_json::json!({ "ok": false, "error": err }));
            } else {
                eprintln!("stet: {err}");
            }
            return 1;
        }
    };
    if parsed.show_help {
        print_wrap_help();
        return 0;
    }

    #[cfg(unix)]
    {
        match unix_pty::run_unix_wrap(vault_override, &parsed) {
            Ok(code) => code,
            Err(err) => {
                if json_out {
                    println!("{}", serde_json::json!({ "ok": false, "error": err }));
                } else {
                    eprintln!("stet: {err}");
                }
                1
            }
        }
    }

    #[cfg(not(unix))]
    {
        let _ = (vault_override, parsed);
        let msg = "`stet wrap` requires a POSIX PTY (macOS/Linux); use `stet sensor --backend stdin` on this platform";
        if json_out {
            println!("{}", serde_json::json!({ "ok": false, "error": msg }));
        } else {
            eprintln!("stet: {msg}");
        }
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(actions: &[PtyParseAction]) -> Vec<(&'static str, u32)> {
        actions
            .iter()
            .map(|a| match a {
                PtyParseAction::CancelLine => ("cancel", 0),
                PtyParseAction::Event(ev) => {
                    let k = match ev.kind {
                        SensorKeyKind::Insert => "insert",
                        SensorKeyKind::Delete => "delete",
                        SensorKeyKind::Paste => "paste",
                        SensorKeyKind::Undo => "undo",
                        SensorKeyKind::Redo => "redo",
                        SensorKeyKind::KeyUp => "key_up",
                        SensorKeyKind::Submit => "submit",
                    };
                    (k, ev.chars)
                }
            })
            .collect()
    }

    #[test]
    fn wrap_arg_parser_preserves_child_flags_and_infers_host() {
        let parsed = parse_wrap_args(&[
            "--host".into(),
            "Hermes".into(),
            "--".into(),
            "hermes".into(),
            "--json".into(),
            "--vault".into(),
            "child".into(),
        ])
        .unwrap();
        assert_eq!(parsed.program, "hermes");
        assert_eq!(parsed.program_args, vec!["--json", "--vault", "child"]);
        assert_eq!(
            infer_wrap_host(parsed.host_override.as_deref(), &parsed.program),
            "hermes"
        );

        assert_eq!(infer_wrap_host(None, "/opt/homebrew/bin/hermes"), "hermes");
        assert_eq!(infer_wrap_host(None, "claude"), "claude-code");
        assert_eq!(infer_wrap_host(None, "codex"), "codex");
        assert_eq!(infer_wrap_host(None, "gemini"), "gemini");

        assert!(parse_wrap_args(&[]).is_err());
        assert!(parse_wrap_args(&["--bogus".into(), "hermes".into()]).is_err());
    }

    #[test]
    fn pty_parser_handles_typing_deletes_undo_and_submit() {
        let mut p = PtyKeyParser::new("hermes", true);
        let mut all = Vec::new();
        for (idx, b) in b"hello".iter().enumerate() {
            all.extend(p.feed_chunk(&[*b], (idx as u64 + 1) * 100_000));
        }
        all.extend(p.feed_chunk(&[0x7F], 700_000)); // Backspace
        all.extend(p.feed_chunk(&[0x17], 800_000)); // Ctrl+W
        all.extend(p.feed_chunk(&[0x1F], 900_000)); // Ctrl+_ (undo)
        all.extend(p.feed_chunk(b"\r", 1_000_000)); // Enter
        assert_eq!(
            kinds(&all),
            vec![
                ("insert", 1),
                ("insert", 1),
                ("insert", 1),
                ("insert", 1),
                ("insert", 1),
                ("delete", 1),
                ("delete", 5),
                ("undo", 1),
                ("submit", 1),
            ]
        );
    }

    #[test]
    fn pty_parser_classifies_bracketed_and_unbracketed_pastes_without_false_submit() {
        let mut p = PtyKeyParser::new("hermes", true);
        // Bracketed paste with internal newlines must produce one Paste and ZERO Submits.
        let pasted = b"\x1b[200~line one\nline two\rline three\x1b[201~";
        let actions = p.feed_chunk(pasted, 500_000);
        assert_eq!(kinds(&actions), vec![("paste", 28)]);

        // Split across multiple read chunks still works cleanly.
        let a1 = p.feed_chunk(b"\x1b[200~hello ", 600_000);
        let a2 = p.feed_chunk(b"world\x1b[20", 610_000);
        let a3 = p.feed_chunk(b"1~", 620_000);
        assert!(a1.is_empty());
        assert!(a2.is_empty());
        assert_eq!(kinds(&a3), vec![("paste", 11)]);

        // Unbracketed rapid bulk paste (>= 8 printable chars in one read) -> Paste.
        let bulk = p.feed_chunk(b"pasted whole paragraph at once", 700_000);
        assert_eq!(kinds(&bulk), vec![("paste", 30)]);

        // Unbracketed multi-line paste with trailing CR -> Paste + Submit (never Insert burst).
        let multi_cr = p.feed_chunk(b"line 1\nline 2\r", 800_000);
        assert_eq!(kinds(&multi_cr), vec![("paste", 13), ("submit", 1)]);

        // Unbracketed multi-line paste with trailing CRLF -> Paste + Submit.
        let multi_crlf = p.feed_chunk(b"line 1\nline 2\r\n", 850_000);
        assert_eq!(kinds(&multi_crlf), vec![("paste", 13), ("submit", 1)]);

        // Unbracketed multi-line paste with trailing LF on interactive TTY -> Paste only (no Submit).
        let multi_lf = p.feed_chunk(b"line 1\nline 2\n", 900_000);
        assert_eq!(kinds(&multi_lf), vec![("paste", 13)]);
    }

    #[test]
    fn pty_parser_ignores_navigation_mouse_focus_and_supports_multiline_enter() {
        let mut p = PtyKeyParser::new("claude-code", true);
        let mut all = Vec::new();
        // Arrow keys, Home/End, SGR mouse wheel, focus event, OSC reply -> ZERO events!
        all.extend(p.feed_chunk(
            b"\x1b[A\x1b[D\x1bOH\x1b[<64;10;20M\x1b[I\x1b]0;title\x07",
            100_000,
        ));
        assert!(
            all.is_empty(),
            "escape noise must never emit events: {all:?}"
        );

        // Shift+Enter (Kitty CSI u & xterm modifyOtherKeys), Alt+Enter, Ctrl+J -> Insert (multiline)
        all.extend(p.feed_chunk(b"\x1b[13;2u", 200_000));
        all.extend(p.feed_chunk(b"\x1b[27;2;13~", 300_000));
        all.extend(p.feed_chunk(b"\x1b\r", 400_000));
        all.extend(p.feed_chunk(b"\n", 500_000));
        // Forward delete & Alt+Backspace -> Delete
        all.extend(p.feed_chunk(b"\x1b[3~", 600_000));
        all.extend(p.feed_chunk(b"\x1b\x7f", 700_000));
        // Ctrl+C -> CancelLine
        all.extend(p.feed_chunk(&[0x03], 800_000));
        // Unmodified Kitty Enter -> Submit
        all.extend(p.feed_chunk(b"\x1b[13u", 900_000));

        assert_eq!(
            kinds(&all),
            vec![
                ("insert", 1),
                ("insert", 1),
                ("insert", 1),
                ("insert", 1),
                ("delete", 1),
                ("delete", 5),
                ("cancel", 0),
                ("submit", 1),
            ]
        );
    }

    #[test]
    fn pty_parser_counts_multibyte_utf8_as_single_characters() {
        let mut p = PtyKeyParser::new("hermes", true);
        // "心" (3 bytes UTF-8) split across 2 reads -> 1 insert event!
        let xin = "心".as_bytes();
        assert_eq!(xin.len(), 3);
        let a1 = p.feed_chunk(&xin[..2], 100_000);
        let a2 = p.feed_chunk(&xin[2..], 105_000);
        assert_eq!(kinds(&a1), vec![("insert", 1)]);
        assert!(a2.is_empty());
    }
}
