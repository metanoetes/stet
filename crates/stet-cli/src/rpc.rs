//! Shared JSON output, daemon socket RPC routing, and stdin/file helpers for `stet-cli`.

use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use stet_vault::v8::Visibility;

pub(crate) fn emit_json<T: Serialize>(value: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    println!("{text}");
    Ok(())
}

/// Route a CLI operation over an already-running `stet-vaultd` `vault.sock` whenever live (`T2`).
/// Returns `None` ONLY when `socket_path` is absent or refuses connection (offline fallback), and
/// `Some(Err(..))` for any live daemon RPC or protocol error so failures never silently split-brain.
#[cfg(unix)]
pub(crate) fn try_daemon_rpc_with_timeout<T: DeserializeOwned>(
    socket_path: &Path,
    method: &str,
    params: Value,
    read_timeout: Option<Duration>,
) -> Option<Result<T, String>> {
    if !socket_path.exists() {
        return None;
    }
    match stet_ipc::socket::unix_rpc_call(socket_path, json!(1), method, params, read_timeout) {
        Ok(val) => match serde_json::from_value::<T>(val) {
            Ok(parsed) => Some(Ok(parsed)),
            Err(e) => Some(Err(format!("decode daemon rpc `{method}` value: {e}"))),
        },
        Err(stet_ipc::socket::UnixRpcError::Unavailable(_)) => None,
        Err(err) => Some(Err(err.to_string())),
    }
}

#[cfg(not(unix))]
pub(crate) fn try_daemon_rpc_with_timeout<T: DeserializeOwned>(
    _socket_path: &Path,
    _method: &str,
    _params: Value,
    _read_timeout: Option<Duration>,
) -> Option<Result<T, String>> {
    None
}

pub(crate) fn try_daemon_rpc<T: DeserializeOwned>(
    socket_path: &Path,
    method: &str,
    params: Value,
) -> Option<Result<T, String>> {
    try_daemon_rpc_with_timeout(socket_path, method, params, Some(Duration::from_secs(120)))
}

pub(crate) fn read_path_or_stdin(path_or_dash: &str) -> Result<String, String> {
    if path_or_dash == "-" {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("failed reading stdin: {e}"))?;
        Ok(buf)
    } else {
        fs::read_to_string(path_or_dash)
            .map_err(|e| format!("failed reading `{path_or_dash}`: {e}"))
    }
}

pub(crate) fn write_out_or_print(out_path: Option<&Path>, content: &str) -> Result<(), String> {
    if let Some(path) = out_path {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create directory {}: {e}", parent.display()))?;
            }
        }
        fs::write(path, content).map_err(|e| format!("failed writing {}: {e}", path.display()))?;
    } else {
        print!("{content}");
        if !content.is_empty() && !content.ends_with('\n') {
            println!();
        }
    }
    Ok(())
}

pub(crate) fn parse_visibility(raw: &str) -> Result<Visibility, String> {
    Visibility::parse(raw.trim()).ok_or_else(|| {
        format!("unknown visibility `{raw}` (expected public|staged|obfuscated|vault_only)")
    })
}
