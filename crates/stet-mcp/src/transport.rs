//! Daemon socket auto-spawn, NDJSON IPC calls, and authenticated `--remote` HTTP transport.

use std::env;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use stet_ipc::http::{
    is_loopback_host, post_json_endpoint, validate_api_key_env_name, HttpPostOptions,
};
use stet_ipc::paths::{
    discover_project_slug_from_dir, resolve_default_code_socket_path,
    resolve_default_vault_socket_path,
};
use stet_ipc::socket::{unix_rpc_call, UnixRpcError};

use crate::schema::McpRunOptions;

fn default_code_socket_path() -> PathBuf {
    resolve_default_code_socket_path()
}

fn code_daemon_command() -> Option<PathBuf> {
    if let Ok(explicit) = env::var("STET_BIN") {
        if !explicit.trim().is_empty() {
            let p = PathBuf::from(explicit.trim());
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let exe = env::current_exe().ok()?;
    if exe
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| stem == "stet")
        && exe.is_file()
    {
        return Some(exe);
    }
    let sibling_stet = exe.with_file_name("stet");
    if sibling_stet.is_file() {
        return Some(sibling_stet);
    }
    None
}

fn ensure_code_daemon(socket: &Path) -> Result<UnixStream, String> {
    if let Some(stream) = connect_once(socket) {
        return Ok(stream);
    }
    let Some(stet_bin) = code_daemon_command() else {
        return Err(
            "stet code daemon is not running and no `stet` binary was found to spawn it".into(),
        );
    };
    let mut command = Command::new(stet_bin);
    command
        .args(["code", "daemon", "--idle-timeout-ms", "300000", "--socket"])
        .arg(socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(parent) = socket.parent() {
        if !parent.as_os_str().is_empty()
            && env::var("STET_CODE_DIR")
                .unwrap_or_default()
                .trim()
                .is_empty()
        {
            command.args(["--code-dir"]).arg(parent);
        }
    }
    let _child = command
        .spawn()
        .map_err(|error| format!("could not start stet code daemon: {error}"))?;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        if let Some(stream) = connect_once(socket) {
            return Ok(stream);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err("stet code daemon did not start within 5 seconds".into())
}

pub(crate) fn code_daemon_call(
    code_socket_override: Option<&Path>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let socket = code_socket_override
        .map(Path::to_path_buf)
        .unwrap_or_else(default_code_socket_path);
    let _stream = ensure_code_daemon(&socket)?;
    drop(_stream);
    unix_rpc_call(&socket, json!(1), method, params, Some(socket_io_timeout())).map_err(|err| {
        match err {
            UnixRpcError::Unavailable(msg) => format!("code daemon unavailable: {msg}"),
            UnixRpcError::Timeout(msg) => format!("daemon_timeout: {msg}"),
            UnixRpcError::Protocol(msg) => format!("code daemon protocol error: {msg}"),
            UnixRpcError::Remote { code, message } => format!("{code}: {message}"),
        }
    })
}

pub(crate) fn validate_remote_url(raw: &str) -> Result<String, String> {
    let base = raw.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("invalid_params: remote URL must not be empty".into());
    }
    if base.chars().any(char::is_control) {
        return Err("invalid_params: remote URL must not contain control characters".into());
    }
    let endpoint = if base.ends_with("/mcp") {
        base.to_owned()
    } else {
        format!("{base}/mcp")
    };
    if endpoint.starts_with("https://") {
        return Ok(endpoint);
    }
    if let Some(rest) = endpoint.strip_prefix("http://") {
        let host_port = match rest.find('/') {
            Some(idx) => &rest[..idx],
            None => rest,
        };
        let (host, _) = stet_ipc::http::parse_host_port(host_port, 80)
            .map_err(|e| format!("invalid_params: {e}"))?;
        if !is_loopback_host(&host) {
            return Err(
                "invalid_params: refusing plaintext http:// for non-loopback remote vault (use https://)"
                    .into(),
            );
        }
        return Ok(endpoint);
    }
    Err("invalid_params: remote URL must use https:// (or loopback http://)".into())
}

fn remote_vault_call(
    remote_url: &str,
    token_env_name: Option<&str>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let endpoint = validate_remote_url(remote_url)?;
    let env_name = token_env_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("STET_REMOTE_TOKEN");
    validate_api_key_env_name(env_name, "token_env").map_err(|e| format!("invalid_params: {e}"))?;
    let token = env::var(env_name)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let body = serde_json::to_vec(&json!({"method": method, "params": params}))
        .map_err(|e| format!("encode remote RPC: {e}"))?;

    let (status_code, body_text) = post_json_endpoint(
        &endpoint,
        token.as_deref(),
        &body,
        HttpPostOptions::default(),
    )
    .map_err(|e| format!("vault_unavailable: {e}"))?;

    if status_code == 401 || status_code == 403 {
        return Err("unauthorized: remote vault rejected Bearer token".into());
    }
    let resp: Value = serde_json::from_str(&body_text)
        .map_err(|e| format!("internal: invalid remote JSON (HTTP {status_code}): {e}"))?;

    if resp.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(resp.get("value").cloned().unwrap_or(Value::Null))
    } else {
        let err = resp.get("error").cloned().unwrap_or_else(|| json!({}));
        let code = err
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("internal");
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("remote vault refused request");
        Err(format!("{code}: {msg}"))
    }
}

pub(crate) fn vault_call(
    opts: &McpRunOptions,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let mut ignored = Vec::new();
    vault_call_with_progress(opts, method, params, None, &mut ignored)
}

pub(crate) fn discover_project_slug_from_path(raw_path: Option<&str>) -> Option<String> {
    let start = match raw_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => env::current_dir().ok()?,
    };
    discover_project_slug_from_dir(&start)
}

fn default_socket_path() -> PathBuf {
    resolve_default_vault_socket_path()
}

fn socket_io_timeout() -> Duration {
    let secs = env::var("STET_MCP_TIMEOUT_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|s| s.clamp(5, 300))
        .unwrap_or(60);
    Duration::from_secs(secs)
}

fn connect_once(socket: &Path) -> Option<UnixStream> {
    let stream = UnixStream::connect(socket).ok()?;
    let timeout = socket_io_timeout();
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    Some(stream)
}

fn daemon_command() -> Option<(PathBuf, Vec<&'static str>)> {
    if let Ok(explicit) = env::var("STET_VAULTD_BIN") {
        if !explicit.trim().is_empty() {
            let path = PathBuf::from(explicit);
            if path.is_file() {
                return Some((path, Vec::new()));
            }
        }
    }
    if let Ok(explicit_stet) = env::var("STET_BIN") {
        if !explicit_stet.trim().is_empty() {
            let path = PathBuf::from(explicit_stet);
            if path.is_file() {
                return Some((path, vec!["daemon"]));
            }
        }
    }
    let exe = env::current_exe().ok()?;
    if exe
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| stem == "stet")
        && exe.is_file()
    {
        return Some((exe, vec!["daemon"]));
    }
    let sibling_vaultd = exe.with_file_name("stet-vaultd");
    if sibling_vaultd.is_file() {
        return Some((sibling_vaultd, Vec::new()));
    }
    let sibling_stet = exe.with_file_name("stet");
    if sibling_stet.is_file() {
        return Some((sibling_stet, vec!["daemon"]));
    }
    None
}

fn ensure_daemon(socket: &Path) -> Result<UnixStream, String> {
    if let Some(stream) = connect_once(socket) {
        return Ok(stream);
    }
    let Some((binary, args)) = daemon_command() else {
        return Err("stet-vaultd is not running and no stet/stet-vaultd binary was found".into());
    };
    let mut command = Command::new(binary);
    command
        .args(args)
        .env("STET_IPC_SOCKET", socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if env::var("STET_VAULT_DB")
        .unwrap_or_default()
        .trim()
        .is_empty()
    {
        if let Some(parent) = socket.parent() {
            command.env("STET_VAULT_DB", parent.join("vault.db"));
        }
    }
    let _child = command
        .spawn()
        .map_err(|error| format!("could not start stet-vaultd: {error}"))?;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        if let Some(stream) = connect_once(socket) {
            return Ok(stream);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err("stet-vaultd did not start within 5 seconds".into())
}

fn daemon_call_with_progress(
    socket_override: Option<&Path>,
    method: &str,
    params: Value,
    progress_token: Option<&Value>,
    notifications: &mut Vec<Value>,
) -> Result<Value, String> {
    let socket = socket_override
        .map(Path::to_path_buf)
        .unwrap_or_else(default_socket_path);
    let stream = ensure_daemon(&socket)?;
    let mut writer = stream
        .try_clone()
        .map_err(|e| format!("daemon socket clone: {e}"))?;
    let mut reader = BufReader::new(stream);
    let request = json!({"id": 1, "method": method, "params": params, "progress": true});
    let mut text = serde_json::to_string(&request).map_err(|e| e.to_string())?;
    text.push('\n');
    writer
        .write_all(text.as_bytes())
        .and_then(|_| writer.flush())
        .map_err(|error| format!("daemon write failed: {error}"))?;

    let mut progress_steps = 0u64;
    let response: Value = loop {
        let mut line = String::new();
        let bytes = reader.read_line(&mut line).map_err(|error| {
            if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) {
                format!(
                    "daemon_timeout: stet-vaultd did not respond within {}s ({error})",
                    socket_io_timeout().as_secs()
                )
            } else {
                format!("daemon read failed: {error}")
            }
        })?;
        if bytes == 0 {
            return Err("stet-vaultd closed the connection".into());
        }
        let frame: Value = serde_json::from_str(&line)
            .map_err(|error| format!("daemon returned invalid JSON: {error}"))?;
        if frame.get("event").and_then(Value::as_str) == Some("progress") {
            progress_steps += 1;
            if let Some(tok) = progress_token {
                notifications.push(json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/progress",
                    "params": {
                        "progressToken": tok,
                        "progress": progress_steps,
                        "message": format!(
                            "{method} working ({}ms)",
                            frame.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0)
                        ),
                    }
                }));
            }
            continue;
        }
        break frame;
    };
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(response.get("value").cloned().unwrap_or(Value::Null))
    } else {
        let error = response.get("error").cloned().unwrap_or_else(|| json!({}));
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("internal");
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("stet-vaultd refused the request");
        Err(format!("{code}: {message}"))
    }
}

pub(crate) fn vault_call_with_progress(
    opts: &McpRunOptions,
    method: &str,
    params: Value,
    progress_token: Option<&Value>,
    notifications: &mut Vec<Value>,
) -> Result<Value, String> {
    if let Some(ref url) = opts.remote_url {
        remote_vault_call(url, opts.remote_token_env.as_deref(), method, params)
    } else {
        daemon_call_with_progress(
            opts.vault_socket.as_deref(),
            method,
            params,
            progress_token,
            notifications,
        )
    }
}
