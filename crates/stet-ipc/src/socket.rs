//! NDJSON Unix-socket JSON-RPC client framing shared by `stet-cli`, `stet-mcp`, and daemons.

use std::fmt;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub enum UnixRpcError {
    /// Socket absent or daemon not accepting connections.
    Unavailable(String),
    /// Socket timed out waiting for daemon response.
    Timeout(String),
    /// Malformed response frame or socket I/O error mid-exchange.
    Protocol(String),
    /// Structured daemon error `{ code, message }`.
    Remote { code: String, message: String },
}

impl fmt::Display for UnixRpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(msg) => write!(f, "vault_unavailable: {msg}"),
            Self::Timeout(msg) => write!(f, "daemon_timeout: {msg}"),
            Self::Protocol(msg) => write!(f, "internal: {msg}"),
            Self::Remote { code, message } => write!(f, "{code}: {message}"),
        }
    }
}

impl std::error::Error for UnixRpcError {}

/// Send one NDJSON RPC request to `socket_path` and return its unwrapped `value`.
///
/// Passing `read_timeout: None` waits indefinitely for long-running daemon operations
/// (`compile`, `backup`, `doctor`, `crawl`) while still enforcing a 15-second write timeout.
pub fn unix_rpc_call(
    socket_path: &Path,
    id: Value,
    method: &str,
    params: Value,
    read_timeout: Option<Duration>,
) -> Result<Value, UnixRpcError> {
    let mut stream = UnixStream::connect(socket_path).map_err(|err| {
        UnixRpcError::Unavailable(format!(
            "cannot connect to {}: {err}",
            socket_path.display()
        ))
    })?;
    let _ = stream.set_read_timeout(read_timeout);
    let _ = stream.set_write_timeout(Some(read_timeout.unwrap_or(Duration::from_secs(15))));

    let req = json!({
        "id": id,
        "method": method,
        "params": params,
    });
    let mut encoded =
        serde_json::to_string(&req).map_err(|e| UnixRpcError::Protocol(e.to_string()))?;
    encoded.push('\n');
    stream
        .write_all(encoded.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|err| UnixRpcError::Protocol(format!("socket write failed: {err}")))?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => {
            return Err(UnixRpcError::Protocol(
                "daemon closed socket before replying".into(),
            ));
        }
        Ok(_) => {}
        Err(err) if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
            let secs = read_timeout.map(|d| d.as_secs()).unwrap_or(0);
            return Err(UnixRpcError::Timeout(format!(
                "daemon request `{method}` timed out after {secs}s",
            )));
        }
        Err(err) => {
            return Err(UnixRpcError::Protocol(format!("socket read failed: {err}")));
        }
    }

    let resp: Value = serde_json::from_str(line.trim())
        .map_err(|e| UnixRpcError::Protocol(format!("invalid daemon JSON response: {e}")))?;
    if resp.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(resp.get("value").cloned().unwrap_or(Value::Null))
    } else {
        let err = resp.get("error").cloned().unwrap_or_else(|| json!({}));
        let code = err
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("internal")
            .to_owned();
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("daemon refused request")
            .to_owned();
        Err(UnixRpcError::Remote { code, message })
    }
}
