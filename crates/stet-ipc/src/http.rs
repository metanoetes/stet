//! Hardened HTTP/1.1, Unix-socket HTTP, and zero-tempfile `curl --config -` HTTPS helpers.

use std::io::{Error, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

pub const DEFAULT_MAX_HTTP_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

pub const FORBIDDEN_INTERNAL_ENV_VARS: &[&str] = &[
    "STET_VAULT_KEY_HEX",
    "STET_VAULT_KEY_FILE",
    "STET_VAULT_DB",
    "STET_IPC_SOCKET",
    "STET_CODE_IPC_SOCKET",
    "STET_CODE_DIR",
];

pub fn contains_header_control_chars(value: &str) -> bool {
    value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}

pub fn escape_curl_config_value(val: &str) -> String {
    let mut out = String::with_capacity(val.len() + 8);
    for ch in val.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// Validate that `name` is an uppercase POSIX environment variable identifier (`[A-Z_][A-Z0-9_]*`,
/// <= 128 chars), never a raw secret token and never an internal Stet vault/IPC secret variable.
pub fn validate_api_key_env_name(name: &str, field_label: &str) -> Result<(), String> {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("sk-")
        || lower.starts_with("pa-")
        || lower.starts_with("bearer ")
        || lower.starts_with("hf_")
        || lower.starts_with("gsk_")
        || lower.starts_with("ghp_")
        || lower.starts_with("github_pat_")
        || lower.starts_with("aiza")
        || lower.starts_with("xoxb-")
        || lower.starts_with("xoxp-")
    {
        return Err(format!(
            "{field_label} must be an environment variable name (e.g. OPENROUTER_API_KEY), never a raw API key"
        ));
    }
    let upper = name.to_ascii_uppercase();
    if FORBIDDEN_INTERNAL_ENV_VARS.contains(&upper.as_str()) {
        return Err(format!(
            "{field_label} must not reference internal Stet vault/IPC secret environment variables"
        ));
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(format!("{field_label} must not be empty"));
    };
    let valid_first = first.is_ascii_uppercase() || first == '_';
    let valid_rest = chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    if !valid_first || !valid_rest || name.len() > 128 {
        return Err(format!(
            "{field_label} must be a valid uppercase POSIX environment variable identifier (A-Z, 0-9, _, <= 128 chars) and never a raw secret"
        ));
    }
    Ok(())
}

/// True when `host` resolves strictly to loopback (`localhost`, `127.0.0.0/8`, `::1`).
pub fn is_loopback_host(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if trimmed == "localhost" || trimmed == "::1" || trimmed == "127.0.0.1" {
        return true;
    }
    trimmed.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

pub fn parse_host_port(authority: &str, default_port: u16) -> Result<(String, u16), String> {
    let auth = authority.trim();
    if let Some(rest) = auth.strip_prefix('[') {
        let end = rest
            .find(']')
            .ok_or_else(|| format!("malformed IPv6 host in `{authority}`"))?;
        let host = rest[..end].to_owned();
        let after = &rest[end + 1..];
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse::<u16>()
                .map_err(|_| format!("invalid port in `{authority}`"))?
        } else {
            default_port
        };
        return Ok((host, port));
    }
    if let Some((h, p)) = auth.rsplit_once(':') {
        if !h.contains(':') {
            let port = p
                .parse::<u16>()
                .map_err(|_| format!("invalid port in `{authority}`"))?;
            return Ok((h.to_owned(), port));
        }
    }
    Ok((auth.to_owned(), default_port))
}

pub fn parse_http_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| "expected http:// URL".to_owned())?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = parse_host_port(authority, 80)?;
    Ok((host, port, path.to_owned()))
}

pub fn decode_chunked_body(mut slice: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let crlf = slice
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "malformed chunked encoding".to_owned())?;
        let size_hex = std::str::from_utf8(&slice[..crlf])
            .map_err(|e| e.to_string())?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let len = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid chunk size `{size_hex}`"))?;
        slice = &slice[crlf + 2..];
        if len == 0 {
            break;
        }
        let needed = len
            .checked_add(2)
            .ok_or_else(|| format!("chunk size overflow `{size_hex}`"))?;
        if slice.len() < needed {
            return Err("truncated HTTP chunk payload".into());
        }
        if &slice[len..needed] != b"\r\n" {
            return Err("malformed HTTP chunk terminator".into());
        }
        out.extend_from_slice(&slice[..len]);
        slice = &slice[needed..];
    }
    Ok(out)
}

pub fn decode_http_response(raw: &[u8]) -> Result<(u16, String), String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response headers".to_owned())?;
    let header_text = std::str::from_utf8(&raw[..split]).map_err(|e| e.to_string())?;
    let body_bytes = &raw[split + 4..];
    let first_line = header_text
        .lines()
        .next()
        .ok_or_else(|| "empty HTTP status line".to_owned())?;
    let status = first_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("invalid HTTP status line `{first_line}`"))?;
    let chunked = header_text.lines().any(|line| {
        line.to_ascii_lowercase().starts_with("transfer-encoding:")
            && line.to_ascii_lowercase().contains("chunked")
    });
    let decoded = if chunked {
        decode_chunked_body(body_bytes)?
    } else {
        body_bytes.to_vec()
    };
    let text = String::from_utf8(decoded).map_err(|e| e.to_string())?;
    Ok((status, text))
}

pub fn read_http_response_bounded(
    stream: &mut impl Read,
    max_bytes: usize,
) -> std::io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return Ok(raw),
            Ok(n) => {
                if raw.len().saturating_add(n) > max_bytes {
                    return Err(Error::new(
                        ErrorKind::InvalidData,
                        format!("HTTP response exceeded maximum size ({max_bytes} bytes)"),
                    ));
                }
                raw.extend_from_slice(&buf[..n]);
            }
            Err(err) => return Err(err),
        }
    }
}

/// Execute an HTTPS POST using OS `curl --config -` so neither headers, payloads, nor API keys
/// ever touch tempfiles or `argv`, redirects cannot downgrade away from `https://`, and response
/// bytes are bounded by `max_bytes`.
pub fn post_https_via_curl_stdin(
    url: &str,
    api_key: Option<&str>,
    payload: &[u8],
    timeout: Duration,
    max_bytes: usize,
) -> Result<(u16, String), String> {
    if !url.starts_with("https://") {
        return Err("HTTPS transport requires an https:// URL".into());
    }
    if contains_header_control_chars(url) {
        return Err("HTTPS URL must not contain CR, LF, or NUL bytes".into());
    }
    if api_key.is_some_and(contains_header_control_chars) {
        return Err("HTTPS API key must not contain CR, LF, or NUL bytes".into());
    }
    let max_secs = timeout.as_millis().div_ceil(1_000).max(1);
    let max_filesize = max_bytes.saturating_add(64);
    let body_str = std::str::from_utf8(payload).map_err(|e| e.to_string())?;
    let mut curl_cfg = String::new();
    curl_cfg.push_str(&format!("url = \"{}\"\n", escape_curl_config_value(url)));
    curl_cfg.push_str("request = \"POST\"\n");
    curl_cfg.push_str("header = \"Content-Type: application/json\"\n");
    curl_cfg.push_str("header = \"Accept: application/json\"\n");
    if let Some(key) = api_key {
        curl_cfg.push_str(&format!(
            "header = \"Authorization: Bearer {}\"\n",
            escape_curl_config_value(key)
        ));
    }
    curl_cfg.push_str(&format!(
        "data-binary = \"{}\"\n",
        escape_curl_config_value(body_str)
    ));

    let mut child = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            &max_secs.to_string(),
            "--max-filesize",
            &max_filesize.to_string(),
            "--write-out",
            "\n__STET_HTTP_STATUS__:%{http_code}",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed spawning curl for HTTPS request: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        if let Err(e) = stdin.write_all(curl_cfg.as_bytes()) {
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("failed piping config to curl stdin: {e}"));
        }
    }
    let Some(mut stdout_pipe) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("curl stdout pipe unavailable".into());
    };
    let stderr_handle = child.stderr.take().map(|mut err_pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = read_http_response_bounded(&mut err_pipe, 64 * 1024).map(|b| buf = b);
            buf
        })
    });
    let raw_stdout = match read_http_response_bounded(&mut stdout_pipe, max_filesize) {
        Ok(bytes) => bytes,
        Err(err) => {
            drop(stdout_pipe);
            let _ = child.kill();
            let _ = child.wait();
            if let Some(h) = stderr_handle {
                let _ = h.join();
            }
            return Err(format!("curl HTTPS response read failed: {err}"));
        }
    };
    let status_exit = child.wait().map_err(|e| format!("curl wait failed: {e}"))?;
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    if !status_exit.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        return Err(format!("curl HTTPS request failed: {}", stderr.trim()));
    }
    let stdout = String::from_utf8_lossy(&raw_stdout);
    let Some((body, status_str)) = stdout.rsplit_once("\n__STET_HTTP_STATUS__:") else {
        return Err("missing HTTP status trailer from curl".into());
    };
    let status = status_str
        .trim()
        .parse::<u16>()
        .map_err(|_| format!("invalid curl HTTP status `{}`", status_str.trim()))?;
    Ok((status, body.to_owned()))
}

#[derive(Clone, Copy, Debug)]
pub struct HttpPostOptions {
    pub timeout: Duration,
    pub max_bytes: usize,
    pub require_loopback_for_http_bearer: bool,
}

impl Default for HttpPostOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            max_bytes: DEFAULT_MAX_HTTP_RESPONSE_BYTES,
            require_loopback_for_http_bearer: true,
        }
    }
}

pub fn post_http_json(
    host: &str,
    port: u16,
    path: &str,
    api_key: Option<&str>,
    payload: &[u8],
    opts: HttpPostOptions,
) -> Result<(u16, String), String> {
    if contains_header_control_chars(host) || contains_header_control_chars(path) {
        return Err("HTTP endpoint must not contain CR, LF, or NUL bytes".into());
    }
    if let Some(key) = api_key {
        if contains_header_control_chars(key) {
            return Err("HTTP API key must not contain CR, LF, or NUL bytes".into());
        }
        if opts.require_loopback_for_http_bearer && !is_loopback_host(host) {
            return Err(
                "refusing to send Authorization Bearer token over plaintext non-loopback http:// (use https://)"
                    .into(),
            );
        }
    }
    let host_header = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    let addr_str = format!("{host_header}:{port}");
    let addrs: Vec<SocketAddr> = addr_str
        .to_socket_addrs()
        .map_err(|e| format!("resolve `{addr_str}` failed: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("no socket address resolved for `{addr_str}`"));
    }
    let mut last_err: Option<String> = None;
    let mut connected: Option<TcpStream> = None;
    for addr in &addrs {
        match TcpStream::connect_timeout(addr, opts.timeout) {
            Ok(s) => {
                connected = Some(s);
                break;
            }
            Err(e) => {
                last_err = Some(format!("connect `{addr}` failed: {e}"));
            }
        }
    }
    let mut stream = connected
        .ok_or_else(|| last_err.unwrap_or_else(|| format!("connect `{addr_str}` failed")))?;
    let _ = stream.set_read_timeout(Some(opts.timeout));
    let _ = stream.set_write_timeout(Some(opts.timeout));

    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_header}:{port}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        payload.len()
    );
    if let Some(key) = api_key {
        req.push_str(&format!("Authorization: Bearer {key}\r\n"));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .and_then(|_| stream.write_all(payload))
        .and_then(|_| stream.flush())
        .map_err(|e| format!("HTTP write failed: {e}"))?;

    let raw = read_http_response_bounded(&mut stream, opts.max_bytes)
        .map_err(|e| format!("HTTP read failed: {e}"))?;
    decode_http_response(&raw)
}

pub fn post_unix_http_json(
    sock_path: &str,
    req_path: &str,
    api_key: Option<&str>,
    payload: &[u8],
    timeout: Duration,
    max_bytes: usize,
) -> Result<(u16, String), String> {
    if contains_header_control_chars(req_path) {
        return Err("Unix HTTP request path must not contain CR, LF, or NUL bytes".into());
    }
    if api_key.is_some_and(contains_header_control_chars) {
        return Err("Unix HTTP API key must not contain CR, LF, or NUL bytes".into());
    }
    let mut stream = UnixStream::connect(sock_path)
        .map_err(|e| format!("connect unix `{sock_path}` failed: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let mut req = format!(
        "POST {req_path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        payload.len()
    );
    if let Some(key) = api_key {
        req.push_str(&format!("Authorization: Bearer {key}\r\n"));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .and_then(|_| stream.write_all(payload))
        .and_then(|_| stream.flush())
        .map_err(|e| format!("Unix HTTP write failed: {e}"))?;
    let raw = read_http_response_bounded(&mut stream, max_bytes)
        .map_err(|e| format!("Unix HTTP read failed: {e}"))?;
    decode_http_response(&raw)
}

pub fn post_json_endpoint(
    endpoint: &str,
    api_key: Option<&str>,
    payload: &[u8],
    opts: HttpPostOptions,
) -> Result<(u16, String), String> {
    if endpoint.starts_with("https://") {
        return post_https_via_curl_stdin(endpoint, api_key, payload, opts.timeout, opts.max_bytes);
    }
    if let Some(rest) = endpoint.strip_prefix("unix://") {
        let (sock_path, req_path) = match rest.find(':') {
            Some(idx) => (&rest[..idx], &rest[idx + 1..]),
            None => (rest, "/v1/embeddings"),
        };
        return post_unix_http_json(
            sock_path,
            req_path,
            api_key,
            payload,
            opts.timeout,
            opts.max_bytes,
        );
    }
    if endpoint.starts_with("http://") {
        let (host, port, path) = parse_http_url(endpoint)?;
        return post_http_json(&host, port, &path, api_key, payload, opts);
    }
    Err("endpoint must start with http://, https://, or unix://".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_var_validation_blocks_raw_secrets_and_internal_stet_vars() {
        assert!(validate_api_key_env_name("VOYAGE_API_KEY", "api_key_env").is_ok());
        assert!(validate_api_key_env_name("sk-secret123", "api_key_env").is_err());
        assert!(validate_api_key_env_name("pa-secret123", "api_key_env").is_err());
        assert!(validate_api_key_env_name("STET_VAULT_KEY_HEX", "api_key_env").is_err());
        assert!(validate_api_key_env_name("STET_VAULT_DB", "api_key_env").is_err());
        assert!(validate_api_key_env_name("lower_case", "api_key_env").is_err());
    }

    #[test]
    fn loopback_and_chunked_decoding_handle_ipv6_and_malformed_input() {
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("[::1]"));
        assert!(!is_loopback_host("example.com"));
        assert_eq!(
            decode_chunked_body(b"4\r\nWiki\r\n0\r\n\r\n").unwrap(),
            b"Wiki"
        );
        assert!(decode_chunked_body(b"4\r\nWikiXX0\r\n\r\n").is_err());
        assert!(decode_chunked_body(b"zz\r\nbad\r\n").is_err());
    }

    #[test]
    fn post_http_json_falls_back_across_localhost_resolved_addrs() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut req = Vec::new();
                let mut buf = [0u8; 512];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                    if req.windows(4).any(|w| w == b"\r\n\r\n") && req.ends_with(b"{}") {
                        break;
                    }
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
                );
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        });
        let (status, body) = post_json_endpoint(
            &format!("http://localhost:{port}/ping"),
            Some("test-token"),
            b"{}",
            HttpPostOptions::default(),
        )
        .expect("localhost must fall back from ::1 to 127.0.0.1");
        assert_eq!(status, 200);
        assert_eq!(body, "{\"ok\":true}");
        let _ = handle.join();
    }
}
