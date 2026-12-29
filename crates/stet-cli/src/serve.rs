//! `stet serve` — pure-Rust `std::net::TcpListener` localhost HTTP server for browsing the v8
//! Field, completing *Genesis Census v1*, and serving `POST /api/stet-v8`.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use stet_vault::v8::daemon::dispatch_value;
use stet_vault::v8::Vault;

const EMBEDDED_WEB_UI: &str = include_str!("web_ui.html");
const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_HTTP_HEADER_LINE_BYTES: usize = 8 * 1024;
const MAX_HTTP_HEADER_TOTAL_BYTES: usize = 64 * 1024;
const MAX_HTTP_HEADERS: usize = 128;
const SESSION_COOKIE: &str = "stet_session";
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(2);
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONCURRENT_SERVE_WORKERS: usize = 16;

/// Closed allowlist of local human web UI methods exposed over `POST /api/stet-v8`.
const WEB_V8_METHODS: &[&str] = &[
    "ping",
    "health",
    "field_state",
    "burst_graph",
    "search_field",
    "walk_arrows",
    "get_node_subgraph",
    "get_topic_brief",
    "propose_arrow",
    "preview_settle_edition",
    "approve_public_promotion",
    "compile_ontology",
    "active_embedding_space",
    "create_document",
    "upsert_live_projection",
    "settle_live_projections",
    "delete_live_projection",
    "save_essay_draft",
    "load_essay_automerge",
    "cite_external_source",
    "align_memes",
    "set_off_the_record",
    "shred_scratchpad",
    "settle_edition",
    "mint_quote_span",
    "stage_prompt_trace",
    "ingest_trace",
    "ingest_v8_pulse",
    "update_local_meta",
    "vote_arrow",
    "resolve_margin_card",
    "import_dsh_turn",
    "set_node_visibility",
    "set_visibility",
    "set_ui_state",
    "attest_standing",
    "attest_arrow",
    "prune_node",
    "seed_census",
    "census_state",
    "answer_census",
    "census_respond",
    "export_jsonl",
    "import_peer_jsonl",
    "import_jsonl",
    "render_credo",
    "diff_census",
    "credo_diff",
    "export_nostr",
    "create_node",
    "create_arrow",
    "active_profile",
    "set_active_profile",
    "get_model_posture_policies",
    "set_model_posture_policy",
    "delete_model_posture_policy",
    "reanalyze_taste",
    "add_taste_rule",
    "set_taste_rule_active",
    "get_taste_profile",
    "get_cognitive_profile",
    "compute_superposition",
    "replay_node_lineage",
    "get_recent_friction_events",
    "promote_motifs",
    "record_project_note",
    "list_projects",
    "project_decisions_for_code",
    "render_project_markdown",
    "set_project_thought_field_visibility",
];

/// Strict fail-closed MCP allowlist exposed on `POST /mcp` for remote split-engine clients
/// (`stet mcp --remote ...`, Planes 1–2 only). NEVER exposes human-only mutation routes such as
/// `create_document`, `set_visibility`, `prune_node`, or `export_jsonl`.
const MCP_REMOTE_METHODS: &[&str] = &[
    "ping",
    "search_field",
    "query_timeline",
    "get_session_turns",
    "get_readable_nodes_by_ids",
    "walk_arrows",
    "get_node_subgraph",
    "get_topic_brief",
    "propose_arrow",
    "propose_node",
    "replay_node_lineage",
    "get_recent_friction_events",
    "get_taste_profile",
    "get_cognitive_profile",
    "compute_superposition",
    "propose_margin_card",
    "get_meme_web",
    "get_chronology_findings",
    "get_subconscious_inbox",
    "get_memome_strands",
    "list_memome_flags_mcp",
    "set_memome_flag_mcp",
    "record_project_note",
    "project_decisions_for_code",
    "list_projects",
];

pub struct ServeOptions {
    pub host: String,
    pub port: u16,
    pub allow_remote: bool,
    pub no_auth: bool,
    pub explicit_token: Option<String>,
    pub max_requests: Option<usize>,
    pub json_output: bool,
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn is_loopback_host_header(raw_host: &str) -> bool {
    let trimmed = raw_host.trim();
    if trimmed.is_empty() {
        return false;
    }
    let host_part = if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((inside, after)) = rest.split_once(']') else {
            return false;
        };
        if !after.is_empty() {
            let Some(port_str) = after.strip_prefix(':') else {
                return false;
            };
            if port_str.is_empty() || port_str.parse::<u16>().is_err() {
                return false;
            }
        }
        inside
    } else if trimmed == "::1" {
        "::1"
    } else if let Some((h, port_str)) = trimmed.rsplit_once(':') {
        if h.contains(':') || port_str.is_empty() || port_str.parse::<u16>().is_err() {
            return false;
        }
        h
    } else {
        trimmed
    };

    is_loopback_host(host_part)
}

fn is_allowed_loopback_origin(origin: &str, bound_port: u16) -> bool {
    let o = origin.trim();
    if o.eq_ignore_ascii_case(&format!("http://127.0.0.1:{bound_port}"))
        || o.eq_ignore_ascii_case(&format!("http://localhost:{bound_port}"))
        || o.eq_ignore_ascii_case(&format!("http://[::1]:{bound_port}"))
    {
        return true;
    }
    if bound_port == 80 {
        return o.eq_ignore_ascii_case("http://127.0.0.1")
            || o.eq_ignore_ascii_case("http://localhost")
            || o.eq_ignore_ascii_case("http://[::1]");
    }
    false
}

fn is_json_content_type(req: &HttpRequest) -> bool {
    let Some(ct) = req.headers.get("content-type") else {
        return false;
    };
    let media_type = ct.split(';').next().unwrap_or("").trim();
    media_type.eq_ignore_ascii_case("application/json")
}

fn generate_ephemeral_token() -> Result<String, String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes)
        .map_err(|e| format!("OS entropy unavailable for HTTP session token: {e}"))?;
    Ok(hex::encode(bytes))
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    let mut diff = 0u8;
    for (ba, bb) in a.bytes().zip(b.bytes()) {
        diff |= ba ^ bb;
    }
    diff == 0
}

struct HttpRequest {
    method: String,
    path: String,
    query: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

fn read_bounded_line(
    reader: &mut BufReader<&mut TcpStream>,
    max_bytes: usize,
) -> Result<String, String> {
    let mut buf = Vec::new();
    let n = reader
        .take((max_bytes + 1) as u64)
        .read_until(b'\n', &mut buf)
        .map_err(|e| format!("read header line: {e}"))?;
    if n > max_bytes {
        return Err("HTTP header line exceeds 8 KiB limit".into());
    }
    String::from_utf8(buf).map_err(|_| "invalid UTF-8 in HTTP header".into())
}

fn read_http_request(stream: &mut TcpStream) -> Result<Option<HttpRequest>, String> {
    let header_deadline = Instant::now() + HEADER_READ_TIMEOUT;
    let _ = stream.set_read_timeout(Some(HEADER_READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let mut reader = BufReader::new(stream);
    let request_line = read_bounded_line(&mut reader, MAX_HTTP_HEADER_LINE_BYTES)?;
    if request_line.trim().is_empty() {
        return Ok(None);
    }
    let mut total_header_bytes = request_line.len();

    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return Err("malformed HTTP request line".into());
    }
    let method = parts[0].to_ascii_uppercase();
    let raw_target = parts[1];
    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p.to_owned(), q.to_owned()),
        None => (raw_target.to_owned(), String::new()),
    };

    let mut headers = BTreeMap::new();
    loop {
        let Some(remaining) = header_deadline.checked_duration_since(Instant::now()) else {
            return Err("HTTP header read timed out".into());
        };
        let _ = reader.get_ref().set_read_timeout(Some(remaining));
        let line = read_bounded_line(&mut reader, MAX_HTTP_HEADER_LINE_BYTES)?;
        if line.is_empty() || line == "\r\n" || line == "\n" {
            break;
        }
        total_header_bytes += line.len();
        if total_header_bytes > MAX_HTTP_HEADER_TOTAL_BYTES {
            return Err("HTTP headers exceed 64 KiB limit".into());
        }
        if headers.len() >= MAX_HTTP_HEADERS {
            return Err("HTTP header count exceeds limit".into());
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    let content_length = headers
        .get("content-length")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    if content_length > MAX_HTTP_BODY_BYTES {
        return Err("request body exceeds 4 MiB limit".into());
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        let _ = reader.get_ref().set_read_timeout(Some(BODY_READ_TIMEOUT));
        reader
            .read_exact(&mut body)
            .map_err(|e| format!("read body: {e}"))?;
    }

    Ok(Some(HttpRequest {
        method,
        path,
        query,
        headers,
        body,
    }))
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key && !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

fn cookie_value<'a>(cookie_header: &'a str, name: &str) -> Option<&'a str> {
    for part in cookie_header.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == name && !v.trim().is_empty() {
                return Some(v.trim());
            }
        }
    }
    None
}

fn request_authorized(req: &HttpRequest, expected_token: Option<&str>) -> bool {
    let Some(expected) = expected_token else {
        return true;
    };
    if let Some(qtok) = query_param(&req.query, "token") {
        if constant_time_eq(expected, qtok) {
            return true;
        }
    }
    if let Some(auth) = req.headers.get("authorization") {
        if let Some(rest) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("bearer "))
        {
            if constant_time_eq(expected, rest.trim()) {
                return true;
            }
        }
    }
    if let Some(xtok) = req.headers.get("x-stet-token") {
        if constant_time_eq(expected, xtok.trim()) {
            return true;
        }
    }
    if let Some(cookies) = req.headers.get("cookie") {
        if let Some(ctok) = cookie_value(cookies, SESSION_COOKIE) {
            if constant_time_eq(expected, ctok) {
                return true;
            }
        }
    }
    false
}

fn write_http_response(
    stream: &mut TcpStream,
    status_code: u16,
    status_text: &str,
    content_type: &str,
    extra_header: Option<(&str, &str)>,
    body: &[u8],
) {
    let mut head = format!(
        "HTTP/1.1 {status_code} {status_text}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n",
        body.len()
    );
    if let Some((hk, hv)) = extra_header {
        head.push_str(&format!("{hk}: {hv}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn write_json_response(
    stream: &mut TcpStream,
    status_code: u16,
    status_text: &str,
    payload: &Value,
) {
    let bytes = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    write_http_response(
        stream,
        status_code,
        status_text,
        "application/json; charset=utf-8",
        None,
        &bytes,
    );
}

fn handle_http_connection(
    mut stream: TcpStream,
    vault: &Vault,
    expected_token: Option<&str>,
    bound_port: u16,
    allow_remote: bool,
) {
    let req = match read_http_request(&mut stream) {
        Ok(Some(r)) => r,
        Ok(None) => return,
        Err(msg) => {
            write_json_response(
                &mut stream,
                400,
                "Bad Request",
                &json!({"ok": false, "error": {"code": "invalid_request", "message": msg}}),
            );
            return;
        }
    };

    if !allow_remote {
        if let Some(host_hdr) = req.headers.get("host") {
            if !is_loopback_host_header(host_hdr) {
                write_json_response(
                    &mut stream,
                    403,
                    "Forbidden",
                    &json!({"ok": false, "error": {"code": "forbidden_host", "message": "non-loopback Host header rejected"}}),
                );
                return;
            }
        }
    }

    if !request_authorized(&req, expected_token) {
        write_json_response(
            &mut stream,
            401,
            "Unauthorized",
            &json!({"ok": false, "error": {"code": "unauthorized", "message": "missing or invalid session token"}}),
        );
        return;
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => {
            let set_cookie = expected_token
                .map(|tok| format!("{SESSION_COOKIE}={tok}; HttpOnly; SameSite=Strict; Path=/"));
            let extra = set_cookie.as_deref().map(|v| ("Set-Cookie", v));
            write_http_response(
                &mut stream,
                200,
                "OK",
                "text/html; charset=utf-8",
                extra,
                EMBEDDED_WEB_UI.as_bytes(),
            );
        }
        ("GET", "/api/health") => match dispatch_value(vault, "health", json!({})) {
            Ok(val) => {
                write_json_response(&mut stream, 200, "OK", &json!({"ok": true, "value": val}))
            }
            Err(err) => write_json_response(
                &mut stream,
                500,
                "Internal Server Error",
                &json!({"ok": false, "error": err}),
            ),
        },
        ("POST", "/api/stet-v8") => {
            if let Some(sfs) = req.headers.get("sec-fetch-site") {
                let sfs_val = sfs.trim();
                if !sfs_val.eq_ignore_ascii_case("same-origin")
                    && !sfs_val.eq_ignore_ascii_case("none")
                {
                    write_json_response(
                        &mut stream,
                        403,
                        "Forbidden",
                        &json!({"ok": false, "error": {"code": "forbidden_origin", "message": "cross-site request rejected"}}),
                    );
                    return;
                }
            }
            if !allow_remote {
                if let Some(origin) = req.headers.get("origin") {
                    if !is_allowed_loopback_origin(origin, bound_port) {
                        write_json_response(
                            &mut stream,
                            403,
                            "Forbidden",
                            &json!({"ok": false, "error": {"code": "forbidden_origin", "message": "cross-origin request rejected"}}),
                        );
                        return;
                    }
                }
            }
            if !is_json_content_type(&req) {
                write_json_response(
                    &mut stream,
                    415,
                    "Unsupported Media Type",
                    &json!({"ok": false, "error": {"code": "unsupported_media_type", "message": "Content-Type must be application/json"}}),
                );
                return;
            }
            let parsed: Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(err) => {
                    write_json_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({"ok": false, "error": {"code": "invalid_request", "message": format!("invalid JSON: {err}")}}),
                    );
                    return;
                }
            };
            let Some(obj) = parsed.as_object() else {
                write_json_response(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({"ok": false, "error": {"code": "invalid_request", "message": "body must be a JSON object"}}),
                );
                return;
            };
            let Some(method) = obj.get("method").and_then(Value::as_str) else {
                write_json_response(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({"ok": false, "error": {"code": "invalid_request", "message": "method is required"}}),
                );
                return;
            };
            if !WEB_V8_METHODS.contains(&method) {
                write_json_response(
                    &mut stream,
                    404,
                    "Not Found",
                    &json!({"ok": false, "error": {"code": "unknown_method", "message": format!("unknown or disallowed method `{method}`")}}),
                );
                return;
            }
            let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
            match dispatch_value(vault, method, params) {
                Ok(value) => write_json_response(
                    &mut stream,
                    200,
                    "OK",
                    &json!({"ok": true, "value": value}),
                ),
                Err(error) => write_json_response(
                    &mut stream,
                    200,
                    "OK",
                    &json!({"ok": false, "error": error}),
                ),
            }
        }
        ("POST", "/api/stet-cjk") => {
            if let Some(sfs) = req.headers.get("sec-fetch-site") {
                let sfs_val = sfs.trim();
                if !sfs_val.eq_ignore_ascii_case("same-origin")
                    && !sfs_val.eq_ignore_ascii_case("none")
                {
                    write_json_response(
                        &mut stream,
                        403,
                        "Forbidden",
                        &json!({"ok": false, "error": {"code": "forbidden_origin", "message": "cross-site request rejected"}}),
                    );
                    return;
                }
            }
            if !allow_remote {
                if let Some(origin) = req.headers.get("origin") {
                    if !is_allowed_loopback_origin(origin, bound_port) {
                        write_json_response(
                            &mut stream,
                            403,
                            "Forbidden",
                            &json!({"ok": false, "error": {"code": "forbidden_origin", "message": "cross-origin request rejected"}}),
                        );
                        return;
                    }
                }
            }
            if !is_json_content_type(&req) {
                write_json_response(
                    &mut stream,
                    415,
                    "Unsupported Media Type",
                    &json!({"ok": false, "error": {"code": "unsupported_media_type", "message": "Content-Type must be application/json"}}),
                );
                return;
            }
            let parsed: Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(err) => {
                    write_json_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({"ok": false, "error": {"code": "invalid_request", "message": format!("invalid JSON: {err}")}}),
                    );
                    return;
                }
            };
            let Some(obj) = parsed.as_object() else {
                write_json_response(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({"ok": false, "error": {"code": "invalid_request", "message": "body must be a JSON object"}}),
                );
                return;
            };
            let Some(method) = obj.get("method").and_then(Value::as_str) else {
                write_json_response(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({"ok": false, "error": {"code": "invalid_request", "message": "method is required"}}),
                );
                return;
            };
            let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
            match crate::cjk::dispatch_cjk_rpc(method, &params) {
                Ok(value) => write_json_response(
                    &mut stream,
                    200,
                    "OK",
                    &json!({"ok": true, "value": value}),
                ),
                Err(error) => write_json_response(
                    &mut stream,
                    200,
                    "OK",
                    &json!({"ok": false, "error": error}),
                ),
            }
        }
        ("POST", "/mcp") => {
            // Remote MCP requires explicit Bearer/token auth (never unauthenticated remote writes).
            if allow_remote && expected_token.is_none() {
                write_json_response(
                    &mut stream,
                    403,
                    "Forbidden",
                    &json!({"ok": false, "error": {"code": "auth_required", "message": "remote /mcp requires an explicit Bearer token"}}),
                );
                return;
            }
            if !is_json_content_type(&req) {
                write_json_response(
                    &mut stream,
                    415,
                    "Unsupported Media Type",
                    &json!({"ok": false, "error": {"code": "unsupported_media_type", "message": "Content-Type must be application/json"}}),
                );
                return;
            }
            let parsed: Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(err) => {
                    write_json_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({"ok": false, "error": {"code": "invalid_request", "message": format!("invalid JSON: {err}")}}),
                    );
                    return;
                }
            };
            let Some(obj) = parsed.as_object() else {
                write_json_response(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({"ok": false, "error": {"code": "invalid_request", "message": "body must be a JSON object"}}),
                );
                return;
            };
            let Some(method) = obj.get("method").and_then(Value::as_str) else {
                write_json_response(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({"ok": false, "error": {"code": "invalid_request", "message": "method is required"}}),
                );
                return;
            };
            if !MCP_REMOTE_METHODS.contains(&method) {
                write_json_response(
                    &mut stream,
                    404,
                    "Not Found",
                    &json!({"ok": false, "error": {"code": "unknown_method", "message": format!("method `{method}` is not permitted on /mcp")}}),
                );
                return;
            }
            let mut params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
            if method == "record_project_note" {
                if let Some(map) = params.as_object_mut() {
                    map.insert("as_human".into(), json!(false));
                    map.insert("thought_field_visible".into(), json!(false));
                }
            }
            match dispatch_value(vault, method, params) {
                Ok(value) => write_json_response(
                    &mut stream,
                    200,
                    "OK",
                    &json!({"ok": true, "value": value}),
                ),
                Err(error) => write_json_response(
                    &mut stream,
                    200,
                    "OK",
                    &json!({"ok": false, "error": error}),
                ),
            }
        }
        _ => {
            write_json_response(
                &mut stream,
                404,
                "Not Found",
                &json!({"ok": false, "error": {"code": "not_found", "message": "route not found"}}),
            );
        }
    }
}

struct WorkerSlotGuard {
    active: Arc<(Mutex<usize>, Condvar)>,
}

impl Drop for WorkerSlotGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.active;
        if let Ok(mut count) = lock.lock() {
            *count = count.saturating_sub(1);
            cvar.notify_all();
        }
    }
}

pub fn run_serve(vault: Arc<Vault>, opts: ServeOptions) -> Result<(), String> {
    if !opts.allow_remote && !is_loopback_host(&opts.host) {
        return Err(format!(
            "refusing to bind non-loopback host `{}` without `--allow-remote`",
            opts.host
        ));
    }

    let token = if opts.no_auth {
        None
    } else if let Some(explicit) = opts.explicit_token {
        Some(explicit)
    } else {
        Some(generate_ephemeral_token()?)
    };

    let listener = TcpListener::bind((opts.host.as_str(), opts.port))
        .map_err(|e| format!("cannot bind {}:{}: {e}", opts.host, opts.port))?;
    let bound = listener
        .local_addr()
        .map_err(|e| format!("cannot read bound address: {e}"))?;

    let base_url = format!("http://{}:{}", bound.ip(), bound.port());
    let launch_url = match &token {
        Some(tok) => format!("{base_url}/?token={tok}"),
        None => format!("{base_url}/"),
    };

    if opts.json_output {
        let info = json!({
            "base_url": base_url,
            "url": launch_url,
            "host": bound.ip().to_string(),
            "port": bound.port(),
            "auth_required": token.is_some(),
            "token": token,
        });
        println!("{}", serde_json::to_string(&info).unwrap());
    } else {
        println!("Stet Web Studio listening on {launch_url}");
    }
    let _ = std::io::stdout().flush();

    let active_workers = Arc::new((Mutex::new(0usize), Condvar::new()));
    let mut served = 0usize;
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                // Bounded worker cap (`<= MAX_CONCURRENT_SERVE_WORKERS`) so idle preconnect
                // sockets cannot starve concurrent requests or exhaust OS threads.
                {
                    let (lock, cvar) = &*active_workers;
                    let mut count = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    while *count >= MAX_CONCURRENT_SERVE_WORKERS {
                        count = cvar
                            .wait(count)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                    *count += 1;
                }
                let worker_vault = Arc::clone(&vault);
                let worker_token = token.clone();
                let worker_port = bound.port();
                let worker_allow_remote = opts.allow_remote;
                let guard = WorkerSlotGuard {
                    active: Arc::clone(&active_workers),
                };
                if let Err(err) = std::thread::Builder::new()
                    .name("stet-serve-worker".into())
                    .spawn(move || {
                        let _guard = guard;
                        handle_http_connection(
                            stream,
                            &worker_vault,
                            worker_token.as_deref(),
                            worker_port,
                            worker_allow_remote,
                        );
                        // Release `Arc<Vault>` BEFORE `_guard` notifies the main drain loop so
                        // `Arc::try_unwrap(vault)` in the caller deterministically succeeds.
                        drop(worker_vault);
                    })
                {
                    eprintln!("stet serve: failed to spawn worker thread: {err}");
                    // `guard` drops on this branch if moved or here if not moved.
                }
                served += 1;
                if opts.max_requests.is_some_and(|max| served >= max) {
                    break;
                }
            }
            Err(err) => eprintln!("stet serve: accept error: {err}"),
        }
    }

    // Drain in-flight worker threads cleanly before returning and closing the Vault.
    let (lock, cvar) = &*active_workers;
    let mut count = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    while *count > 0 {
        count = cvar
            .wait(count)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        is_allowed_loopback_origin, is_json_content_type, is_loopback_host_header, HttpRequest,
    };
    use std::collections::BTreeMap;

    #[test]
    fn loopback_host_header_blocks_dns_rebinding() {
        assert!(is_loopback_host_header("127.0.0.1:8787"));
        assert!(is_loopback_host_header("127.0.0.1"));
        assert!(is_loopback_host_header("localhost:8787"));
        assert!(is_loopback_host_header("LOCALHOST"));
        assert!(is_loopback_host_header("[::1]:8787"));
        assert!(is_loopback_host_header("[::1]"));
        assert!(is_loopback_host_header("::1"));
        assert!(!is_loopback_host_header("evil.com:8787"));
        assert!(!is_loopback_host_header("localhost.evil.com:8787"));
        assert!(!is_loopback_host_header("127.0.0.1:notaport"));
        assert!(!is_loopback_host_header("[::1]evil"));
    }

    #[test]
    fn origin_and_content_type_checks_block_cross_port_csrf() {
        assert!(is_allowed_loopback_origin("http://127.0.0.1:8787", 8787));
        assert!(is_allowed_loopback_origin("http://localhost:8787", 8787));
        assert!(is_allowed_loopback_origin("http://[::1]:8787", 8787));
        assert!(!is_allowed_loopback_origin("http://127.0.0.1:9999", 8787));
        assert!(!is_allowed_loopback_origin("http://evil.example", 8787));
        assert!(!is_allowed_loopback_origin("null", 8787));

        let make_req = |ct: Option<&str>| {
            let mut headers = BTreeMap::new();
            if let Some(v) = ct {
                headers.insert("content-type".to_owned(), v.to_owned());
            }
            HttpRequest {
                method: "POST".to_owned(),
                path: "/api/stet-v8".to_owned(),
                query: String::new(),
                headers,
                body: Vec::new(),
            }
        };
        assert!(is_json_content_type(&make_req(Some("application/json"))));
        assert!(is_json_content_type(&make_req(Some(
            "application/json; charset=utf-8"
        ))));
        assert!(!is_json_content_type(&make_req(Some("text/plain"))));
        assert!(!is_json_content_type(&make_req(Some(
            "application/x-www-form-urlencoded"
        ))));
        assert!(!is_json_content_type(&make_req(None)));
    }
}
