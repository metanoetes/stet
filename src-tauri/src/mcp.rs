//! `stet-mcp`: MCP over stdio on one side, the app's line protocol on the other (`docs/HERMES_BRIDGE.md` §7).
//!
//! The binary is a pipe with names on it. It holds no state, opens no database, never sees a key, and makes no decisions:
//! every refusal is the daemon's (`store::tools`), so a second client cannot invent a different policy. That is what "thin
//! client" has to mean — the alternative is two places that decide what an agent may do.
//!
//! The protocol is newline-delimited JSON-RPC 2.0, which is what MCP over stdio is. Requests are answered; notifications
//! are not (a response with no id is a protocol error, not politeness).

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// The five tools, as MCP sees them: names and input shapes only. Every schema here mirrors `store::tools`, and the
/// daemon re-validates regardless — a schema is documentation, not enforcement.
pub fn tools() -> Value {
    json!([
        {
            "name": "get_document_with_attribution",
            "description": "The document's paragraphs with their text, their writer attribution, the current heads, and any open proposals with computed staleness. Refused for a vault-only document.",
            "inputSchema": { "type": "object", "properties": { "doc_id": { "type": "string" } }, "required": ["doc_id"] }
        },
        {
            "name": "replay_node_lineage",
            "description": "One paragraph's whole story: its lineage rows and the nodes it walks through.",
            "inputSchema": { "type": "object", "properties": { "doc_id": { "type": "string" }, "node_id": { "type": "string" } }, "required": ["doc_id", "node_id"] }
        },
        {
            "name": "get_recent_friction_events",
            "description": "Closed edit bursts, newest first, with the friction metrics and the thresholds that produced them.",
            "inputSchema": { "type": "object", "properties": { "doc_id": { "type": "string" }, "limit": { "type": "integer", "maximum": 100 } }, "required": ["doc_id"] }
        },
        {
            "name": "get_taste_profile",
            "description": "The author's effective taste profile: traits in force, rules, and the negative space (muted traits are constraints, not statistics).",
            "inputSchema": { "type": "object", "properties": { "doc_id": { "type": "string" } }, "required": ["doc_id"] }
        },
        {
            "name": "propose_margin_card",
            "description": "Propose ONE margin card: a COMMENT (no text to apply) or an INLINE_EDIT quoting the paragraph exactly as it reads now. The card is a row; only a human click applies text.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "doc_id": { "type": "string" },
                    "target_node_id": { "type": "string" },
                    "action": { "type": "string", "enum": ["COMMENT", "INLINE_EDIT"] },
                    "body": { "type": "string" },
                    "before_text": { "type": "string" },
                    "proposed_text": { "type": "string" },
                    "rationale": { "type": "string" },
                    "base_heads": { "type": "array", "items": { "type": "string" } },
                    "thread_id": { "type": ["string", "null"] },
                    "recipe": { "type": "string" },
                    "idempotency_key": { "type": "string" },
                    "evidence": { "type": "object" }
                },
                "required": ["doc_id", "target_node_id", "action"]
            }
        }
    ])
}

/// One line of the daemon protocol, as a client sends it.
pub fn request(token: &str, tool: &str, args: &Value) -> Value {
    json!({ "token": token, "tool": tool, "args": args })
}

/// A connection to the running app. One line out, one line back; no retries, because a retry of a card is a second card
/// unless it carries an idempotency key — and that is the caller's decision, not this pipe's.
pub struct SocketClient {
    pub socket: PathBuf,
    pub token: String,
}

impl SocketClient {
    /// The defaults the app writes to: `<app data>/stet.sock` and `stet.token` beside it. Overridable by env for a
    /// development build, which is the only way to run this without launching the app.
    pub fn from_env() -> Self {
        let dir = std::env::var("STET_DATA_DIR").map(PathBuf::from).unwrap_or_else(|_| default_data_dir());
        SocketClient {
            socket: dir.join("stet.sock"),
            token: std::env::var("STET_TOKEN").unwrap_or_else(|_| std::fs::read_to_string(dir.join("stet.token")).unwrap_or_default()),
        }
    }

    pub fn call(&self, tool: &str, args: &Value) -> std::io::Result<Value> {
        let mut stream = UnixStream::connect(&self.socket)?;
        let line = serde_json::to_string(&request(&self.token, tool, args)).unwrap_or_default();
        writeln!(stream, "{line}")?;
        stream.flush()?;
        let mut answer = String::new();
        BufReader::new(stream).read_line(&mut answer)?;
        serde_json::from_str(&answer).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))
    }
}

fn default_data_dir() -> PathBuf {
    // macOS: ~/Library/Application Support/<bundle id>. The bundle identifier is the app's own (tauri.conf.json).
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join("Library/Application Support/com.stet.app")
}

/// The MCP surface, as a function: one JSON-RPC line in, one line out (or `None` for a notification). The transport is a
/// closure so the whole surface is testable without a socket, and the daemon stays the only place a decision is made.
pub fn handle_line(line: &str, client: &SocketClient) -> Option<String> {
    handle_with(line, &|tool, args| client.call(tool, args))
}

pub fn handle_with(line: &str, call: &dyn Fn(&str, &Value) -> std::io::Result<Value>) -> Option<String> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return Some(error_response(Value::Null, -32700, &format!("parse error: {e}"))),
    };
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or_default();
    // A notification has no id: answer nothing at all.
    let Some(id) = id else { return None };
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "stet", "version": env!("CARGO_PKG_VERSION") }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools() })),
        "tools/call" => call_tool(&req, call),
        other => Err((-32601, format!("no method {other}"))),
    };
    Some(match result {
        Ok(v) => json!({ "jsonrpc": "2.0", "id": id, "result": v }).to_string(),
        Err((code, why)) => error_response(id, code, &why),
    })
}

/// A tool call: forwarded verbatim, and a daemon refusal becomes MCP's `isError` content rather than a transport error.
/// The model reads refusals; it should not be able to mistake one for a broken server.
fn call_tool(req: &Value, call: &dyn Fn(&str, &Value) -> std::io::Result<Value>) -> Result<Value, (i64, String)> {
    let params = req.get("params").cloned().unwrap_or(Value::Null);
    let name = params.get("name").and_then(Value::as_str).ok_or((-32602, "tools/call needs a name".to_owned()))?;
    let args = params.get("arguments").cloned().unwrap_or(json!({}));
    if !tools().as_array().expect("tools is an array").iter().any(|t| t["name"] == name) {
        return Err((-32602, format!("no tool named {name}")));
    }
    match call(name, &args) {
        Ok(answer) => {
            let text = answer.get("ok").cloned().unwrap_or_else(|| answer.clone());
            let is_error = answer.get("ok").is_none();
            Ok(json!({
                "content": [{ "type": "text", "text": serde_json::to_string(&text).unwrap_or_default() }],
                "isError": is_error
            }))
        }
        // The app is not running (or the token is stale): a transport failure, and the caller is told to start it.
        Err(e) => Err((-32000, format!("Stet is not answering on its socket: {e}"))),
    }
}

fn error_response(id: Value, code: i64, why: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": why } }).to_string()
}

/// Read lines from `input`, write answers to `output`, until stdin closes. The loop has no logic in it: every decision is
/// in `handle_line`, which is why that function is testable without a process.
pub fn serve_stdio(input: impl BufRead, mut output: impl Write, client: SocketClient) -> std::io::Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(answer) = handle_line(&line, &client) {
            writeln!(output, "{answer}")?;
            output.flush()?;
        }
    }
    Ok(())
}

/// Exposed for `stet_mcp`'s `--help` and for a test that wants the data dir without launching the app.
pub fn data_dir() -> PathBuf {
    default_data_dir()
}

#[cfg(test)]
include!("mcp_tests.rs");
