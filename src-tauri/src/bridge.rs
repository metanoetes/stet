//! The daemon's side of the MCP boundary (`docs/HERMES_BRIDGE.md` §1, §7): one unix socket, one JSON object per line,
//! and nothing in it that a Tauri command could do but a socket must not.
//!
//! **The protocol is a function, not a server.** [`Bridge::handle`] takes a line and returns a line; the socket loop below
//! is a thin wrapper that reads and writes. That is what lets the whole surface — every refusal, the token, the tool
//! dispatch — be tested headlessly, with a real database and no socket, and keeps the networking to code that has no
//! decisions in it.
//!
//! **What it can reach.** Reads go through a `query_only` connection (the caller supplies the opener, so a test can hand
//! it an in-memory vault); the one write goes through the writer queue the app already owns, so a card is a normal
//! committed row with a `DurableAck` like every other write. The bridge never opens the database itself and never sees a
//! key: `stet-mcp` is a client of *this*, and this is a client of the vault.
//!
//! **The token.** The app writes a 32-byte hex token to a `0600` file in its own data directory and compares every line
//! against it. The socket is `0600` too, so the only reachable peers are processes that can already read the user's files —
//! the token is there to stop a *stale* socket (another build, another profile) from answering, not to defend the disk.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::tools::{self, CardAction, CardPolicy, NewCardRequest, Refusal, ToolError};
use crate::store::{policy, StoreError};
use crate::workers::agent::Session;

/// What a request may ask for. Kept as strings on the wire so an unknown tool is a refusal, not a deserialization error.
#[derive(Debug, Clone, Deserialize)]
pub struct Request {
    pub token: String,
    pub tool: String,
    #[serde(default)]
    pub args: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct Response {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ok: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Refusal>,
}

impl Response {
    fn ok(v: Value) -> Self {
        Response { ok: Some(v), error: None }
    }
    fn refused(code: &'static str, why: impl Into<String>) -> Self {
        Response { ok: None, error: Some(Refusal { code, why: why.into() }) }
    }
    fn from_tool<T: Serialize>(r: std::result::Result<T, ToolError>) -> Self {
        match r {
            Ok(v) => Response::ok(serde_json::to_value(v).unwrap_or(Value::Null)),
            Err(ToolError::Refused(r)) => Response { ok: None, error: Some(r) },
            Err(ToolError::Store(e)) => Response::refused("store", e.to_string()),
        }
    }
}

/// Everything the bridge is allowed to touch, injected so tests can supply an in-memory vault and a fake clock.
pub struct Bridge {
    pub token: String,
    /// A `query_only` reader. The caller owns how it is opened; nothing here knows about a keychain.
    pub open: Box<dyn Fn() -> Result<Connection, StoreError> + Send + Sync>,
    /// One writer-queue job. Returns after COMMIT, so a card is durable before the answer is written — and it returns the
    /// tool's own refusal rather than flattening it into a store error: the caller has to be able to tell "your card is
    /// stale" from "the disk refused".
    pub write: Box<dyn Fn(Box<dyn FnOnce(&rusqlite::Transaction<'_>) -> std::result::Result<(), ToolError> + Send>) -> Result<WriteOutcome, StoreError> + Send + Sync>,
    pub session: Arc<Session>,
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Mints ids (`p_…`, `m_…`). Injected for the same reason the clock is.
    pub mint: Arc<dyn Fn(&str) -> String + Send + Sync>,
    /// The agent identity a card is written under: this vault's NIP-06 child key, never the human's.
    pub agent_pubkey: [u8; 32],
}

/// What a write job came to: committed, or refused by a rule the tool owns (nothing was written).
#[derive(Debug)]
pub enum WriteOutcome {
    Committed,
    Refused(Refusal),
}

pub const TOOLS: [&str; 6] = [
    "get_document_with_attribution",
    "replay_node_lineage",
    "get_recent_friction_events",
    "get_taste_profile",
    "propose_margin_card",
    // Not a tool Hermes calls: the liveness line a client uses to find out whether the app is running at all.
    "health",
];

impl Bridge {
    /// The whole protocol: one line in, one line out. Never panics on a caller's input.
    pub fn handle(&self, line: &str) -> String {
        let response = self.dispatch(line);
        serde_json::to_string(&response).unwrap_or_else(|_| {
            r#"{"error":{"code":"internal","why":"the answer could not be serialized"}}"#.to_owned()
        })
    }

    fn dispatch(&self, line: &str) -> Response {
        let req: Request = match serde_json::from_str(line) {
            Ok(r) => r,
            Err(e) => return Response::refused("bad_request", format!("not a request object: {e}")),
        };
        // The token is checked before the tool name, so an unauthorized caller learns nothing about this build.
        if req.token != self.token {
            return Response::refused("unauthorized", "the token does not match this session");
        }
        let now = (self.clock)();
        match req.tool.as_str() {
            "health" => Response::ok(json!({ "running": true, "tools": TOOLS, "session_start_ms": self.session.start_ms })),
            "get_document_with_attribution" => {
                let doc = match arg_str(&req.args, "doc_id") {
                    Ok(d) => d,
                    Err(r) => return r,
                };
                self.read(|conn| tools::document_with_attribution(conn, &doc))
            }
            "replay_node_lineage" => {
                let (Ok(doc), Ok(node)) = (arg_str(&req.args, "doc_id"), arg_str(&req.args, "node_id")) else {
                    return Response::refused("bad_request", "doc_id and node_id are required");
                };
                self.read(|conn| tools::replay_node_lineage(conn, &doc, &node))
            }
            "get_recent_friction_events" => {
                let Ok(doc) = arg_str(&req.args, "doc_id") else {
                    return Response::refused("bad_request", "doc_id is required");
                };
                let limit = req.args.get("limit").and_then(Value::as_i64).unwrap_or(20);
                self.read(|conn| tools::recent_friction_events(conn, &doc, limit))
            }
            "get_taste_profile" => {
                let Ok(doc) = arg_str(&req.args, "doc_id") else {
                    return Response::refused("bad_request", "doc_id is required");
                };
                self.read(|conn| tools::taste_profile(conn, &doc, now))
            }
            "propose_margin_card" => self.propose(&req.args, now),
            other => Response::refused("unknown_tool", format!("no tool named {other}")),
        }
    }

    fn read<T: Serialize>(&self, f: impl FnOnce(&Connection) -> std::result::Result<T, ToolError>) -> Response {
        match (self.open)() {
            Ok(conn) => Response::from_tool(f(&conn)),
            Err(e) => Response::refused("store", e.to_string()),
        }
    }

    fn propose(&self, args: &Value, now: i64) -> Response {
        let (Ok(doc), Ok(node)) = (arg_str(args, "doc_id"), arg_str(args, "target_node_id")) else {
            return Response::refused("bad_request", "doc_id and target_node_id are required");
        };
        if let Err(r) = require_not_vault_only(self.open.as_ref(), &doc) {
            return r;
        }
        let action = match args.get("action").and_then(Value::as_str) {
            Some("COMMENT") => {
                let Ok(body) = arg_str(args, "body") else {
                    return Response::refused("bad_request", "a COMMENT needs a body");
                };
                CardAction::Comment { thread_id: args.get("thread_id").and_then(Value::as_str).map(str::to_owned), body }
            }
            Some("INLINE_EDIT") => {
                let (Ok(before), Ok(proposed), Ok(rationale)) =
                    (arg_str(args, "before_text"), arg_str(args, "proposed_text"), arg_str(args, "rationale"))
                else {
                    return Response::refused("bad_request", "an INLINE_EDIT needs before_text, proposed_text and rationale");
                };
                let heads: Vec<String> = args
                    .get("base_heads")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                    .unwrap_or_default();
                if heads.is_empty() {
                    return Response::refused("bad_request", "an INLINE_EDIT needs base_heads");
                }
                let lineage = args.get("evidence").and_then(|e| e.get("lineage_ids")).and_then(Value::as_array);
                let bursts = args.get("evidence").and_then(|e| e.get("burst_ids")).and_then(Value::as_array);
                CardAction::InlineEdit {
                    before_text: before,
                    base_heads: heads,
                    proposed_text: proposed,
                    rationale,
                    thread_id: args.get("thread_id").and_then(Value::as_str).map(str::to_owned),
                    lineage_ids: lineage.map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default(),
                    burst_ids: bursts.map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default(),
                }
            }
            other => return Response::refused("bad_request", format!("action must be COMMENT or INLINE_EDIT, got {other:?}")),
        };
        // The runner's half of the gate: the session's profile answer and the session's mutes, carried into the tool.
        let recipe = args.get("recipe").and_then(Value::as_str).and_then(crate::core::recipes::Recipe::from_str);
        let mode = self.session.mode(&doc);
        let policy = CardPolicy {
            recipe,
            recipe_allowed: recipe.is_some_and(|r| crate::core::recipes::recipe_allowed(mode, r)),
            muted: self.session.muted(&doc),
            session_start_ms: self.session.start_ms,
        };
        let id = (self.mint)(if matches!(action, CardAction::Comment { .. }) { "m_" } else { "p_" });
        let idempotency_key = args.get("idempotency_key").and_then(Value::as_str).map(str::to_owned);
        // The writer job must outlive this call, so it owns its strings and borrows them for the duration of the tool.
        let agent = self.agent_pubkey;
        let (doc_id, node_id, card_id, key) = (doc.clone(), node.clone(), id.clone(), idempotency_key.clone());
        let result = (self.write)(Box::new(move |tx| {
            let req = NewCardRequest {
                doc_id: &doc_id,
                target_node_id: &node_id,
                id: &card_id,
                idempotency_key: key.as_deref(),
                policy,
                action,
            };
            tools::propose_margin_card(tx, &req, agent, now).map(|_| ())
        }));
        match result {
            Ok(WriteOutcome::Committed) => Response::ok(json!({ "written": true, "id": id })),
            Ok(WriteOutcome::Refused(r)) => Response { ok: None, error: Some(r) },
            Err(e) => Response::refused("store", e.to_string()),
        }
    }
}

/// The promise is checked before the writer is asked to do anything: a vault-only document never reaches the tool.
fn require_not_vault_only(open: &(dyn Fn() -> Result<Connection, StoreError> + Send + Sync), doc_id: &str) -> Result<(), Response> {
    match open() {
        Ok(conn) => match policy::vault_only(&conn, doc_id) {
            Ok(true) => Err(Response::refused("vault_only", "this document is vault-only: nothing in it leaves the app")),
            Ok(false) => Ok(()),
            Err(e) => Err(Response::refused("store", e.to_string())),
        },
        Err(e) => Err(Response::refused("store", e.to_string())),
    }
}

fn arg_str(args: &Value, key: &str) -> Result<String, Response> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| Response::refused("bad_request", format!("{key} is required")))
}

// ---------------------------------------------------------------------------------------------------------------------
// the socket: no decisions in it

/// Bind `socket`, publish `token` beside it at 0600, and answer lines until the process ends. One thread per connection;
/// a connection is a client that is already allowed to read the user's files.
pub fn serve(socket: &Path, token: &str, bridge: Arc<Bridge>) -> std::io::Result<()> {
    let _ = std::fs::remove_file(socket); // a stale socket from a crashed run is not a listener
    let listener = UnixListener::bind(socket)?;
    restrict(socket)?;
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let bridge = Arc::clone(&bridge);
        std::thread::spawn(move || {
            let _ = answer(stream, &bridge);
        });
    }
    Ok(())
}

fn answer(stream: UnixStream, bridge: &Bridge) -> std::io::Result<()> {
    let mut writer = stream.try_clone()?;
    let reader = BufReader::new(stream);
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        writeln!(writer, "{}", bridge.handle(&line))?;
        writer.flush()?;
    }
    Ok(())
}

fn restrict(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

/// Write the token the client must present, 0600, replacing whatever was there.
pub fn write_token(path: &PathBuf, token: &str) -> std::io::Result<()> {
    std::fs::write(path, token)?;
    restrict(path)
}

#[cfg(test)]
include!("bridge_tests.rs");
