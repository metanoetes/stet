//! Shared v8 vault daemon RPC dispatcher, auto-key/path bootstrap, and Unix-socket server loop.
//!
//! Used by both standalone `stet-vaultd` and the unified `stet daemon` / `stet serve` binary so
//! every client surface (`@stet/dsh-plugin-stet`, `Stet.app`, `stet-mcp`, and `stet serve`) speaks
//! one exact JSON-RPC contract against one writer-owned SQLCipher connection.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::Error as SqliteError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::mcp_tools::{
    CognitiveProfileRequest, FrictionRequest, LineageRequest, McpToolError, NewMarginCardProposal,
    SuperpositionRequest,
};
use super::model::{
    ArrowRole, ArrowStatus, ArrowType, AuthorRole, NewArrow, NewLiveProjection, NewNode, NodeKind,
    ProjectionKind, Visibility,
};
use super::protocol::{
    diff_census_jsonl, genesis_census_catalog, AttestationStanding, CensusAnswerMode,
    CensusAnswerRequest, CensusPreference, CredoFormat, TraceCommitment,
};
use super::retrieval::{
    NodeSubgraph, SearchFieldRequest, SearchFieldResult, WalkArrowsRequest, WalkArrowsResult,
};
use super::{now_ms, SettleRequest, Vault};
use crate::store::{Key, StoreError};

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Structured JSON-RPC error returned by [`dispatch_value`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: &'static str,
    pub message: String,
}

impl RpcError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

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
        // A hidden (`vault_only`) node is reported identically to a missing one so agent surfaces
        // never confirm private node existence.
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

// ---- vault location & 0600 key bootstrap ----------------------------------------------------

/// Resolved filesystem and runtime coordinates for a local v8 vault.
#[derive(Clone, Debug)]
pub struct VaultRuntimeConfig {
    pub db_path: PathBuf,
    pub key_file: PathBuf,
    pub key_hex: String,
    pub socket_path: PathBuf,
    pub idle_timeout: Option<Duration>,
}

/// Resolve the default `vault.db` path when no CLI `--vault` override is given.
///
/// Precedence:
/// 1. `STET_VAULT_DB`
/// 2. `DSH_PROFILE_DIR` / `DSH_HOME` (`<profile>/stet/vault.db`)
/// 3. `STET_HOME` (`<STET_HOME>/vault.db`)
/// 4. Existing `~/.dsh/stet/vault.db` when `~/.stet/vault.db` does not exist yet
/// 5. `~/.stet/vault.db`
pub fn resolve_default_vault_db_path() -> PathBuf {
    if let Ok(value) = env::var("STET_VAULT_DB") {
        if !value.trim().is_empty() {
            return PathBuf::from(value.trim());
        }
    }
    if let Ok(profile) = env::var("DSH_PROFILE_DIR").or_else(|_| env::var("DSH_HOME")) {
        if !profile.trim().is_empty() {
            return PathBuf::from(profile.trim()).join("stet").join("vault.db");
        }
    }
    if let Ok(stet_home) = env::var("STET_HOME") {
        if !stet_home.trim().is_empty() {
            return PathBuf::from(stet_home.trim()).join("vault.db");
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| ".".into());
    let home_path = PathBuf::from(home);
    let standalone_db = home_path.join(".stet").join("vault.db");
    let dsh_db = home_path.join(".dsh").join("stet").join("vault.db");
    if !standalone_db.exists() && dsh_db.exists() {
        return dsh_db;
    }
    standalone_db
}

/// Read an existing 64-hex key from `key_file`, or atomically generate a new `0o600` 32-byte key
/// file if `create_if_missing` is `true`.
pub fn read_or_create_key_file(key_file: &Path, create_if_missing: bool) -> Result<String, String> {
    if let Some(parent) = key_file.parent() {
        if !parent.as_os_str().is_empty() && (create_if_missing || key_file.exists()) {
            fs::create_dir_all(parent).map_err(|err| {
                format!(
                    "cannot create vault key directory {}: {err}",
                    parent.display()
                )
            })?;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }

    match fs::read_to_string(key_file) {
        Ok(raw) => {
            let normalized = raw.trim().to_ascii_lowercase();
            Key::from_hex(&normalized)
                .map_err(|err| format!("invalid vault key in {}: {err}", key_file.display()))?;
            let _ = fs::set_permissions(key_file, fs::Permissions::from_mode(0o600));
            return Ok(normalized);
        }
        Err(err) if err.kind() == ErrorKind::NotFound && create_if_missing => {}
        Err(err) => {
            return Err(format!(
                "cannot read vault key file {}: {err}",
                key_file.display()
            ));
        }
    }

    let mut key_bytes = [0u8; 32];
    getrandom::fill(&mut key_bytes)
        .map_err(|err| format!("OS entropy unavailable for vault.key generation: {err}"))?;
    let hex_key = hex::encode(key_bytes);

    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(key_file)
    {
        Ok(mut file) => {
            file.write_all(format!("{hex_key}\n").as_bytes())
                .and_then(|_| file.flush())
                .map_err(|err| {
                    format!("cannot write vault key file {}: {err}", key_file.display())
                })?;
            let _ = fs::set_permissions(key_file, fs::Permissions::from_mode(0o600));
            Ok(hex_key)
        }
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            let raw = fs::read_to_string(key_file).map_err(|read_err| {
                format!(
                    "cannot read vault key file {}: {read_err}",
                    key_file.display()
                )
            })?;
            let normalized = raw.trim().to_ascii_lowercase();
            Key::from_hex(&normalized)
                .map_err(|kerr| format!("invalid vault key in {}: {kerr}", key_file.display()))?;
            Ok(normalized)
        }
        Err(err) => Err(format!(
            "cannot create vault key file {}: {err}",
            key_file.display()
        )),
    }
}

/// Resolve vault DB, key file, key hex, and IPC socket path, optionally creating `vault.key`
/// (`0o600`) on first use.
pub fn resolve_vault_runtime_config(
    vault_override: Option<&Path>,
    idle_timeout_override: Option<Duration>,
    create_key_if_missing: bool,
) -> Result<VaultRuntimeConfig, String> {
    let db_path = match vault_override {
        Some(p) if p.is_dir() => p.join("vault.db"),
        Some(p) => p.to_path_buf(),
        None => resolve_default_vault_db_path(),
    };

    let base_dir = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if create_key_if_missing {
        fs::create_dir_all(base_dir).map_err(|err| {
            format!(
                "cannot create vault directory {}: {err}",
                base_dir.display()
            )
        })?;
        let _ = fs::set_permissions(base_dir, fs::Permissions::from_mode(0o700));
    }

    let key_file = match vault_override {
        Some(_) => match env::var("STET_VAULT_KEY_FILE") {
            Ok(v) if !v.trim().is_empty() => PathBuf::from(v.trim()),
            _ => base_dir.join("vault.key"),
        },
        None => match env::var("STET_VAULT_KEY_FILE") {
            Ok(v) if !v.trim().is_empty() => PathBuf::from(v.trim()),
            _ => base_dir.join("vault.key"),
        },
    };

    let key_hex = match env::var("STET_VAULT_KEY_HEX") {
        Ok(value) if !value.trim().is_empty() => {
            let normalized = value.trim().to_ascii_lowercase();
            Key::from_hex(&normalized)
                .map_err(|err| format!("invalid STET_VAULT_KEY_HEX: {err}"))?;
            normalized
        }
        _ => read_or_create_key_file(&key_file, create_key_if_missing)?,
    };

    let socket_path = match env::var("STET_IPC_SOCKET") {
        Ok(v) if !v.trim().is_empty() => PathBuf::from(v.trim()),
        _ => base_dir.join("vault.sock"),
    };

    let idle_timeout = idle_timeout_override.or_else(|| {
        env::var("STET_IDLE_TIMEOUT_MS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|&ms| ms > 0)
            .map(Duration::from_millis)
    });

    Ok(VaultRuntimeConfig {
        db_path,
        key_file,
        key_hex,
        socket_path,
        idle_timeout,
    })
}

/// Open (or create) the v8 [`Vault`] for a resolved [`VaultRuntimeConfig`].
pub fn open_configured_vault(config: &VaultRuntimeConfig) -> Result<Vault, String> {
    let key =
        Key::from_hex(&config.key_hex).map_err(|error| format!("invalid vault key: {error}"))?;
    if let Some(parent) = config.db_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|err| {
                format!("cannot create vault directory {}: {err}", parent.display())
            })?;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let vault = Vault::open(&config.db_path, key)
        .map_err(|error| format!("cannot open vault {}: {error}", config.db_path.display()))?;
    let _ = vault.ensure_mcp_tables();
    Ok(vault)
}

// ---- RPC parameter DTOs ---------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateDocumentParams {
    #[serde(default)]
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpsertProjectionParams {
    doc_id: String,
    block_id: String,
    #[serde(default)]
    kind: Option<ProjectionKind>,
    content: String,
    #[serde(default)]
    head_hash: Option<String>,
}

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
struct SetUiStateParams {
    node_id: String,
    ui_state: String,
}

#[derive(Debug, Deserialize)]
struct AttestParams {
    #[serde(default)]
    target_id: Option<String>,
    #[serde(default)]
    arrow_id: Option<String>,
    #[serde(default)]
    node_id: Option<String>,
    #[serde(default)]
    standing: Option<AttestationStanding>,
    #[serde(default)]
    status: Option<AttestationStanding>,
    #[serde(default)]
    valid_until: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct PruneNodeParams {
    node_id: String,
    #[serde(default)]
    restore: bool,
}

#[derive(Debug, Default, Deserialize)]
struct ExportToggleParams {
    #[serde(default)]
    include_staged: bool,
}

#[derive(Debug, Deserialize)]
struct ImportJsonlParams {
    #[serde(default)]
    slice_id: String,
    #[serde(alias = "peer_jsonl")]
    jsonl: String,
}

#[derive(Debug, Default, Deserialize)]
struct RenderCredoParams {
    #[serde(default)]
    format: Option<CredoFormat>,
    #[serde(default)]
    include_staged: bool,
}

#[derive(Debug, Deserialize)]
struct DiffCensusParams {
    #[serde(alias = "jsonl")]
    peer_jsonl: String,
    #[serde(default)]
    include_staged: bool,
}

#[derive(Debug, Deserialize)]
struct CreateNodeParams {
    #[serde(default)]
    kind: Option<NodeKind>,
    #[serde(default, alias = "text")]
    content: String,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    relation_type: Option<String>,
    #[serde(default)]
    visibility: Option<Visibility>,
    #[serde(default)]
    trace: Option<TraceCommitment>,
}

#[derive(Debug, Deserialize)]
struct CreateArrowParams {
    source_id: String,
    target_id: String,
    role: ArrowRole,
    #[serde(rename = "type")]
    arrow_type: ArrowType,
    #[serde(default)]
    rationale: Option<String>,
    #[serde(default)]
    status: Option<ArrowStatus>,
}

#[derive(Debug, Deserialize)]
struct FlexibleCensusAnswerParams {
    #[serde(default)]
    prompt_id: Option<String>,
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    mode: Option<CensusAnswerMode>,
    #[serde(default)]
    target_id: Option<String>,
    #[serde(default)]
    target_option_id: Option<String>,
    #[serde(default)]
    option_id: Option<String>,
    #[serde(default)]
    option_index: Option<usize>,
    #[serde(default)]
    preference: Option<CensusPreference>,
    #[serde(default)]
    stance: Option<CensusPreference>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    visibility: Option<Visibility>,
    #[serde(default)]
    supersedes_node_id: Option<String>,
    #[serde(default)]
    trace: Option<TraceCommitment>,
}

fn content_head_hash(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

pub fn mint_ipc_id(prefix: &str) -> String {
    let n = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = Sha256::new();
    hasher.update(prefix.as_bytes());
    hasher.update(b"\0stet-v8-ipc\0");
    hasher.update(now_ms().to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(n.to_le_bytes());
    format!("{prefix}_{}", &hex::encode(hasher.finalize())[..24])
}

fn parse_params<T: for<'de> Deserialize<'de>>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|error| RpcError::new("invalid_params", format!("invalid params: {error}")))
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

fn to_json_val<T: Serialize>(value: T, label: &str) -> Result<Value, RpcError> {
    serde_json::to_value(value)
        .map_err(|error| RpcError::new("internal", format!("serialize {label}: {error}")))
}

fn resolve_flexible_census_request(
    raw: FlexibleCensusAnswerParams,
) -> Result<CensusAnswerRequest, RpcError> {
    let catalog = genesis_census_catalog();

    // Resolve prompt_id from explicit `prompt_id` (ID or "1".."30"), `index` (1..=30), or `slug`.
    let spec = if let Some(pid) = raw
        .prompt_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(found) = catalog.iter().find(|p| p.prompt_id == pid) {
            found
        } else if let Ok(idx) = pid.parse::<usize>() {
            catalog.iter().find(|p| p.index == idx).ok_or_else(|| {
                RpcError::new(
                    "invalid_params",
                    format!("prompt index {idx} out of 1..=30"),
                )
            })?
        } else {
            return Err(RpcError::new(
                "invalid_params",
                format!("unknown Genesis Census prompt_id `{pid}`"),
            ));
        }
    } else if let Some(idx) = raw.index {
        catalog.iter().find(|p| p.index == idx).ok_or_else(|| {
            RpcError::new(
                "invalid_params",
                format!("prompt index {idx} out of 1..=30"),
            )
        })?
    } else if let Some(slug) = raw.slug.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        // Fallback match on prefix `p01` / `1` if a desktop slug is sent.
        let digits: String = slug.chars().filter(|c| c.is_ascii_digit()).collect();
        let idx = digits
            .parse::<usize>()
            .ok()
            .and_then(|n| catalog.iter().find(|p| p.index == n))
            .ok_or_else(|| {
                RpcError::new("invalid_params", format!("unknown census slug `{slug}`"))
            })?;
        idx
    } else {
        return Err(RpcError::new("invalid_params", "prompt_id is required"));
    };

    let mode = raw.mode.unwrap_or(CensusAnswerMode::State);
    let raw_target = raw
        .target_id
        .or(raw.target_option_id)
        .or(raw.option_id)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let target_id = match raw_target {
        Some(t) => {
            if let Some(opt) = spec
                .options
                .iter()
                .find(|o| o.option_id == t || o.label.eq_ignore_ascii_case(&t))
            {
                Some(opt.option_id.clone())
            } else {
                Some(t)
            }
        }
        None => raw
            .option_index
            .and_then(|idx| spec.options.get(idx))
            .map(|o| o.option_id.clone()),
    };

    Ok(CensusAnswerRequest {
        prompt_id: spec.prompt_id.clone(),
        mode,
        target_id,
        preference: raw.preference.or(raw.stance),
        content: raw.content.or(raw.text),
        visibility: raw.visibility,
        supersedes_node_id: raw.supersedes_node_id,
        trace: raw.trace,
    })
}

/// Dispatch one JSON-RPC request against an open [`Vault`].
pub fn dispatch_value(vault: &Vault, method: &str, params: Value) -> Result<Value, RpcError> {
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
        "field_state" => {
            let root = vault.root_actor()?;
            Ok(json!({
                "author_pubkey": root.pubkey,
                "schema_version": vault.schema_version()?,
                "nodes": vault.list_nodes()?,
                "arrows": vault.list_arrows()?,
                "live_projections": vault.list_live_projections()?,
                "delegations": vault.list_delegations()?,
                "attestations": vault.list_attestations()?,
            }))
        }
        "search_field" => {
            let request: SearchFieldRequest = parse_params(params)?;
            let value: SearchFieldResult = vault.search_field(request)?;
            to_json_val(value, "search result")
        }
        "walk_arrows" => {
            let request: WalkArrowsRequest = parse_params(params)?;
            let value: WalkArrowsResult = vault.walk_arrows(request)?;
            to_json_val(value, "walk result")
        }
        "get_node_subgraph" => {
            let node_id = string_param(&params, "content_node_id")?;
            let value: Option<NodeSubgraph> = vault.get_node_subgraph(&node_id)?;
            match value {
                Some(value) => to_json_val(value, "subgraph"),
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
            let author = vault.ensure_derived_actor(AuthorRole::Bot, "stet-mcp")?;
            let now = now_ms();
            let id = mint_ipc_id("a");
            vault.insert_arrow(NewArrow {
                id: id.clone(),
                source_id,
                target_id,
                role,
                arrow_type,
                author_pubkey: author.pubkey,
                status: ArrowStatus::Proposed,
                rationale: Some(rationale),
                meta_json: None,
                valid_from: now,
                valid_until: None,
                created_at: now,
            })?;
            let arrow = vault
                .arrow(&id)?
                .ok_or_else(|| RpcError::new("internal", "inserted arrow vanished"))?;
            to_json_val(arrow, "arrow")
        }
        // ---- local UI composer path: document -> live draft -> settle -----------------------
        "create_document" => {
            let input: CreateDocumentParams = parse_params(params)?;
            let text = input.text.trim();
            if text.is_empty() {
                return Err(RpcError::new(
                    "invalid_params",
                    "text must be a non-empty string",
                ));
            }
            let root = vault.root_actor()?;
            let now = now_ms();
            let id = mint_ipc_id("n");
            vault.insert_node(NewNode {
                id: id.clone(),
                kind: NodeKind::Block,
                author_pubkey: root.pubkey,
                parent_id: None,
                span: None,
                content: text.to_owned(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(r#"{"ui_state":"canon"}"#.to_owned()),
                created_at: now,
            })?;
            let node = vault
                .node(&id)?
                .ok_or_else(|| RpcError::new("internal", "inserted node vanished"))?;
            to_json_val(node, "node")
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
                "kind": projection.kind,
                "content": projection.content,
                "head_hash": projection.head_hash,
                "updated_at": projection.updated_at,
            }))
        }
        "settle_live_projections" => {
            let request: SettleRequest = parse_params(params)?;
            let outcome = vault.settle_live_projections(request)?;
            to_json_val(outcome, "settle outcome")
        }
        "delete_live_projection" => {
            let input: DeleteProjectionParams = parse_params(params)?;
            let deleted = vault.delete_live_projection(&input.doc_id, &input.block_id)?;
            Ok(json!({ "doc_id": input.doc_id, "block_id": input.block_id, "deleted": deleted }))
        }
        // ---- Protocol v1 & Genesis Census v1 local human RPCs -------------------------------
        "set_node_visibility" | "set_visibility" => {
            let input: SetVisibilityParams = parse_params(params)?;
            let node = vault.set_node_visibility(&input.node_id, input.visibility)?;
            to_json_val(node, "node")
        }
        "set_ui_state" => {
            let input: SetUiStateParams = parse_params(params)?;
            let node = vault.set_ui_state(&input.node_id, &input.ui_state)?;
            to_json_val(node, "node")
        }
        "attest_standing" | "attest_arrow" => {
            let input: AttestParams = parse_params(params)?;
            let target_id = input
                .target_id
                .or(input.arrow_id)
                .or(input.node_id)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    RpcError::new("invalid_params", "target_id (or arrow_id) is required")
                })?;
            let standing = input.standing.or(input.status).ok_or_else(|| {
                RpcError::new(
                    "invalid_params",
                    "standing (`canon`, `pruned`, or `revoked`) is required",
                )
            })?;
            let record = vault.attest_standing(&target_id, standing, input.valid_until)?;
            to_json_val(record, "attestation")
        }
        "prune_node" => {
            let input: PruneNodeParams = parse_params(params)?;
            let standing = if input.restore {
                AttestationStanding::Canon
            } else {
                AttestationStanding::Pruned
            };
            let attestation = vault.attest_standing(&input.node_id, standing, None)?;
            let node = vault
                .node(&input.node_id)?
                .ok_or_else(|| RpcError::new("not_found", "node not found"))?;
            Ok(json!({
                "node": node,
                "attestation": attestation,
            }))
        }
        "seed_census" => {
            let state = vault.seed_genesis_census()?;
            to_json_val(state, "census state")
        }
        "census_state" => {
            let state = vault.census_state()?;
            to_json_val(state, "census state")
        }
        "answer_census" | "census_respond" => {
            let raw: FlexibleCensusAnswerParams = parse_params(params)?;
            let req = resolve_flexible_census_request(raw)?;
            let outcome = vault.answer_census(req)?;
            to_json_val(outcome, "census answer outcome")
        }
        "export_jsonl" => {
            let input: ExportToggleParams = parse_params(params)?;
            let bundle = vault.export_jsonl(input.include_staged)?;
            to_json_val(bundle, "export bundle")
        }
        "import_peer_jsonl" | "import_jsonl" => {
            let input: ImportJsonlParams = parse_params(params)?;
            let report = vault.import_peer_jsonl(&input.slice_id, &input.jsonl)?;
            to_json_val(report, "import report")
        }
        "render_credo" => {
            let input: RenderCredoParams = parse_params(params)?;
            let format = input.format.unwrap_or(CredoFormat::Markdown);
            let credo = vault.render_living_credo(format, input.include_staged)?;
            to_json_val(credo, "living credo")
        }
        "diff_census" | "credo_diff" => {
            let input: DiffCensusParams = parse_params(params)?;
            let local_jsonl = vault.export_jsonl(input.include_staged)?.jsonl;
            let report = diff_census_jsonl(&local_jsonl, &input.peer_jsonl)?;
            to_json_val(report, "census diff")
        }
        "export_nostr" => {
            let input: ExportToggleParams = parse_params(params)?;
            let events = vault.export_nostr_events(input.include_staged)?;
            to_json_val(events, "nostr events")
        }
        "create_node" => {
            let input: CreateNodeParams = parse_params(params)?;
            let text = input.content.trim();
            if text.is_empty() {
                return Err(RpcError::new(
                    "invalid_params",
                    "content must be a non-empty string",
                ));
            }
            let root = vault.root_actor()?;
            let now = now_ms();
            let id = mint_ipc_id("n");
            let mut meta_obj = json!({"ui_state": "canon"});
            if let Some(tc) = input.trace {
                let normalized = tc.normalized()?;
                meta_obj.as_object_mut().unwrap().insert(
                    "trace".to_owned(),
                    serde_json::to_value(normalized)
                        .map_err(|e| RpcError::new("internal", e.to_string()))?,
                );
            }
            vault.insert_node(NewNode {
                id: id.clone(),
                kind: input.kind.unwrap_or(NodeKind::Block),
                author_pubkey: root.pubkey.clone(),
                parent_id: input.parent_id.clone(),
                span: None,
                content: text.to_owned(),
                visibility: input.visibility.unwrap_or(Visibility::Staged),
                publish_after: None,
                heads: vec![],
                meta_json: Some(meta_obj.to_string()),
                created_at: now,
            })?;
            if let (Some(parent_id), Some(rel)) = (&input.parent_id, input.relation_type.as_deref())
            {
                if let Some(arrow_type) = ArrowType::parse(rel) {
                    if let Some(role) = arrow_type.role() {
                        let arrow_id = mint_ipc_id("a");
                        let _ = vault.insert_arrow(NewArrow {
                            id: arrow_id,
                            source_id: id.clone(),
                            target_id: parent_id.clone(),
                            role,
                            arrow_type,
                            author_pubkey: root.pubkey,
                            status: ArrowStatus::Canon,
                            rationale: None,
                            meta_json: None,
                            valid_from: now,
                            valid_until: None,
                            created_at: now,
                        });
                    }
                }
            }
            let node = vault
                .node(&id)?
                .ok_or_else(|| RpcError::new("internal", "inserted node vanished"))?;
            to_json_val(node, "node")
        }
        "create_arrow" => {
            let input: CreateArrowParams = parse_params(params)?;
            let root = vault.root_actor()?;
            let now = now_ms();
            let id = mint_ipc_id("a");
            vault.insert_arrow(NewArrow {
                id: id.clone(),
                source_id: input.source_id,
                target_id: input.target_id,
                role: input.role,
                arrow_type: input.arrow_type,
                author_pubkey: root.pubkey,
                status: input.status.unwrap_or(ArrowStatus::Canon),
                rationale: input.rationale,
                meta_json: None,
                valid_from: now,
                valid_until: None,
                created_at: now,
            })?;
            let arrow = vault
                .arrow(&id)?
                .ok_or_else(|| RpcError::new("internal", "inserted arrow vanished"))?;
            to_json_val(arrow, "arrow")
        }
        // ---- §10.2 MCP tools (v7 archives + proposal-only margin cards) ---------------------
        "replay_node_lineage" => {
            let request: LineageRequest = parse_params(params)?;
            let value = vault.replay_node_lineage(request)?;
            to_json_val(value, "lineage")
        }
        "get_recent_friction_events" => {
            let request: FrictionRequest = parse_params(params)?;
            let value = vault.get_recent_friction_events(request)?;
            to_json_val(value, "friction events")
        }
        "get_taste_profile" => {
            if params.as_object().is_none_or(|map| !map.is_empty()) {
                return Err(RpcError::new(
                    "invalid_params",
                    "get_taste_profile takes no arguments",
                ));
            }
            let value = vault.get_taste_profile()?;
            to_json_val(value, "taste profile")
        }
        "get_cognitive_profile" => {
            let request: CognitiveProfileRequest = parse_params(params)?;
            let value = vault.get_cognitive_profile(request)?;
            to_json_val(value, "cognitive profile")
        }
        "compute_superposition" => {
            let request: SuperpositionRequest = parse_params(params)?;
            let value = vault.compute_superposition(request)?;
            to_json_val(value, "superposition")
        }
        "propose_margin_card" => {
            let input: NewMarginCardProposal = parse_params(params)?;
            let outcome = vault.propose_margin_card(input)?;
            to_json_val(outcome, "margin card")
        }
        _ => Err(RpcError::new(
            "unknown_method",
            format!("unknown method `{method}`"),
        )),
    }
}

struct ActivityTracker {
    epoch: Instant,
    active_clients: AtomicUsize,
    last_activity_ms: AtomicU64,
    shutdown: AtomicBool,
}

impl ActivityTracker {
    fn new() -> Self {
        Self {
            epoch: Instant::now(),
            active_clients: AtomicUsize::new(0),
            last_activity_ms: AtomicU64::new(0),
            shutdown: AtomicBool::new(false),
        }
    }

    fn touch(&self) {
        let elapsed = self.epoch.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.last_activity_ms.store(elapsed, Ordering::Relaxed);
    }

    fn idle_elapsed(&self) -> Duration {
        let last = self.last_activity_ms.load(Ordering::Relaxed);
        let now = self.epoch.elapsed().as_millis().min(u64::MAX as u128) as u64;
        Duration::from_millis(now.saturating_sub(last))
    }
}

fn handle_client(mut stream: UnixStream, vault: Arc<Mutex<Vault>>, tracker: Arc<ActivityTracker>) {
    tracker.active_clients.fetch_add(1, Ordering::SeqCst);
    tracker.touch();

    let result = (|| {
        let reader_stream = stream.try_clone().ok()?;
        let reader = BufReader::new(reader_stream);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            tracker.touch();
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
                        Ok(vault) => match dispatch_value(&vault, method, params) {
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
            tracker.touch();
            if let Ok(text) = serde_json::to_string(&response) {
                if stream.write_all(text.as_bytes()).is_err()
                    || stream.write_all(b"\n").is_err()
                    || stream.flush().is_err()
                {
                    break;
                }
            }
        }
        Some(())
    })();
    let _ = result;

    tracker.touch();
    tracker.active_clients.fetch_sub(1, Ordering::SeqCst);
}

/// Run the Unix-socket daemon loop for a resolved [`VaultRuntimeConfig`].
///
/// Returns exit code `0` on clean idle shutdown, `1` on vault/bind error, `2` on config error, or
/// `3` when another daemon is already serving the socket.
pub fn run_daemon(config: VaultRuntimeConfig) -> i32 {
    let key = match Key::from_hex(&config.key_hex) {
        Ok(key) => key,
        Err(error) => {
            eprintln!("stet-vaultd: invalid vault key: {error}");
            return 2;
        }
    };
    if let Some(parent) = config.socket_path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(error) = fs::create_dir_all(parent) {
                eprintln!("stet-vaultd: cannot create socket directory: {error}");
                return 2;
            }
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    if let Some(parent) = config.db_path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(error) = fs::create_dir_all(parent) {
                eprintln!("stet-vaultd: cannot create vault directory: {error}");
                return 2;
            }
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }

    // Refuse to steal a live socket; remove only a stale socket file.
    if config.socket_path.exists() {
        match UnixStream::connect(&config.socket_path) {
            Ok(_) => {
                eprintln!(
                    "stet-vaultd: another daemon is already serving {}",
                    config.socket_path.display()
                );
                return 3;
            }
            Err(_) => {
                let _ = fs::remove_file(&config.socket_path);
            }
        }
    }

    let vault = match Vault::open(&config.db_path, key) {
        Ok(vault) => vault,
        Err(error) => {
            eprintln!("stet-vaultd: cannot open vault: {error}");
            return 1;
        }
    };
    if let Err(error) = vault.ensure_mcp_tables() {
        eprintln!("stet-vaultd: margin card table deferred: {error}");
    }

    let listener = match UnixListener::bind(&config.socket_path) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!(
                "stet-vaultd: cannot bind {}: {error}",
                config.socket_path.display()
            );
            return 1;
        }
    };
    let _ = fs::set_permissions(&config.socket_path, fs::Permissions::from_mode(0o600));
    eprintln!("stet-vaultd listening on {}", config.socket_path.display());

    let vault = Arc::new(Mutex::new(vault));
    let tracker = Arc::new(ActivityTracker::new());
    tracker.touch();

    if let Some(timeout) = config.idle_timeout {
        let watchdog_tracker = Arc::clone(&tracker);
        let wake_socket = config.socket_path.clone();
        let poll_interval = (timeout / 4)
            .max(Duration::from_millis(20))
            .min(Duration::from_millis(500));
        thread::spawn(move || loop {
            thread::sleep(poll_interval);
            if watchdog_tracker.shutdown.load(Ordering::SeqCst) {
                break;
            }
            if watchdog_tracker.active_clients.load(Ordering::SeqCst) == 0
                && watchdog_tracker.idle_elapsed() >= timeout
            {
                watchdog_tracker.shutdown.store(true, Ordering::SeqCst);
                let _ = UnixStream::connect(&wake_socket);
                break;
            }
        });
    }

    for incoming in listener.incoming() {
        if tracker.shutdown.load(Ordering::SeqCst) {
            break;
        }
        match incoming {
            Ok(stream) => {
                if tracker.shutdown.load(Ordering::SeqCst) {
                    break;
                }
                let vault = Arc::clone(&vault);
                let tracker = Arc::clone(&tracker);
                thread::spawn(move || handle_client(stream, vault, tracker));
            }
            Err(error) => eprintln!("stet-vaultd: accept failed: {error}"),
        }
    }

    let _ = fs::remove_file(&config.socket_path);
    0
}

/// Entrypoint shared by `stet-vaultd` and `stet daemon`: parses optional `--vault <path>` and
/// `--idle-timeout-ms <u64>`, auto-bootstraps `vault.key` (`0o600`) if absent, and runs the
/// Unix-socket server loop.
pub fn run_from_env_and_args() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    run_with_cli_args(&args, None)
}

/// Parse daemon CLI flags (`--idle-timeout-ms <u64>`, `--vault <path>`) with an optional global
/// vault override and launch [`run_daemon`].
pub fn run_with_cli_args(args: &[String], global_vault_override: Option<&Path>) -> i32 {
    let mut vault_override: Option<PathBuf> = global_vault_override.map(Path::to_path_buf);
    let mut idle_timeout: Option<Duration> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--idle-timeout-ms" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("stet-vaultd: --idle-timeout-ms requires an integer value");
                    return 2;
                };
                match val.parse::<u64>() {
                    Ok(0) => idle_timeout = None,
                    Ok(ms) => idle_timeout = Some(Duration::from_millis(ms)),
                    Err(_) => {
                        eprintln!("stet-vaultd: invalid --idle-timeout-ms `{val}`");
                        return 2;
                    }
                }
                i += 2;
            }
            "--vault" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("stet-vaultd: --vault requires a path");
                    return 2;
                };
                vault_override = Some(PathBuf::from(val));
                i += 2;
            }
            "--help" | "-h" => {
                println!(
                    "Usage: stet-vaultd [--vault <path>] [--idle-timeout-ms <ms>]\n\n\
                     Environment:\n  \
                     STET_VAULT_DB          Path to SQLCipher vault.db\n  \
                     STET_VAULT_KEY_FILE    Path to 0600 64-hex vault.key\n  \
                     STET_VAULT_KEY_HEX     Direct 64-hex key (daemon child env only)\n  \
                     STET_IPC_SOCKET        Owner-only Unix domain socket path\n  \
                     STET_IDLE_TIMEOUT_MS   Optional idle auto-shutdown timeout"
                );
                return 0;
            }
            other => {
                eprintln!("stet-vaultd: unknown argument `{other}`");
                return 2;
            }
        }
    }

    match resolve_vault_runtime_config(vault_override.as_deref(), idle_timeout, true) {
        Ok(config) => run_daemon(config),
        Err(error) => {
            eprintln!("stet-vaultd: {error}");
            2
        }
    }
}
