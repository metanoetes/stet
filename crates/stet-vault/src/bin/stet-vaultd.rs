//! `stet-vaultd` — the one local v8 vault daemon.
//!
//! It owns the single SQLCipher connection and exposes a newline-delimited JSON RPC socket to the
//! DSH Host plugin and the thin `stet-mcp` stdio process. The socket is owner-only inside an
//! owner-only directory. No HTTP, TCP, key material or vault path is ever sent over the socket.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use rusqlite::Error as SqliteError;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use stet_vault::store::{Key, StoreError};
use stet_vault::v8::retrieval::{
    NodeSubgraph, SearchFieldRequest, SearchFieldResult, WalkArrowsRequest, WalkArrowsResult,
};
use stet_vault::v8::{
    now_ms, ArrowRole, ArrowType, AttestArrowRequest, CognitiveProfileRequest, CreateArrowRequest,
    CreateDocumentRequest, FrictionRequest, ImportDshTurnRequest, ImportJsonlRequest,
    LineageRequest, McpToolError, NewLiveProjection, NewMarginCardProposal, ProjectionKind,
    ProposeArrowRequest, ResolveMarginCardRequest, SaveEssayDraftRequest, SettleEditionRequest,
    SettleRequest, SuperpositionRequest, Vault, Visibility,
};

// ---- local UI write surface (plugin Host allowlist only; never an MCP tool) ---------------
//
// Every params struct is `deny_unknown_fields`, so the daemon accepts exactly the closed objects
// the v8 Field route documents and nothing else.

/// `upsert_live_projection`: one mutable scratchpad block under an existing node.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpsertProjectionParams {
    /// Document (node) id; must be a node.
    doc_id: String,
    /// Block id within the document.
    block_id: String,
    /// Block kind; defaults to `paragraph`.
    #[serde(default)]
    kind: Option<ProjectionKind>,
    /// Current draft text.
    content: String,
    /// Optional head digest.
    #[serde(default)]
    head_hash: Option<String>,
}

/// `delete_live_projection`: discard one draft without minting anything.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteProjectionParams {
    doc_id: String,
    block_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetVisibilityParams {
    node_id: String,
    visibility: Visibility,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateLocalMetaParams {
    node_id: String,
    patch: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VoteArrowParams {
    arrow_id: String,
    delta: i64,
}

fn content_head_hash(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

#[derive(Debug, Clone, serde::Serialize)]
struct RpcError {
    code: &'static str,
    message: String,
}

impl RpcError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// The §10.2 tool refusals that are not plain store errors, each with its own RPC code.
impl From<McpToolError> for RpcError {
    fn from(error: McpToolError) -> Self {
        match error {
            McpToolError::StaleAnchor { .. } => Self::new("stale_anchor", error.to_string()),
            McpToolError::PeerUnavailable(_) => Self::new("peer_unavailable", error.to_string()),
            McpToolError::SliceUnavailable => Self::new("slice_unavailable", error.to_string()),
            McpToolError::OverBudget { .. } => Self::new("over_budget", error.to_string()),
            McpToolError::Store(inner) => Self::from(inner),
        }
    }
}

impl From<StoreError> for RpcError {
    fn from(error: StoreError) -> Self {
        // A hidden (`vault_only`) node is reported exactly like a missing one: the store's own
        // message would confirm the node exists and is private.
        if let StoreError::VaultOnly(id) = &error {
            return Self::new("not_found", format!("post not found: {id}"));
        }
        let code = match &error {
            StoreError::InvalidInput(_)
            | StoreError::KeyLength
            | StoreError::InvalidKeyHex
            | StoreError::InvalidPulse(_) => "invalid_params",
            StoreError::VaultOnly(_)
            | StoreError::PostNotFound(_)
            | StoreError::EdgeNotFound(_)
            | StoreError::ActorNotFound(_)
            | StoreError::ChangeNotFound(_) => "not_found",
            StoreError::EdgeConflict(_) => "edge_conflict",
            StoreError::BotEdgeStatusForbidden { .. }
            | StoreError::BotCannotChangeEdgeStatus
            | StoreError::ReparentRequiresHuman
            | StoreError::VisibilityRequiresHuman
            | StoreError::BotCannotAuthorChange
            | StoreError::BotSnapshotRequiresBot
            | StoreError::BotSnapshotAuthorMismatch(_) => "authorship_forbidden",
            StoreError::WrongKey | StoreError::NotSqlcipher => "vault_unavailable",
            StoreError::QueueClosed | StoreError::WriterPanicked => "vault_unavailable",
            _ => "internal",
        };
        Self::new(code, error.to_string())
    }
}

impl From<rusqlite::Error> for RpcError {
    fn from(error: rusqlite::Error) -> Self {
        match error {
            SqliteError::SqliteFailure(_, _) => Self::new("invalid_params", error.to_string()),
            other => Self::new("internal", other.to_string()),
        }
    }
}

fn resolve_vault_config() -> Result<(PathBuf, String, PathBuf), String> {
    let db = match env::var("STET_VAULT_DB") {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value),
        _ => {
            let base = env::var("DSH_PROFILE_DIR")
                .or_else(|_| env::var("DSH_HOME"))
                .unwrap_or_else(|_| {
                    format!("{}/.dsh", env::var("HOME").unwrap_or_else(|_| ".".into()))
                });
            PathBuf::from(base).join("stet").join("vault.db")
        }
    };
    let key_hex = match env::var("STET_VAULT_KEY_HEX") {
        Ok(value) if !value.trim().is_empty() => value.trim().to_lowercase(),
        _ => {
            let key_path = env::var("STET_VAULT_KEY_FILE")
                .map(PathBuf::from)
                .unwrap_or_else(|_| {
                    db.parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join("vault.key")
                });
            let raw = fs::read_to_string(&key_path).map_err(|error| {
                format!("cannot read vault key file {}: {error}", key_path.display())
            })?;
            raw.trim().to_lowercase()
        }
    };
    let socket = env::var("STET_IPC_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            db.parent()
                .unwrap_or_else(|| Path::new("."))
                .join("vault.sock")
        });
    Ok((db, key_hex, socket))
}

fn parse_params<T: for<'de> Deserialize<'de>>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|error| RpcError::new("invalid_params", format!("invalid params: {error}")))
}

fn to_rpc_json<T: serde::Serialize>(value: T, label: &str) -> Result<Value, RpcError> {
    serde_json::to_value(value)
        .map_err(|error| RpcError::new("internal", format!("serialize {label}: {error}")))
}

fn string_param(params: &Value, key: &str) -> Result<String, RpcError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            RpcError::new(
                "invalid_params",
                format!("{key} must be a non-empty string"),
            )
        })
}

fn dispatch(vault: &Vault, method: &str, params: Value) -> Result<Value, RpcError> {
    match method {
        "ping" => Ok(json!({"pong": true})),
        "health" => {
            let root = vault.root_actor()?;
            Ok(json!({
                "schema_version": vault.schema_version()?,
                "vec_version": vault.vec_version()?,
                "root_pubkey": root.pubkey,
            }))
        }
        // Local human UI projection. This daemon method is on the plugin-Host allowlist only; it
        // is intentionally not part of the stet-mcp tool whitelist, because the local UI may see
        // its own vault_only rows while an agent surface may not.
        "field_state" => {
            let root = vault.root_actor()?;
            Ok(json!({
                "author_pubkey": root.pubkey,
                "schema_version": vault.schema_version()?,
                "nodes": vault.list_nodes()?,
                "arrows": vault.list_arrows()?,
                "live_projections": vault.list_live_projections()?,
                "margin_cards": vault.list_margin_cards()?,
                "delegations": vault.list_delegations()?,
                "attestations": vault.list_attestations()?,
            }))
        }
        "search_field" => {
            let request: SearchFieldRequest = parse_params(params)?;
            let value: SearchFieldResult = vault.search_field(request)?;
            to_rpc_json(value, "search result")
        }
        "walk_arrows" => {
            let request: WalkArrowsRequest = parse_params(params)?;
            let value: WalkArrowsResult = vault.walk_arrows(request)?;
            to_rpc_json(value, "walk result")
        }
        "get_node_subgraph" => {
            let node_id = string_param(&params, "content_node_id")?;
            let value: Option<NodeSubgraph> = vault.get_node_subgraph(&node_id)?;
            match value {
                Some(value) => to_rpc_json(value, "subgraph"),
                None => Err(RpcError::new("not_found", "node not found")),
            }
        }
        "propose_arrow" => {
            let source_id = string_param(&params, "source_id")?;
            let target_id = string_param(&params, "target_id")?;
            let role_text = string_param(&params, "role")?;
            let type_text = string_param(&params, "type")?;
            let rationale = string_param(&params, "rationale")?;
            let role = ArrowRole::parse(&role_text).ok_or_else(|| {
                RpcError::new(
                    "invalid_params",
                    format!("unknown arrow role `{role_text}`"),
                )
            })?;
            let arrow_type = ArrowType::parse(&type_text).ok_or_else(|| {
                RpcError::new(
                    "invalid_params",
                    format!("unknown arrow type `{type_text}`"),
                )
            })?;
            let arrow = vault.propose_arrow(ProposeArrowRequest {
                source_id,
                target_id,
                role,
                arrow_type,
                rationale,
            })?;
            to_rpc_json(arrow, "arrow")
        }
        // ---- local UI write path & protocol operations (Host allowlist only) ------------------
        "create_document" => {
            let request: CreateDocumentRequest = parse_params(params)?;
            let node = vault.create_document(request)?;
            to_rpc_json(node, "node")
        }
        "save_essay_draft" => {
            let request: SaveEssayDraftRequest = parse_params(params)?;
            let outcome = vault.save_essay_draft(request)?;
            to_rpc_json(outcome, "essay draft")
        }
        "ingest_v8_pulse" => {
            let outcome = vault.ingest_v8_pulse(params)?;
            to_rpc_json(outcome, "pulse outcome")
        }
        "settle_edition" => {
            let request: SettleEditionRequest = parse_params(params)?;
            let outcome = vault.settle_edition(request)?;
            to_rpc_json(outcome, "settle edition")
        }
        "set_visibility" => {
            let input: SetVisibilityParams = parse_params(params)?;
            let node = vault.set_visibility(&input.node_id, input.visibility)?;
            to_rpc_json(node, "node")
        }
        "update_local_meta" => {
            let input: UpdateLocalMetaParams = parse_params(params)?;
            let node = vault.update_local_meta(&input.node_id, input.patch)?;
            to_rpc_json(node, "node")
        }
        "create_arrow" => {
            let request: CreateArrowRequest = parse_params(params)?;
            let arrow = vault.create_arrow(request)?;
            to_rpc_json(arrow, "arrow")
        }
        "attest_arrow" => {
            let request: AttestArrowRequest = parse_params(params)?;
            let outcome = vault.attest_arrow(request)?;
            to_rpc_json(outcome, "attestation outcome")
        }
        "vote_arrow" => {
            let input: VoteArrowParams = parse_params(params)?;
            let arrow = vault.vote_arrow(&input.arrow_id, input.delta)?;
            to_rpc_json(arrow, "arrow")
        }
        "resolve_margin_card" => {
            let request: ResolveMarginCardRequest = parse_params(params)?;
            let outcome = vault.resolve_margin_card(request)?;
            to_rpc_json(outcome, "margin card resolution")
        }
        "import_dsh_turn" => {
            let request: ImportDshTurnRequest = parse_params(params)?;
            let outcome = vault.import_dsh_turn(request)?;
            to_rpc_json(outcome, "DSH turn import")
        }
        "export_jsonl" => {
            if !params.is_null() && params.as_object().is_none_or(|map| !map.is_empty()) {
                return Err(RpcError::new(
                    "invalid_params",
                    "export_jsonl takes no arguments",
                ));
            }
            let outcome = vault.export_jsonl()?;
            to_rpc_json(outcome, "jsonl export")
        }
        "import_jsonl" => {
            let request: ImportJsonlRequest = parse_params(params)?;
            let outcome = vault.import_jsonl(request)?;
            to_rpc_json(outcome, "jsonl import")
        }
        "upsert_live_projection" => {
            let input: UpsertProjectionParams = parse_params(params)?;
            let head_hash = match input.head_hash.as_deref().map(str::trim) {
                Some(head) if !head.is_empty() => head.to_ascii_lowercase(),
                _ => content_head_hash(&input.content),
            };
            let projection = NewLiveProjection {
                doc_id: input.doc_id,
                block_id: input.block_id,
                kind: input.kind.unwrap_or(ProjectionKind::Paragraph),
                content: input.content,
                head_hash,
                updated_at: now_ms(),
            };
            vault.upsert_live_projection(projection.clone())?;
            Ok(json!({
                "doc_id": projection.doc_id,
                "block_id": projection.block_id,
                "ordinal": 0,
                "kind": projection.kind,
                "content": projection.content,
                "head_hash": projection.head_hash,
                "updated_at": projection.updated_at,
            }))
        }
        "settle_live_projections" => {
            let request: SettleRequest = parse_params(params)?;
            let outcome = vault.settle_live_projections(request)?;
            to_rpc_json(outcome, "settle outcome")
        }
        "delete_live_projection" => {
            let input: DeleteProjectionParams = parse_params(params)?;
            let deleted = vault.delete_live_projection(&input.doc_id, &input.block_id)?;
            Ok(json!({ "doc_id": input.doc_id, "block_id": input.block_id, "deleted": deleted }))
        }
        // ---- §10.2 surface: v7 auxiliary archives (read-only) + proposal-only margin cards ----
        "replay_node_lineage" => {
            let request: LineageRequest = parse_params(params)?;
            let value = vault.replay_node_lineage(request)?;
            to_rpc_json(value, "lineage")
        }
        "get_recent_friction_events" => {
            let request: FrictionRequest = parse_params(params)?;
            let value = vault.get_recent_friction_events(request)?;
            to_rpc_json(value, "friction events")
        }
        "get_taste_profile" => {
            if params.as_object().is_none_or(|map| !map.is_empty()) {
                return Err(RpcError::new(
                    "invalid_params",
                    "get_taste_profile takes no arguments",
                ));
            }
            let value = vault.get_taste_profile()?;
            to_rpc_json(value, "taste profile")
        }
        "get_cognitive_profile" => {
            let request: CognitiveProfileRequest = parse_params(params)?;
            let value = vault.get_cognitive_profile(request)?;
            to_rpc_json(value, "cognitive profile")
        }
        "compute_superposition" => {
            let request: SuperpositionRequest = parse_params(params)?;
            let value = vault.compute_superposition(request)?;
            to_rpc_json(value, "superposition")
        }
        "propose_margin_card" => {
            let input: NewMarginCardProposal = parse_params(params)?;
            let outcome = vault.propose_margin_card(input)?;
            to_rpc_json(outcome, "margin card")
        }
        _ => Err(RpcError::new(
            "unknown_method",
            format!("unknown method `{method}`"),
        )),
    }
}

fn handle_client(mut stream: UnixStream, vault: Arc<Mutex<Vault>>) {
    let reader_stream = match stream.try_clone() {
        Ok(stream) => stream,
        Err(_) => return,
    };
    let reader = BufReader::new(reader_stream);
    for line in reader.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Object(request)) => {
                let id = request.get("id").cloned().unwrap_or(Value::Null);
                let method = request
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
                match vault.lock() {
                    Ok(vault) => match dispatch(&vault, method, params) {
                        Ok(value) => json!({"id": id, "ok": true, "value": value}),
                        Err(error) => json!({"id": id, "ok": false, "error": error}),
                    },
                    Err(_) => json!({
                        "id": id, "ok": false,
                        "error": {"code": "vault_unavailable", "message": "vault lock poisoned"}
                    }),
                }
            }
            _ => json!({
                "id": Value::Null, "ok": false,
                "error": {"code": "invalid_request", "message": "request must be a JSON object"}
            }),
        };
        if let Ok(text) = serde_json::to_string(&response) {
            if stream.write_all(text.as_bytes()).is_err()
                || stream.write_all(b"\n").is_err()
                || stream.flush().is_err()
            {
                break;
            }
        }
    }
}

fn main() {
    let (db, key_hex, socket) = match resolve_vault_config() {
        Ok(values) => values,
        Err(error) => {
            eprintln!("stet-vaultd: {error}");
            std::process::exit(2);
        }
    };
    let key = match Key::from_hex(&key_hex) {
        Ok(key) => key,
        Err(error) => {
            eprintln!("stet-vaultd: invalid vault key: {error}");
            std::process::exit(2);
        }
    };
    if let Some(parent) = socket.parent() {
        if let Err(error) = fs::create_dir_all(parent) {
            eprintln!("stet-vaultd: cannot create socket directory: {error}");
            std::process::exit(2);
        }
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    // Refuse to steal a live socket; remove only a stale socket file.
    if socket.exists() {
        match UnixStream::connect(&socket) {
            Ok(_) => {
                eprintln!(
                    "stet-vaultd: another daemon is already serving {}",
                    socket.display()
                );
                std::process::exit(3);
            }
            Err(_) => {
                let _ = fs::remove_file(&socket);
            }
        }
    }
    let vault = match Vault::open(&db, key) {
        Ok(vault) => vault,
        Err(error) => {
            eprintln!("stet-vaultd: cannot open vault: {error}");
            std::process::exit(1);
        }
    };
    // The §10.2 margin card ledger is created lazily by the proposal path; creating it here
    // keeps the first proposal a pure INSERT. Failure is not fatal: the lazy path retries.
    if let Err(error) = vault.ensure_mcp_tables() {
        eprintln!("stet-vaultd: margin card table deferred: {error}");
    }
    let vault = Arc::new(Mutex::new(vault));
    let listener = match UnixListener::bind(&socket) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("stet-vaultd: cannot bind {}: {error}", socket.display());
            std::process::exit(1);
        }
    };
    let _ = fs::set_permissions(&socket, fs::Permissions::from_mode(0o600));
    eprintln!("stet-vaultd listening on {}", socket.display());
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let vault = Arc::clone(&vault);
                thread::spawn(move || handle_client(stream, vault));
            }
            Err(error) => eprintln!("stet-vaultd: accept failed: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stet_vault::v8::RootEntropy;

    #[test]
    fn rpc_dispatch_covers_full_v8_protocol_and_edition_surface() {
        let vault = Vault::open_in_memory_with_entropy(
            Key::from_bytes([0x44; 32]),
            RootEntropy::from_bytes([0x21; 32]),
        )
        .unwrap();

        assert_eq!(dispatch(&vault, "ping", json!({})).unwrap()["pong"], true);
        let health = dispatch(&vault, "health", json!({})).unwrap();
        assert_eq!(health["schema_version"], 8);

        // create_document + update_local_meta
        let doc = dispatch(
            &vault,
            "create_document",
            json!({
                "text": "RPC Essay Root",
                "kind": "block",
                "visibility": "staged",
                "local_meta": {"essay": true, "title": "RPC Essay"}
            }),
        )
        .unwrap();
        let doc_id = doc["id"].as_str().unwrap().to_owned();
        assert_eq!(doc_id.len(), 64);

        let patched = dispatch(
            &vault,
            "update_local_meta",
            json!({"node_id": doc_id, "patch": {"pinned": true}}),
        )
        .unwrap();
        let local_meta: Value =
            serde_json::from_str(patched["local_meta_json"].as_str().unwrap()).unwrap();
        assert_eq!(local_meta["pinned"], true);
        assert_eq!(local_meta["title"], "RPC Essay");

        // save_essay_draft
        let draft = dispatch(
            &vault,
            "save_essay_draft",
            json!({
                "doc_id": doc_id,
                "blocks": [
                    {"block_id": "b1", "ordinal": 0, "kind": "paragraph", "content": "Paragraph 1"},
                    {"block_id": "b2", "ordinal": 1, "kind": "paragraph", "content": "Paragraph 2"}
                ]
            }),
        )
        .unwrap();
        assert_eq!(draft["blocks"].as_array().unwrap().len(), 2);

        // ingest_v8_pulse + settle_edition
        let pulse = dispatch(
            &vault,
            "ingest_v8_pulse",
            json!({
                "session_id": "rpc_sess",
                "doc_id": doc_id,
                "batch_seq": 1,
                "events": [
                    {"seq": 1, "node_id": "b1", "hw_ts_us": 50_000, "kind": "keydown", "payload": {"key": "P", "code": "KeyP", "typing_key": true}},
                    {"seq": 2, "node_id": "b1", "hw_ts_us": 110_000, "kind": "keyup", "payload": {"key": "P", "code": "KeyP", "typing_key": true}}
                ]
            }),
        )
        .unwrap();
        assert_eq!(pulse["trace_summary"]["schema"], "stet.trace.v1");

        let ed1 = dispatch(&vault, "settle_edition", json!({"doc_id": doc_id})).unwrap();
        assert_eq!(ed1["edition"], 1);
        assert_eq!(ed1["minted_blocks"].as_array().unwrap().len(), 2);

        // propose_margin_card -> resolve_margin_card (modify)
        let lineage = dispatch(
            &vault,
            "replay_node_lineage",
            json!({"doc_id": doc_id, "block_id": "b2"}),
        )
        .unwrap();
        let anchor = lineage["current_anchor"]["value"].as_i64().unwrap();
        let card_out = dispatch(
            &vault,
            "propose_margin_card",
            json!({
                "node_id": doc_id,
                "target_block_id": "b2",
                "anchor_tx_id": anchor,
                "action": "INLINE_EDIT",
                "rationale": "tighten",
                "body": "AI Paragraph 2"
            }),
        )
        .unwrap();
        let card_id = card_out["card"]["card_id"].as_str().unwrap().to_owned();
        let resolved = dispatch(
            &vault,
            "resolve_margin_card",
            json!({
                "card_id": card_id,
                "decision": "modify",
                "modified_text": "Human Modified Paragraph 2"
            }),
        )
        .unwrap();
        assert!(resolved["dpo_pair_id"].is_string());
        assert_eq!(
            resolved["projection"]["content"],
            "Human Modified Paragraph 2"
        );

        // create_arrow, propose_arrow, attest_arrow, vote_arrow
        let b1_node = ed1["minted_blocks"][0]["node_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let b2_node = ed1["minted_blocks"][1]["node_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let proposed = dispatch(
            &vault,
            "propose_arrow",
            json!({
                "source_id": b2_node,
                "target_id": b1_node,
                "role": "associative",
                "type": "supports",
                "rationale": "b2 supports b1"
            }),
        )
        .unwrap();
        let prop_id = proposed["id"].as_str().unwrap().to_owned();
        assert_eq!(prop_id.len(), 64);
        let attested = dispatch(
            &vault,
            "attest_arrow",
            json!({"arrow_id": prop_id, "standing": "canon"}),
        )
        .unwrap();
        assert_eq!(attested["arrow"]["status"], "canon");
        let voted = dispatch(
            &vault,
            "vote_arrow",
            json!({"arrow_id": prop_id, "delta": 1}),
        )
        .unwrap();
        assert_eq!(voted["votes"], 1);

        // import_dsh_turn
        let dsh = dispatch(
            &vault,
            "import_dsh_turn",
            json!({
                "session_id": "s_rpc",
                "turn": 0,
                "prompt_text": "Hello",
                "response_text": "World",
                "started_at_ms": 5_000,
                "ended_at_ms": 5_500,
                "outcome": "completed",
                "model": "deepseek-v3"
            }),
        )
        .unwrap();
        assert_eq!(dsh["already_imported"], false);

        // set_visibility(public) -> export_jsonl -> import_jsonl -> field_state
        dispatch(
            &vault,
            "set_visibility",
            json!({"node_id": doc_id, "visibility": "public"}),
        )
        .unwrap();
        let exported = dispatch(&vault, "export_jsonl", json!({})).unwrap();
        assert!(exported["public_node_count"].as_u64().unwrap() >= 3);
        let imported = dispatch(
            &vault,
            "import_jsonl",
            json!({"jsonl": exported["jsonl"].as_str().unwrap()}),
        )
        .unwrap();
        assert_eq!(imported["trust"], "untrusted_peer");
        assert_eq!(imported["verified_count"], exported["record_count"]);
        assert!(imported["invalid_lines"].as_array().unwrap().is_empty());

        let state = dispatch(&vault, "field_state", json!({})).unwrap();
        assert!(state["margin_cards"].is_array());
        assert!(state["delegations"].is_array());
        assert!(state["attestations"].is_array());
        assert_eq!(state["margin_cards"].as_array().unwrap().len(), 1);
        assert!(!state["delegations"].as_array().unwrap().is_empty());
        assert!(!state["attestations"].as_array().unwrap().is_empty());
    }
}
