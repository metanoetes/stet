//! `stet-mcp` — the fail-closed stdio MCP gatekeeper for Stet's 3-plane engine.
//!
//! This library is deliberately thin: it never links or opens SQLCipher, never reads a vault key,
//! and exposes no human-decision operations. It talks locally over `vault.sock` / `code.sock`
//! (or optionally over authenticated HTTPS / loopback HTTP to `stet serve /mcp` when `--remote`
//! is set, keeping Plane 3 `code_*` strictly local). Both `stet-mcp` and `stet mcp` invoke
//! [`run_mcp_stdio_with_options`].

#![recursion_limit = "256"]

mod schema;
mod transport;
mod validate;

use std::collections::BTreeSet;
use std::io::{self, BufRead, Write};

use serde_json::{json, Value};

pub use schema::{McpAdvertiseMode, McpRunOptions, McpSurface};

use schema::{
    tools_for_session, toolset_members, McpSessionState, LATEST_PROTOCOL, SERVER_INSTRUCTIONS,
    SERVER_NAME, SERVER_VERSION, SUPPORTED_PROTOCOLS, TOOLSET_NAMES,
};
use transport::{
    code_daemon_call, discover_project_slug_from_path, validate_remote_url, vault_call,
    vault_call_with_progress,
};
use validate::{
    validate_audit_epistemic_topology, validate_chronology_findings, validate_code_context,
    validate_code_search, validate_code_symbol, validate_code_sync, validate_cognitive,
    validate_friction, validate_get_nodes, validate_lineage, validate_list_memome_flags,
    validate_margin_card, validate_meme_web, validate_memome_strands, validate_propose_arrow,
    validate_propose_node, validate_query_timeline, validate_record_project_note, validate_search,
    validate_session_turns, validate_set_memome_flag, validate_subconscious_inbox,
    validate_subgraph, validate_superposition, validate_taste, validate_topic_brief, validate_walk,
    Validation,
};

fn protocol_version(requested: Option<&str>) -> String {
    requested
        .filter(|version| SUPPORTED_PROTOCOLS.contains(version))
        .unwrap_or(LATEST_PROTOCOL)
        .to_owned()
}

fn rpc_error(id: &Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message.into()}
    })
}

fn error_recovery_hint(code: &str, message: &str) -> Option<(&'static str, &'static str)> {
    match code {
        "slice_unavailable" => Some((
            "Use slice_id \"solo\", \"all\", or \"project:<slug>\" (lowercase [a-z0-9._-]).",
            "get_topic_brief",
        )),
        "stale_anchor" => Some((
            "The target document or block changed since your last read. Refresh current_anchor via replay_node_lineage and retry with the latest anchor_tx_id.",
            "replay_node_lineage",
        )),
        "over_budget" => Some((
            "Rate or open-proposal cap reached. Review existing proposals or wait before proposing again.",
            "get_subconscious_inbox",
        )),
        "peer_unavailable" => Some((
            "The requested peer_slice_id is not imported in this vault. Omit peer_slice_id or import a verified .stet.jsonl peer slice first.",
            "get_topic_brief",
        )),
        "not_found" => Some((
            "Target not found or hidden by fail-closed vault_only/pruned visibility. Verify readable IDs via search_field or query_timeline.",
            "search_field",
        )),
        "daemon_timeout" => Some((
            "The daemon request exceeded the socket read timeout. Retry with a narrower query, compact: true, or smaller limit (or increase STET_MCP_TIMEOUT_SECS).",
            "search_field",
        )),
        "vault_unavailable" => Some((
            "Ensure stet-vaultd is running or vault.db / vault.key paths are accessible.",
            "search_field",
        )),
        "authorship_forbidden" => Some((
            "Strict authorship boundary: bots may only propose arrows, nodes, or margin cards and never mutate human prose or canon directly.",
            "propose_node",
        )),
        "unknown_tool" if message.contains("code_") => Some((
            "Code intelligence tools require Plane 3 `--surface code` or `--surface all`.",
            "search_field",
        )),
        _ => None,
    }
}

fn tool_error(id: &Value, message: impl Into<String>, code: &str) -> Value {
    let message = message.into();
    let mut payload = json!({"code": code, "message": message});
    if let Some((hint, suggested_tool)) = error_recovery_hint(code, &message) {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("hint".into(), json!(hint));
            obj.insert("suggested_tool".into(), json!(suggested_tool));
        }
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "isError": true,
            "content": [{"type": "text", "text": payload.to_string()}]
        }
    })
}

fn ok_result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn tool_success(id: &Value, value: &Value) -> Value {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "null".into());
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "isError": false,
            "content": [{"type": "text", "text": text}],
            "structuredContent": value
        }
    })
}

fn invalid_params(id: &Value, message: impl Into<String>) -> Value {
    rpc_error(id, -32602, message)
}

fn handle_request_tools(
    opts: &McpRunOptions,
    session: &mut McpSessionState,
    id: &Value,
    args: &Value,
    notifications: &mut Vec<Value>,
) -> Value {
    let Some(obj) = args.as_object() else {
        return tool_error(id, "arguments must be an object", "invalid_params");
    };
    for key in obj.keys() {
        if key != "toolsets" && key != "tools" {
            return tool_error(id, format!("unknown argument: {key}"), "invalid_params");
        }
    }
    let already_advertised: BTreeSet<String> = tools_for_session(opts, session)
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let mut newly_unlocked = Vec::new();
    let mut unknown = Vec::new();
    let mut all_valid: BTreeSet<&str> = BTreeSet::new();
    if let Some(members) = toolset_members("all", opts.surface) {
        for m in members {
            all_valid.insert(m);
        }
    }

    if let Some(sets_val) = obj.get("toolsets") {
        let Some(sets) = sets_val.as_array() else {
            return tool_error(id, "toolsets must be an array", "invalid_params");
        };
        for item in sets {
            let Some(set_name) = item.as_str() else {
                return tool_error(id, "toolsets entries must be strings", "invalid_params");
            };
            let Some(members) = toolset_members(set_name, opts.surface) else {
                return tool_error(
                    id,
                    format!(
                        "unknown toolset `{set_name}` (expected writing|memome|graph|code|peer|all)"
                    ),
                    "invalid_params",
                );
            };
            for m in members {
                if !already_advertised.contains(m) && session.unlocked_tools.insert(m.to_owned()) {
                    newly_unlocked.push(m.to_owned());
                }
            }
        }
    }

    if let Some(tools_val) = obj.get("tools") {
        let Some(list) = tools_val.as_array() else {
            return tool_error(id, "tools must be an array", "invalid_params");
        };
        for item in list {
            let Some(tname) = item.as_str() else {
                return tool_error(id, "tools entries must be strings", "invalid_params");
            };
            if all_valid.contains(tname) {
                if !already_advertised.contains(tname)
                    && session.unlocked_tools.insert(tname.to_owned())
                {
                    newly_unlocked.push(tname.to_owned());
                }
            } else {
                unknown.push(tname.to_owned());
            }
        }
    }

    if !newly_unlocked.is_empty() {
        notifications.push(json!({
            "jsonrpc": "2.0",
            "method": "notifications/tools/list_changed"
        }));
    }

    let advertised: Vec<String> = tools_for_session(opts, session)
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    tool_success(
        id,
        &json!({
            "newly_unlocked": newly_unlocked,
            "unknown_tools": unknown,
            "available_toolsets": TOOLSET_NAMES,
            "advertised_tools": advertised,
        }),
    )
}

fn handle_call(
    opts: &McpRunOptions,
    session: &mut McpSessionState,
    id: &Value,
    params: &Value,
    notifications: &mut Vec<Value>,
) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return invalid_params(id, "tools/call needs a tool name");
    };
    let progress_token = params.get("_meta").and_then(|m| m.get("progressToken"));
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    if name == "request_tools" {
        return handle_request_tools(opts, session, id, &args, notifications);
    }

    let is_code_tool = matches!(
        name,
        "code_search" | "code_symbol" | "code_context" | "code_sync"
    );
    if is_code_tool && !opts.surface.includes_code() {
        return tool_error(id, format!("unknown tool: {name}"), "unknown_tool");
    }
    if !is_code_tool && !opts.surface.includes_thought() {
        return tool_error(id, format!("unknown tool: {name}"), "unknown_tool");
    }

    let validation: Validation = match name {
        "search_field" => validate_search(&args),
        "query_timeline" => validate_query_timeline(&args),
        "get_session_turns" => validate_session_turns(&args),
        "get_nodes" => validate_get_nodes(&args),
        "walk_arrows" => validate_walk(&args),
        "get_node_subgraph" => validate_subgraph(&args),
        "get_topic_brief" => validate_topic_brief(&args),
        "propose_arrow" => validate_propose_arrow(&args),
        "propose_node" => validate_propose_node(&args),
        "replay_node_lineage" => validate_lineage(&args),
        "get_recent_friction_events" => validate_friction(&args),
        "get_taste_profile" => validate_taste(&args),
        "get_cognitive_profile" => validate_cognitive(&args),
        "compute_superposition" => validate_superposition(&args),
        "propose_margin_card" => validate_margin_card(&args),
        "get_meme_web" => validate_meme_web(&args),
        "get_chronology_findings" => validate_chronology_findings(&args),
        "get_subconscious_inbox" => validate_subconscious_inbox(&args),
        "get_memome_strands" => validate_memome_strands(&args),
        "list_memome_flags" => validate_list_memome_flags(&args),
        "audit_epistemic_topology" => validate_audit_epistemic_topology(&args),
        "record_project_note" => validate_record_project_note(&args),
        "set_memome_flag" => validate_set_memome_flag(&args),
        "code_search" => validate_code_search(&args),
        "code_symbol" => validate_code_symbol(&args),
        "code_context" => validate_code_context(&args),
        "code_sync" => validate_code_sync(&args),
        _ => return tool_error(id, format!("unknown tool: {name}"), "unknown_tool"),
    };
    if let Err((code, message)) = validation {
        return tool_error(id, message, code);
    }

    // Plane 3 code tools route strictly to local `code.sock` (never touching vault.db).
    if matches!(name, "code_search" | "code_symbol" | "code_sync") {
        return match code_daemon_call(opts.code_socket.as_deref(), name, args) {
            Ok(value) => tool_success(id, &value),
            Err(message) => {
                let code = message.split(':').next().unwrap_or("internal").to_owned();
                tool_error(id, message, &code)
            }
        };
    }

    // Cross-plane `code_context`: orchestrates `code.sock` + `vault.sock` with zero shared DB/keys.
    if name == "code_context" {
        let symbol = args["symbol"].as_str().unwrap_or("").to_owned();
        let path_opt = args.get("path").and_then(Value::as_str);
        let code_summary = match code_daemon_call(
            opts.code_socket.as_deref(),
            "code_symbol",
            json!({
                "symbol": symbol,
                "view": "summary",
                "path": path_opt,
            }),
        ) {
            Ok(val) => val,
            Err(message) => {
                let code = message.split(':').next().unwrap_or("internal").to_owned();
                return tool_error(id, message, &code);
            }
        };
        let primary_file = code_summary["definitions"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|d| d["file_path"].as_str())
            .map(str::to_owned);
        let project = args
            .get("project")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .or_else(|| {
                let root = code_summary["worktree_root"].as_str().or(path_opt);
                discover_project_slug_from_path(root)
            });

        let decisions_payload = if opts.surface.includes_thought() {
            let mut dec_params = serde_json::Map::new();
            if let Some(ref p) = project {
                dec_params.insert("project".into(), Value::String(p.clone()));
            }
            if let Some(ref fp) = primary_file {
                dec_params.insert("file_path".into(), Value::String(fp.clone()));
            }
            dec_params.insert("symbol_name".into(), Value::String(symbol.clone()));
            match vault_call(
                opts,
                "project_decisions_for_code",
                Value::Object(dec_params),
            ) {
                Ok(val) => val,
                Err(_) => json!({
                    "live_decisions": [],
                    "superseded_decisions": [],
                    "open_tensions": [],
                    "vault_available": false,
                }),
            }
        } else {
            json!({
                "live_decisions": [],
                "superseded_decisions": [],
                "open_tensions": [],
                "vault_surface_disabled": true,
            })
        };

        return tool_success(
            id,
            &json!({
                "symbol": symbol,
                "project": project,
                "code": code_summary,
                "project_decisions": decisions_payload,
            }),
        );
    }

    let mut forwarded = args.clone();
    if name == "record_project_note" {
        if let Some(object) = forwarded.as_object_mut() {
            object.insert("as_human".into(), json!(false));
            object.insert("thought_field_visible".into(), json!(false));
        }
    }
    let daemon_method = match name {
        "list_memome_flags" => "list_memome_flags_mcp",
        "set_memome_flag" => "set_memome_flag_mcp",
        "get_nodes" => "get_readable_nodes_by_ids",
        other => other,
    };
    match vault_call_with_progress(
        opts,
        daemon_method,
        forwarded,
        progress_token,
        notifications,
    ) {
        Ok(value) => tool_success(id, &value),
        Err(message) => {
            let code = message.split(':').next().unwrap_or("internal").to_owned();
            tool_error(id, message, &code)
        }
    }
}

fn handle_message(
    opts: &McpRunOptions,
    session: &mut McpSessionState,
    message: &Value,
    notifications: &mut Vec<Value>,
) -> Option<Value> {
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str);
    let id = id?;
    let Some(method) = method else {
        return Some(rpc_error(&id, -32600, "request is missing method"));
    };
    match method {
        "initialize" => {
            let requested = message
                .get("params")
                .and_then(|params| params.get("protocolVersion"))
                .and_then(Value::as_str);
            let tools_cap = if opts.advertise == McpAdvertiseMode::Core {
                json!({"listChanged": true})
            } else {
                json!({})
            };
            Some(ok_result(
                &id,
                json!({
                    "protocolVersion": protocol_version(requested),
                    "capabilities": {"tools": tools_cap},
                    "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
                    "instructions": SERVER_INSTRUCTIONS
                }),
            ))
        }
        "ping" => Some(ok_result(&id, json!({}))),
        "tools/list" => Some(ok_result(
            &id,
            json!({"tools": tools_for_session(opts, session)}),
        )),
        "tools/call" => Some(handle_call(
            opts,
            session,
            &id,
            message.get("params").unwrap_or(&Value::Null),
            notifications,
        )),
        _ => Some(rpc_error(
            &id,
            -32601,
            format!("method not found: {method}"),
        )),
    }
}

/// Run the zero-key MCP stdio server loop with full [`McpRunOptions`] (including `--surface`,
/// `--advertise`, `--code-socket`, and split-engine `--remote`).
pub fn run_mcp_stdio_with_options(opts: McpRunOptions) -> i32 {
    if let Some(ref remote) = opts.remote_url {
        if let Err(err) = validate_remote_url(remote) {
            eprintln!("stet-mcp: {err}");
            return 2;
        }
    }
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut session = McpSessionState::default();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let mut notifications = Vec::new();
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(message) => handle_message(&opts, &mut session, &message, &mut notifications),
            Err(error) => Some(rpc_error(
                &Value::Null,
                -32700,
                format!("parse error: {error}"),
            )),
        };
        let mut write_failed = false;
        for note in notifications {
            if let Ok(mut text) = serde_json::to_string(&note) {
                text.push('\n');
                if out.write_all(text.as_bytes()).is_err() || out.flush().is_err() {
                    write_failed = true;
                    break;
                }
            }
        }
        if write_failed {
            break;
        }
        if let Some(response) = response {
            if let Ok(mut text) = serde_json::to_string(&response) {
                text.push('\n');
                if out.write_all(text.as_bytes()).is_err() || out.flush().is_err() {
                    break;
                }
            }
        }
    }
    0
}
