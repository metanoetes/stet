//! End-to-end live POSIX PTY integration tests for `stet wrap`.
//!
//! Spawns the real `stet` binary inside an outer PTY so `stdin_is_tty == true`, proving:
//! 1. Human-paced typing stages a `stet.trace.v1` commitment consumed once by the prompt hook to
//!    produce `human_traced` grounding — with child stdout and exact non-zero exit code preserved.
//! 2. Bracketed paste (`ESC[200~...ESC[201~`) and bulk unbracketed paste are blocked from staging
//!    so pasted prompts never forge `human_traced`.
//! 3. Canonical no-echo password prompts (`stty -echo`) suppress and clear timing capture so ZERO
//!    password keystroke metadata is staged.
//! 4. Child flags (`--json`, `--vault`) after `--` pass through untouched and invalid invocations
//!    fail closed.

#![cfg(unix)]

use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use stet_vault::v8::daemon::{open_configured_vault, resolve_vault_runtime_config};
use stet_vault::v8::MemeWebQueryRequest;
use tempfile::TempDir;

const STET_BIN: &str = env!("CARGO_BIN_EXE_stet");

fn open_outer_pty() -> (OwnedFd, OwnedFd) {
    let mut master: RawFd = -1;
    let mut slave: RawFd = -1;
    let mut ws = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut ws,
        )
    };
    assert_eq!(rc, 0, "openpty failed: {}", io::Error::last_os_error());
    unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) }
}

fn spawn_in_outer_pty(vault_db: &Path, wrap_args: &[&str]) -> (OwnedFd, std::process::Child) {
    let (master, slave) = open_outer_pty();
    let s_in = slave.try_clone().unwrap();
    let s_out = slave.try_clone().unwrap();
    let s_err = slave;

    let mut cmd = Command::new(STET_BIN);
    cmd.env_remove("STET_WRAP_ACTIVE")
        .env_remove("STET_WRAP_HOST")
        .arg("--vault")
        .arg(vault_db)
        .arg("wrap")
        .args(wrap_args)
        .stdin(Stdio::from(s_in))
        .stdout(Stdio::from(s_out))
        .stderr(Stdio::from(s_err));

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
    let child = cmd.spawn().expect("spawn stet wrap in outer pty");
    (master, child)
}

fn write_all_raw(fd: RawFd, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let n = unsafe { libc::write(fd, bytes.as_ptr().cast::<libc::c_void>(), bytes.len()) };
        assert!(
            n > 0,
            "write to outer pty failed: {}",
            io::Error::last_os_error()
        );
        bytes = &bytes[n as usize..];
    }
}

fn wait_for_marker(master_fd: RawFd, marker: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut captured = Vec::new();
    let mut buf = [0u8; 1024];
    while Instant::now() < deadline {
        let mut pfd = libc::pollfd {
            fd: master_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 25) };
        if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
            let n = unsafe {
                libc::read(
                    master_fd,
                    buf.as_mut_ptr().cast::<libc::c_void>(),
                    buf.len(),
                )
            };
            if n <= 0 {
                break;
            }
            captured.extend_from_slice(&buf[..n as usize]);
            let text = String::from_utf8_lossy(&captured);
            if text.contains(marker) {
                return text.into_owned();
            }
        }
    }
    String::from_utf8_lossy(&captured).into_owned()
}

fn drain_until_exit(master_fd: RawFd, child: &mut std::process::Child) -> (i32, String) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut captured = Vec::new();
    let mut buf = [0u8; 2048];
    loop {
        let mut pfd = libc::pollfd {
            fd: master_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 25) };
        if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
            let n = unsafe {
                libc::read(
                    master_fd,
                    buf.as_mut_ptr().cast::<libc::c_void>(),
                    buf.len(),
                )
            };
            if n > 0 {
                captured.extend_from_slice(&buf[..n as usize]);
            }
        }
        if let Some(status) = child.try_wait().unwrap() {
            // Brief final drain.
            let mut drain_pfd = libc::pollfd {
                fd: master_fd,
                events: libc::POLLIN,
                revents: 0,
            };
            while unsafe { libc::poll(&mut drain_pfd, 1, 20) } > 0
                && (drain_pfd.revents & libc::POLLIN) != 0
            {
                let n = unsafe {
                    libc::read(
                        master_fd,
                        buf.as_mut_ptr().cast::<libc::c_void>(),
                        buf.len(),
                    )
                };
                if n <= 0 {
                    break;
                }
                captured.extend_from_slice(&buf[..n as usize]);
            }
            return (
                status.code().unwrap_or(-1),
                String::from_utf8_lossy(&captured).into_owned(),
            );
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for wrapped child; output so far: {}",
            String::from_utf8_lossy(&captured)
        );
    }
}

fn sensor_status_json(vault_db: &Path) -> Value {
    let out = Command::new(STET_BIN)
        .arg("--vault")
        .arg(vault_db)
        .arg("--json")
        .arg("sensor")
        .arg("--status")
        .output()
        .expect("run stet sensor --status");
    assert!(
        out.status.success(),
        "sensor --status failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("valid sensor status json")
}

#[test]
fn wrap_pty_stages_human_typed_prompt_preserves_exit_code_and_binds_hook_once() {
    let dir = TempDir::new().unwrap();
    let vault_db = dir.path().join("vault.db");

    // Child prints READY, reads one line, echoes it with STET_WRAP_HOST, and exits with code 42.
    let script = r#"printf "READY\n"; IFS= read -r line; printf "ECHO:%s HOST:%s\n" "$line" "$STET_WRAP_HOST"; exit 42"#;
    let (master, mut child) = spawn_in_outer_pty(
        &vault_db,
        &["--host", "hermes", "--quiet", "--", "/bin/sh", "-c", script],
    );

    let ready = wait_for_marker(master.as_raw_fd(), "READY", Duration::from_secs(5));
    assert!(ready.contains("READY"), "child never became ready: {ready}");

    // Type a genuine human-paced prompt with 1 backspace revision (18 typed chars, 15ms cadence).
    let prompt = "how does feltness";
    for b in prompt.as_bytes() {
        write_all_raw(master.as_raw_fd(), &[*b]);
        thread::sleep(Duration::from_millis(15));
    }
    // Type a typo, delete it, finish the sentence, and press Enter (`\r`).
    write_all_raw(master.as_raw_fd(), b"x");
    thread::sleep(Duration::from_millis(15));
    write_all_raw(master.as_raw_fd(), &[0x7F]);
    thread::sleep(Duration::from_millis(15));
    for b in b" differ?\r" {
        write_all_raw(master.as_raw_fd(), &[*b]);
        thread::sleep(Duration::from_millis(15));
    }

    let (exit_code, output) = drain_until_exit(master.as_raw_fd(), &mut child);
    assert_eq!(
        exit_code, 42,
        "exact child exit code must propagate; out={output}"
    );
    assert!(
        output.contains("HOST:hermes"),
        "STET_WRAP_HOST must be injected into child env; out={output}"
    );
    assert!(
        output.contains("ECHO:how does feltness differ?"),
        "child must receive typed bytes transparently; out={output}"
    );

    // Exactly 1 staged `stet.trace.v1` commitment must now be pending in SQLCipher!
    let before = sensor_status_json(&vault_db);
    assert_eq!(
        before["staged_traces_pending"].as_u64(),
        Some(1),
        "human-paced PTY typing must stage 1 commitment: {before}"
    );

    // Trigger the exact Hermes `pre_llm_call` prompt hook invocation
    // (`stet ingest --format turns --prompts-only --hook --source-ref hermes -`):
    // it MUST consume the staged trace once and promote the prompt to `traced: true`!
    let mut hook = Command::new(STET_BIN)
        .arg("--vault")
        .arg(&vault_db)
        .arg("ingest")
        .arg("--format")
        .arg("turns")
        .arg("--prompts-only")
        .arg("--hook")
        .arg("--source-ref")
        .arg("hermes")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn prompt hook");
    hook.stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{"prompt":"how does feltness differ?","session_id":"wrap-test-1"}"#)
        .unwrap();
    let hook_out = hook.wait_with_output().unwrap();
    assert!(
        hook_out.status.success(),
        "prompt hook failed: {}",
        String::from_utf8_lossy(&hook_out.stderr)
    );
    let hook_json: Value = serde_json::from_slice(&hook_out.stdout).unwrap();
    assert!(
        hook_json.is_object(),
        "hook mode must emit a valid JSON object for host agents: {hook_json}"
    );

    // Staged commitment MUST be consumed (0 pending -> replay-proof).
    let after = sensor_status_json(&vault_db);
    assert_eq!(
        after["staged_traces_pending"].as_u64(),
        Some(0),
        "hook must consume staged trace atomically: {after}"
    );

    // Verify end-to-end inside SQLCipher: the committed `TurnUser` prompt quote is grounded as
    // `traced: true` (`stet.trace.v1` attached) under host `hermes`!
    let cfg = resolve_vault_runtime_config(Some(&vault_db), None, false).unwrap();
    let vault = open_configured_vault(&cfg).unwrap();
    let web = vault
        .query_meme_web(MemeWebQueryRequest {
            query: Some("feltness".into()),
            include_prompt_quotes: Some(true),
            ..MemeWebQueryRequest::default()
        })
        .unwrap();
    vault.close().unwrap();
    assert_eq!(web.prompt_quotes.len(), 1, "{:?}", web.prompt_quotes);
    assert_eq!(web.prompt_quotes[0].content, "how does feltness differ?");
    assert_eq!(web.prompt_quotes[0].host.as_deref(), Some("hermes"));
    assert!(
        web.prompt_quotes[0].traced,
        "wrapped PTY prompt MUST upgrade to traced=true (`human_traced`): {:?}",
        web.prompt_quotes[0]
    );
}

#[test]
fn wrap_pty_blocks_bracketed_paste_and_bulk_paste_from_staging() {
    let dir = TempDir::new().unwrap();
    let vault_db = dir.path().join("vault.db");

    let script = r#"printf "READY\n"; IFS= read -r l1; IFS= read -r l2; printf "DONE\n""#;
    let (master, mut child) = spawn_in_outer_pty(
        &vault_db,
        &[
            "--host",
            "claude-code",
            "--quiet",
            "--",
            "/bin/sh",
            "-c",
            script,
        ],
    );

    let ready = wait_for_marker(master.as_raw_fd(), "READY", Duration::from_secs(5));
    assert!(ready.contains("READY"), "{ready}");

    // 1. Bracketed paste (`ESC[200~...ESC[201~`) followed by Enter.
    write_all_raw(
        master.as_raw_fd(),
        b"\x1b[200~pasted large prompt copied directly from another llm\x1b[201~\r",
    );
    thread::sleep(Duration::from_millis(60));

    // 2. Unbracketed bulk paste (>= 8 printable chars arriving in one single read).
    write_all_raw(
        master.as_raw_fd(),
        b"another bulk pasted prompt delivered instantaneously",
    );
    thread::sleep(Duration::from_millis(30));
    write_all_raw(master.as_raw_fd(), b"\r");

    let (code, output) = drain_until_exit(master.as_raw_fd(), &mut child);
    assert_eq!(code, 0, "output={output}");

    let status = sensor_status_json(&vault_db);
    assert_eq!(
        status["staged_traces_pending"].as_u64(),
        Some(0),
        "pasted prompts must NEVER stage a human_traced commitment: {status}"
    );
}

#[test]
fn wrap_pty_suppresses_timing_capture_during_no_echo_password_prompts() {
    let dir = TempDir::new().unwrap();
    let vault_db = dir.path().join("vault.db");

    // Disable terminal echo (`stty -echo`) exactly like `sudo` / `ssh` / `getpass`, read a
    // 24-char secret at human cadence, then restore echo and exit.
    let script = r#"stty -echo; printf "PASS_READY\n"; IFS= read -r secret; stty echo; printf "LEN:%d\n" "${#secret}""#;
    let (master, mut child) = spawn_in_outer_pty(
        &vault_db,
        &["--host", "hermes", "--quiet", "--", "/bin/sh", "-c", script],
    );

    let ready = wait_for_marker(master.as_raw_fd(), "PASS_READY", Duration::from_secs(5));
    assert!(ready.contains("PASS_READY"), "{ready}");

    // Type a 20-character password at genuine human speed (would normally stage if not suppressed!).
    for b in b"super-secret-api-key\r" {
        write_all_raw(master.as_raw_fd(), &[*b]);
        thread::sleep(Duration::from_millis(15));
    }

    let (code, output) = drain_until_exit(master.as_raw_fd(), &mut child);
    assert_eq!(code, 0, "output={output}");
    assert!(
        output.contains("LEN:20"),
        "password must still pass through transparently to child; output={output}"
    );

    // ZERO timing metadata may be staged while `ICANON && !ECHO` was active!
    let status = sensor_status_json(&vault_db);
    assert_eq!(
        status["staged_traces_pending"].as_u64(),
        Some(0),
        "no-echo password prompt MUST suppress timing staging: {status}"
    );
}

#[test]
fn wrap_forwards_child_flags_verbatim_and_fails_closed_on_invalid_usage() {
    let dir = TempDir::new().unwrap();
    let vault_db = dir.path().join("vault.db");

    // `--json` and `--vault` after `--` must reach the child verbatim, NOT be eaten by `stet`!
    let out = Command::new(STET_BIN)
        .env_remove("STET_WRAP_ACTIVE")
        .arg("--vault")
        .arg(&vault_db)
        .arg("wrap")
        .arg("--quiet")
        .arg("--")
        .arg("/bin/echo")
        .arg("--json")
        .arg("--vault")
        .arg("child-arg")
        .output()
        .expect("run stet wrap echo");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("--json --vault child-arg"),
        "child flags were eaten or mangled: {stdout}"
    );

    // Missing command fails closed.
    let missing = Command::new(STET_BIN)
        .arg("--vault")
        .arg(&vault_db)
        .arg("wrap")
        .output()
        .unwrap();
    assert!(
        !missing.status.success(),
        "missing command must exit non-zero"
    );

    // Non-existent binary fails closed.
    let bogus = Command::new(STET_BIN)
        .env_remove("STET_WRAP_ACTIVE")
        .arg("--vault")
        .arg(&vault_db)
        .arg("wrap")
        .arg("--")
        .arg("/nonexistent/stet-wrap-target-binary")
        .output()
        .unwrap();
    assert!(
        !bogus.status.success(),
        "non-existent command must exit non-zero"
    );
}
