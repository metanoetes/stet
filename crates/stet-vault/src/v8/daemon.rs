//! Shared v8 vault daemon RPC dispatcher, auto-key/path bootstrap, and Unix-socket server loop.
//!
//! Used by standalone `stet-vaultd`, unified `stet daemon`, and `stet serve` so every client
//! surface (`@stet/dsh-plugin-stet`, `Stet.app`, `stet-mcp`, and `stet serve`) speaks one exact
//! JSON-RPC contract against one writer-owned SQLCipher connection.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::Error as SqliteError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::active::{AddTasteRuleRequest, ReanalyzeTasteRequest, SetTasteRuleActiveRequest};
use super::autowire::{CompileOntologyRequest, ProposeNodeRequest};
use super::brief::TopicBriefRequest;
use super::census::{
    diff_census_jsonl, find_census_prompt, CensusAnswerMode, CensusAnswerRequest, CensusPreference,
    CredoFormat,
};
use super::crawler::{CrawlRequest, MemomeStrandsRequest};
use super::credo_prompts::{ChronologyFindingsRequest, MemeWebQueryRequest};
use super::densify::DensifyGraphRequest;
use super::doctor::DoctorRequest;
use super::embedding::EmbedderConfig;
use super::mcp_tools::{
    CognitiveProfileRequest, FrictionRequest, LineageRequest, MarginCardAction, McpToolError,
    NewMarginCardProposal, ProfileScope, ResolveMarginCardRequest, SuperpositionRequest,
};
use super::memome::{
    ClearMemomeFlagRequest, EmitCrawlerFindingRequest, ListMemomeFlagsRequest,
    ListSubconsciousInboxRequest, ResolveInboxItemRequest, SetMemomeFlagRequest,
};
use super::model::{
    ArrowRole, ArrowType, AttestationStanding, NewLiveProjection, NodeKind, ProjectionKind,
    Visibility,
};
use super::posture::SetModelPosturePolicyRequest;
use super::privacy::{
    parse_keychain_sentinel, read_key_from_macos_keychain, BackupVaultRequest,
    SetOffTheRecordRequest, ShredScratchpadRequest,
};
use super::project::{
    ProjectCodeDecisionsRequest, RecordProjectNoteRequest, RenderProjectMarkdownRequest,
    SetProjectThoughtFieldVisibilityRequest,
};
use super::prompt_essay::{
    EngagedEssayRef, ImportDshTurnEngagement, ImportedToolEvent, MintQuoteSpanRequest,
    StagePromptTraceRequest,
};
use super::protocol::{
    AttestArrowRequest, BurstGraphRequest, CiteExternalSourceRequest, CreateArrowRequest,
    CreateDocumentRequest, CreateTraceGlossRequest, EnsureMemeRequest, ImportDshTurnRequest,
    LoadEssayAutomergeRequest, ProposeArrowRequest, SaveEssayDraftRequest, SettleEditionRequest,
};
use super::retrieval::{
    CompactSearchFieldResult, ListUnembeddedNodesRequest, NodeSubgraph, SearchFieldExtendedRequest,
    SearchFieldResult, TimelineQueryRequest, TimelineQueryResult, UpsertEmbeddingRequest,
    WalkArrowsRequest, WalkArrowsResult,
};
use super::routing::SetModelRoutingRequest;
use super::sensor_trace::StageSensorBurstRequest;
use super::settle_gate::PreviewSettleRequest;
use super::sleep::AlignMemesRequest;
use super::stances::{
    CanonizeStanceRequest, CompileStancesRequest, ListProposedStancesRequest, PruneStanceRequest,
    ReclassifyStanceRequest,
};
use super::themes::CompileThemesRequest;
use super::trace::TraceCommitment;
use super::{
    now_ms, DeleteArrowRequest, SessionTurnsRequest, SettleRequest, UpdateArrowRequest, Vault,
};
use crate::lineage::ActiveProfile;
use crate::store::{Key, StoreError};

/// Structured JSON-RPC error returned by [`dispatch_value`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: &'static str,
    pub message: String,
}

fn take_slice_options(
    params: &mut Value,
    take_slice_id: bool,
) -> Result<(Option<String>, bool), RpcError> {
    let Some(map) = params.as_object_mut() else {
        return Ok((None, false));
    };
    let slice_id = if take_slice_id {
        match map.remove("slice_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s),
            Some(_) => return Err(RpcError::new("invalid_params", "slice_id must be a string")),
        }
    } else {
        None
    };
    let include_human_prompts = match map.remove("include_human_prompts") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => b,
        Some(_) => {
            return Err(RpcError::new(
                "invalid_params",
                "include_human_prompts must be a boolean",
            ))
        }
    };
    Ok((slice_id, include_human_prompts))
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

// ---- Vault location & 0600 key bootstrap --------------------------------------------------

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
    let dsh_web_db = home_path
        .join(".dsh")
        .join("profiles")
        .join("web")
        .join("stet")
        .join("vault.db");
    let dsh_db = home_path.join(".dsh").join("stet").join("vault.db");
    if !standalone_db.exists() {
        if dsh_web_db.exists() {
            return dsh_web_db;
        }
        if dsh_db.exists() {
            return dsh_db;
        }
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
            if let Some((service, account)) = parse_keychain_sentinel(&raw) {
                return read_key_from_macos_keychain(&service, &account);
            }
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

    let key_file = match env::var("STET_VAULT_KEY_FILE") {
        Ok(v) if !v.trim().is_empty() => PathBuf::from(v.trim()),
        _ => base_dir.join("vault.key"),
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
    let key = Key::from_hex(&config.key_hex).map_err(|err| format!("invalid vault key: {err}"))?;
    if let Some(parent) = config.db_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|err| {
                format!("cannot create vault directory {}: {err}", parent.display())
            })?;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let vault =
        Vault::open(&config.db_path, key).map_err(|err| format!("cannot open vault: {err}"))?;
    let _ = vault.ensure_mcp_tables();
    Ok(vault)
}

// ---- RPC Parameter DTOs -------------------------------------------------------------------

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
struct UpdateLocalMetaParams {
    node_id: String,
    patch: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetUiStateParams {
    node_id: String,
    ui_state: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VoteArrowParams {
    arrow_id: String,
    delta: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlexibleAttestParams {
    #[serde(default)]
    arrow_id: Option<String>,
    #[serde(default)]
    target_id: Option<String>,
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
#[serde(deny_unknown_fields)]
struct PruneNodeParams {
    node_id: String,
    #[serde(default)]
    restore: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportToggleParams {
    #[serde(default)]
    include_staged: bool,
    #[serde(default)]
    include_obfuscated_ghosts: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportJsonlParams {
    jsonl: String,
    #[serde(default)]
    slice_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RenderCredoParams {
    #[serde(default)]
    format: Option<CredoFormat>,
    #[serde(default)]
    include_staged: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiffCensusParams {
    #[serde(alias = "jsonl")]
    peer_jsonl: String,
    #[serde(default)]
    include_staged: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateNodeParams {
    content: String,
    #[serde(default)]
    kind: Option<NodeKind>,
    #[serde(default)]
    visibility: Option<Visibility>,
    #[serde(default)]
    meta: Option<Value>,
    #[serde(default)]
    local_meta: Option<Value>,
    #[serde(default)]
    trace: Option<TraceCommitment>,
}

#[derive(Debug, Default, Deserialize)]
struct FlexibleCensusAnswerParams {
    #[serde(default)]
    prompt_id: Option<String>,
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    code: Option<String>,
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

fn parse_params<T: for<'de> Deserialize<'de>>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|error| RpcError::new("invalid_params", format!("invalid params: {error}")))
}

fn to_rpc_json<T: Serialize>(value: T, label: &str) -> Result<Value, RpcError> {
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

fn resolve_flexible_census_request(
    raw: FlexibleCensusAnswerParams,
) -> Result<CensusAnswerRequest, RpcError> {
    let selector = raw
        .prompt_id
        .or(raw.code)
        .or_else(|| raw.index.map(|i| i.to_string()))
        .or(raw.slug)
        .ok_or_else(|| RpcError::new("invalid_params", "prompt_id is required"))?;

    let spec = find_census_prompt(&selector).ok_or_else(|| {
        RpcError::new(
            "invalid_params",
            format!("unknown Genesis Census prompt `{selector}`"),
        )
    })?;

    let mode = raw.mode.unwrap_or(CensusAnswerMode::State);
    let raw_target = raw
        .target_id
        .or(raw.target_option_id)
        .or(raw.option_id)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let target_id = match raw_target {
        Some(t) => Some(t),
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

fn optional_model_param(params: &Value) -> Result<Option<String>, RpcError> {
    match params.get("model") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let norm = super::posture::normalize_model_id(s)?;
            Ok(Some(norm))
        }
        Some(_) => Err(RpcError::new(
            "invalid_params",
            "params.model must be a string",
        )),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RpcGetReadableNodesParams {
    ids: Vec<String>,
    #[serde(default)]
    include_arrows: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RpcCognitiveProfileParams {
    scope: ProfileScope,
    #[serde(default)]
    pubkey: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RpcMarginCardParams {
    node_id: String,
    target_block_id: String,
    anchor_tx_id: i64,
    action: MarginCardAction,
    rationale: String,
    body: String,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RpcImportDshTurnParams {
    pub session_id: String,
    pub turn: i64,
    pub prompt_text: String,
    pub response_text: String,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub outcome: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub prompt_event_seqs: Vec<i64>,
    #[serde(default)]
    pub response_event_seqs: Vec<i64>,
    #[serde(default)]
    pub prompt_message_ids: Vec<String>,
    #[serde(default)]
    pub response_message_ids: Vec<String>,
    #[serde(default)]
    pub extractor_version: Option<String>,
    #[serde(default)]
    pub engaged_refs: Vec<EngagedEssayRef>,
    #[serde(default)]
    pub tool_events: Vec<ImportedToolEvent>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RpcCreateTraceGlossParams {
    pub doc_id: String,
    #[serde(default)]
    pub block_id: Option<String>,
    #[serde(default)]
    pub burst_id: Option<i64>,
    #[serde(default)]
    pub burst_node_id: Option<String>,
    pub gloss_kind: String,
    pub summary: String,
    #[serde(default)]
    pub catalyzed_by_turn_id: Option<String>,
}

fn parse_active_phase_reply(params: &Value) -> Result<Result<String, String>, RpcError> {
    let raw_reply = match params.get("raw_reply") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(RpcError::new(
                "invalid_params",
                "params.raw_reply must be a string",
            ))
        }
    };
    let transport_error = match params.get("transport_error") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(RpcError::new(
                "invalid_params",
                "params.transport_error must be a string",
            ))
        }
    };
    match (raw_reply, transport_error) {
        (Some(reply), None) => Ok(Ok(reply)),
        (None, Some(err)) => Ok(Err(err)),
        _ => Err(RpcError::new(
            "invalid_params",
            "exactly one of params.raw_reply or params.transport_error is required",
        )),
    }
}

fn doc_or_post_id_param(params: &Value) -> Result<String, RpcError> {
    params
        .get("doc_id")
        .or_else(|| params.get("post_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            RpcError::new(
                "invalid_params",
                "doc_id (or post_id) must be a non-empty string",
            )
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
                "version": env!("CARGO_PKG_VERSION"),
                "git_sha": env!("STET_BUILD_GIT_SHA"),
                "pid": std::process::id(),
            }))
        }
        "field_state" => {
            let root = vault.root_actor()?;
            let scope = params
                .get("scope")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if scope == Some("palette") {
                let active_doc_id = params
                    .get("active_doc_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let margin_cards = vault.list_margin_cards()?;
                let card_node_ids: Vec<String> =
                    margin_cards.iter().map(|c| c.node_id.clone()).collect();
                let (nodes, arrows) = vault.list_palette_graph(active_doc_id, &card_node_ids)?;
                Ok(json!({
                    "author_pubkey": root.pubkey,
                    "schema_version": vault.schema_version()?,
                    "active_profile": vault.active_profile().as_str(),
                    "scoped": "palette",
                    "nodes": nodes,
                    "arrows": arrows,
                    "live_projections": vault.list_live_projections()?,
                    "margin_cards": margin_cards,
                    "delegations": vault.list_delegations()?,
                    "attestations": [],
                    "dpo_pairs": vault.list_dpo_pairs()?,
                    "model_posture": vault.get_model_posture_policies()?,
                    "model_routing": vault.get_model_routing()?,
                }))
            } else if scope == Some("console") {
                let include_dsh_turns = params
                    .get("include_dsh_turns")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let include_bursts = params
                    .get("include_bursts")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let node_limit = params
                    .get("node_limit")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(400);
                let arrow_limit = params
                    .get("arrow_limit")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(600);
                let (nodes, arrows, counts) = vault.list_console_graph(
                    include_dsh_turns,
                    include_bursts,
                    node_limit,
                    arrow_limit,
                )?;
                Ok(json!({
                    "author_pubkey": root.pubkey,
                    "schema_version": vault.schema_version()?,
                    "active_profile": vault.active_profile().as_str(),
                    "scoped": "console",
                    "counts": counts,
                    "nodes": nodes,
                    "arrows": arrows,
                    "live_projections": vault.list_live_projections()?,
                    "margin_cards": vault.list_margin_cards()?,
                    "delegations": vault.list_delegations()?,
                    "attestations": [],
                    "dpo_pairs": vault.list_dpo_pairs()?,
                    "model_posture": vault.get_model_posture_policies()?,
                    "model_routing": vault.get_model_routing()?,
                }))
            } else {
                Ok(json!({
                    "author_pubkey": root.pubkey,
                    "schema_version": vault.schema_version()?,
                    "active_profile": vault.active_profile().as_str(),
                    "nodes": vault.list_nodes()?,
                    "arrows": vault.list_arrows()?,
                    "live_projections": vault.list_live_projections()?,
                    "margin_cards": vault.list_margin_cards()?,
                    "delegations": vault.list_delegations()?,
                    "attestations": vault.list_attestations()?,
                    "dpo_pairs": vault.list_dpo_pairs()?,
                    "model_posture": vault.get_model_posture_policies()?,
                    "model_routing": vault.get_model_routing()?,
                }))
            }
        }
        "list_top_memes" => {
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(60);
            let memes = vault.list_top_memes(limit)?;
            Ok(json!({ "memes": memes }))
        }
        "get_nodes_by_ids" => {
            let ids: Vec<String> = params
                .get("ids")
                .and_then(Value::as_array)
                .ok_or_else(|| RpcError::new("invalid_params", "params.ids must be an array"))?
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            let include_children = params
                .get("include_children")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let include_arrows = params
                .get("include_arrows")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let include_live_projections = params
                .get("include_live_projections")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Ok(vault.get_nodes_by_ids(
                &ids,
                include_children,
                include_arrows,
                include_live_projections,
            )?)
        }
        "get_readable_nodes_by_ids" | "get_nodes" => {
            let request: RpcGetReadableNodesParams = parse_params(params)?;
            Ok(vault
                .get_readable_nodes_by_ids(&request.ids, request.include_arrows.unwrap_or(false))?)
        }
        "list_compositions_summary" => {
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(64);
            let compositions = vault.list_compositions_summary(limit)?;
            Ok(json!({ "compositions": compositions }))
        }
        "get_session_turns" => {
            let request: SessionTurnsRequest = parse_params(params)?;
            Ok(vault.get_session_turns_filtered(request)?)
        }
        "get_model_routing" | "getModelRouting" => {
            let routing = vault.get_model_routing()?;
            to_rpc_json(routing, "model routing")
        }
        "set_model_routing" | "setModelRouting" => {
            let request: SetModelRoutingRequest = parse_params(params)?;
            let routing = vault.set_model_routing(request)?;
            to_rpc_json(routing, "model routing")
        }
        "get_model_posture_policies" | "getModelPosturePolicies" => {
            let overview = vault.get_model_posture_policies()?;
            to_rpc_json(overview, "model posture policies")
        }
        "set_model_posture_policy" | "setModelPosturePolicy" => {
            let request: SetModelPosturePolicyRequest = parse_params(params)?;
            let policy = vault.set_model_posture_policy(request)?;
            to_rpc_json(policy, "effective model posture policy")
        }
        "delete_model_posture_policy" | "deleteModelPosturePolicy" => {
            let model = string_param(&params, "model")?;
            let deleted = vault.delete_model_posture_policy(&model)?;
            Ok(json!({"model": model, "deleted": deleted}))
        }
        "active_profile" | "activeProfile" => {
            Ok(json!({"active_profile": vault.active_profile().as_str()}))
        }
        "set_active_profile" | "setActiveProfile" => {
            let name = string_param(&params, "profile")?;
            let profile = ActiveProfile::parse(&name).ok_or_else(|| {
                RpcError::new(
                    "invalid_params",
                    "params.profile must be summoned, drafting, or revising",
                )
            })?;
            let updated = vault.set_active_profile(profile);
            Ok(json!({"active_profile": updated.as_str()}))
        }
        "active_prepare" | "activePrepare" => {
            let doc_id = doc_or_post_id_param(&params)?;
            let burst_id = params
                .get("burst_id")
                .and_then(Value::as_i64)
                .ok_or_else(|| RpcError::new("invalid_params", "burst_id must be an integer"))?;
            let model = optional_model_param(&params)?;
            Ok(vault.active_prepare_for_model(&doc_id, burst_id, model.as_deref())?)
        }
        "active_prepare_manual" | "active_summon" | "activeSummon" => {
            let doc_id = doc_or_post_id_param(&params)?;
            let block_id = params
                .get("block_id")
                .or_else(|| params.get("node_id"))
                .and_then(Value::as_str);
            let burst_id = params.get("burst_id").and_then(Value::as_i64);
            let model = optional_model_param(&params)?;
            Ok(vault.active_prepare_manual_for_model(
                &doc_id,
                block_id,
                burst_id,
                model.as_deref(),
            )?)
        }
        "active_advance_gate" | "activeAdvanceGate" => {
            let token = string_param(&params, "claim_token")?;
            let doc_id = doc_or_post_id_param(&params)?;
            let reply = parse_active_phase_reply(&params)?;
            let reply_ref = reply.as_ref().map(String::as_str).map_err(String::as_str);
            Ok(vault.active_advance_gate(&token, &doc_id, reply_ref)?)
        }
        "active_commit_draft" | "activeCommitDraft" => {
            let token = string_param(&params, "claim_token")?;
            let doc_id = doc_or_post_id_param(&params)?;
            let reply = parse_active_phase_reply(&params)?;
            let reply_ref = reply.as_ref().map(String::as_str).map_err(String::as_str);
            let model = optional_model_param(&params)?;
            Ok(
                vault.active_commit_draft_for_model(
                    &token,
                    &doc_id,
                    reply_ref,
                    model.as_deref(),
                )?,
            )
        }
        "active_abort" | "activeAbort" => {
            let token = string_param(&params, "claim_token")?;
            let doc_id = doc_or_post_id_param(&params)?;
            Ok(vault.active_abort(&token, &doc_id)?)
        }
        "reanalyze_taste" | "reanalyzeTaste" => {
            let request: ReanalyzeTasteRequest = if params.is_null() {
                ReanalyzeTasteRequest::default()
            } else {
                parse_params(params)?
            };
            let outcome = vault.reanalyze_taste(request)?;
            to_rpc_json(outcome, "taste reanalysis")
        }
        "add_taste_rule" | "addTasteRule" => {
            let request: AddTasteRuleRequest = parse_params(params)?;
            let rule = vault.add_taste_rule(request)?;
            to_rpc_json(rule, "taste rule")
        }
        "set_taste_rule_active" | "setTasteRuleActive" => {
            let request: SetTasteRuleActiveRequest = parse_params(params)?;
            let updated = vault.set_taste_rule_active(&request.rule_id, request.active)?;
            Ok(json!({"rule_id": request.rule_id, "active": request.active, "updated": updated}))
        }
        "promote_motifs" => {
            let motif_ids = vault.promote_motifs()?;
            Ok(json!({"motif_ids": motif_ids}))
        }
        "promote_due_staged_nodes" => {
            let as_of = params.get("as_of_ms").and_then(Value::as_i64);
            let promoted = vault.promote_due_staged_nodes(as_of)?;
            Ok(json!({"promoted": promoted}))
        }
        "burst_graph" => {
            let request: BurstGraphRequest = if params.is_null() {
                BurstGraphRequest::default()
            } else {
                parse_params(params)?
            };
            let outcome = vault.burst_graph(request)?;
            to_rpc_json(outcome, "burst graph")
        }
        "search_field" => {
            let mut p = params;
            let (slice_id, include_human_prompts) = take_slice_options(&mut p, true)?;
            let request: SearchFieldExtendedRequest = parse_params(p)?;
            let compact = request.compact.unwrap_or(false);
            let since = request.since;
            let value: SearchFieldResult =
                vault.search_field_in_slice(request, slice_id.as_deref(), include_human_prompts)?;
            if compact {
                let projected = CompactSearchFieldResult::from_result(value, since);
                to_rpc_json(projected, "compact search result")
            } else {
                to_rpc_json(value, "search result")
            }
        }
        "query_timeline" => {
            let mut p = params;
            let (slice_id, include_human_prompts) = take_slice_options(&mut p, true)?;
            let request: TimelineQueryRequest = parse_params(p)?;
            let value: TimelineQueryResult = vault.query_timeline_in_slice(
                request,
                slice_id.as_deref(),
                include_human_prompts,
            )?;
            to_rpc_json(value, "timeline query result")
        }
        "upsert_embedding" => {
            let request: UpsertEmbeddingRequest = parse_params(params)?;
            match request
                .model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
            {
                Some(model) => {
                    let _ = vault.upsert_semantic_embedding(
                        &request.node_id,
                        &request.embedding,
                        model,
                    )?;
                }
                None => {
                    let _ = vault.upsert_embedding(&request.node_id, &request.embedding)?;
                }
            }
            Ok(json!({ "ok": true, "node_id": request.node_id }))
        }
        "list_unembedded_nodes" => {
            let request: ListUnembeddedNodesRequest = parse_params(params)?;
            let outcome = vault.list_unembedded_nodes(request)?;
            to_rpc_json(outcome, "unembedded nodes")
        }
        "configure_embedder" => {
            let cfg: EmbedderConfig = parse_params(params)?;
            let active_model = vault.configure_embedder(&cfg)?;
            let space = vault.active_embedding_space()?;
            Ok(json!({
                "ok": true,
                "configured_model": active_model,
                "active_embedding_space": space,
            }))
        }
        "backfill_semantic_embeddings" => {
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            let written = vault.backfill_semantic_embeddings(limit)?;
            let space = vault.active_embedding_space()?;
            Ok(json!({
                "ok": true,
                "written": written,
                "active_embedding_space": space,
            }))
        }
        "active_embedding_space" => {
            let space = vault.active_embedding_space()?;
            Ok(json!({
                "active_embedding_space": space,
                "configured_model": vault.embedder.active_model(),
            }))
        }
        "align_memes" => {
            let request: AlignMemesRequest = parse_params(params)?;
            let outcome = vault.align_memes(request)?;
            to_rpc_json(outcome, "align memes")
        }
        "set_off_the_record" => {
            let request: SetOffTheRecordRequest = parse_params(params)?;
            let outcome = vault.set_off_the_record(request)?;
            to_rpc_json(outcome, "off the record")
        }
        "shred_scratchpad" => {
            let request: ShredScratchpadRequest = parse_params(params)?;
            let outcome = vault.shred_scratchpad(request)?;
            to_rpc_json(outcome, "shred scratchpad")
        }
        "backup_vault" => {
            let request: BackupVaultRequest = parse_params(params)?;
            let outcome = vault.backup_encrypted_snapshot(request)?;
            to_rpc_json(outcome, "backup vault")
        }
        "walk_arrows" => {
            let mut p = params;
            let (slice_id, include_human_prompts) = take_slice_options(&mut p, true)?;
            let request: WalkArrowsRequest = parse_params(p)?;
            let value: WalkArrowsResult =
                vault.walk_arrows_in_slice(request, slice_id.as_deref(), include_human_prompts)?;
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
        "get_topic_brief" => {
            let mut p = params;
            let (_, include_human_prompts) = take_slice_options(&mut p, false)?;
            let request: TopicBriefRequest = parse_params(p)?;
            let brief = vault.get_topic_brief_with_options(request, include_human_prompts)?;
            to_rpc_json(brief, "topic brief")
        }
        "propose_node" => {
            let request: ProposeNodeRequest = parse_params(params)?;
            let outcome = vault.propose_node(request)?;
            to_rpc_json(outcome, "proposed node")
        }
        "record_project_note" => {
            let request: RecordProjectNoteRequest = parse_params(params)?;
            let outcome = vault.record_project_note(request)?;
            to_rpc_json(outcome, "project note")
        }
        "list_projects" => {
            let outcome = vault.list_projects()?;
            to_rpc_json(outcome, "projects")
        }
        "project_decisions_for_code" => {
            let request: ProjectCodeDecisionsRequest = parse_params(params)?;
            let outcome = vault.project_decisions_for_code(request)?;
            to_rpc_json(outcome, "project code decisions")
        }
        "render_project_markdown" => {
            let request: RenderProjectMarkdownRequest = parse_params(params)?;
            let outcome = vault.render_project_markdown(request)?;
            to_rpc_json(outcome, "project markdown")
        }
        "set_project_thought_field_visibility" => {
            let request: SetProjectThoughtFieldVisibilityRequest = parse_params(params)?;
            let node = vault.set_project_thought_field_visibility(request)?;
            to_rpc_json(node, "node")
        }
        "autowire_node" => {
            let node_id = string_param(&params, "node_id")?;
            let report = vault.autowire_node(&node_id)?;
            to_rpc_json(report, "autowire report")
        }
        "compile_ontology" => {
            let request: CompileOntologyRequest = if params.is_null() {
                CompileOntologyRequest::default()
            } else {
                parse_params(params)?
            };
            let outcome = vault.compile_ontology(request)?;
            to_rpc_json(outcome, "compile ontology")
        }
        "densify_graph" => {
            let request: DensifyGraphRequest =
                if params.is_null() || params.as_object().is_some_and(|map| map.is_empty()) {
                    DensifyGraphRequest::default()
                } else {
                    parse_params(params)?
                };
            let outcome = vault.densify_graph(request)?;
            to_rpc_json(outcome, "densify graph")
        }
        "compile_stances" => {
            let request: CompileStancesRequest =
                if params.is_null() || params.as_object().is_some_and(|map| map.is_empty()) {
                    CompileStancesRequest::default()
                } else {
                    parse_params(params)?
                };
            let outcome = vault.compile_stances(request)?;
            to_rpc_json(outcome, "compile stances")
        }
        "list_proposed_stances" => {
            let request: ListProposedStancesRequest =
                if params.is_null() || params.as_object().is_some_and(|map| map.is_empty()) {
                    ListProposedStancesRequest::default()
                } else {
                    parse_params(params)?
                };
            let response = vault.list_proposed_stances(request)?;
            to_rpc_json(response, "proposed stances")
        }
        "canonize_stance_arrow" => {
            let request: CanonizeStanceRequest = parse_params(params)?;
            let outcome = vault.canonize_stance_arrow(request)?;
            to_rpc_json(outcome, "canonize stance arrow")
        }
        "prune_stance_arrow" => {
            let request: PruneStanceRequest = parse_params(params)?;
            let outcome = vault.prune_stance_arrow(request)?;
            to_rpc_json(outcome, "prune stance arrow")
        }
        "reclassify_stance_arrow" => {
            let request: ReclassifyStanceRequest = parse_params(params)?;
            let outcome = vault.reclassify_stance_arrow(request)?;
            to_rpc_json(outcome, "reclassify stance arrow")
        }
        "compile_themes" => {
            let request: CompileThemesRequest =
                if params.is_null() || params.as_object().is_some_and(|map| map.is_empty()) {
                    CompileThemesRequest::default()
                } else {
                    parse_params(params)?
                };
            let outcome = vault.compile_themes(request)?;
            to_rpc_json(outcome, "compile themes")
        }
        "preview_settle_edition" | "previewSettleEdition" => {
            let request: PreviewSettleRequest = parse_params(params)?;
            let outcome = vault.preview_settle_edition(request)?;
            to_rpc_json(outcome, "preview settle edition")
        }
        "approve_public_promotion" => {
            let node_id = string_param(&params, "node_id")?;
            vault.approve_public_promotion_override(&node_id)?;
            Ok(json!({ "ok": true, "node_id": node_id }))
        }
        "propose_arrow" => {
            let source_id = string_param(&params, "source_id")?;
            let target_id = string_param(&params, "target_id")?;
            let role_text = string_param(&params, "role")?;
            let type_text = string_param(&params, "type")?;
            let rationale = string_param(&params, "rationale")?;
            let model = optional_model_param(&params)?;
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
            let arrow = vault
                .propose_arrow_for_model(
                    ProposeArrowRequest {
                        source_id,
                        target_id,
                        role,
                        arrow_type,
                        rationale,
                    },
                    model.as_deref(),
                )
                .map_err(|err| match err {
                    StoreError::InvalidInput(msg)
                        if msg.starts_with("proposal budget exhausted:") =>
                    {
                        RpcError::new("over_budget", msg)
                    }
                    other => RpcError::from(other),
                })?;
            to_rpc_json(arrow, "arrow")
        }
        // ---- Stage 2 local UI write path & protocol operations ------------------------------
        "create_document" => {
            let request: CreateDocumentRequest = parse_params(params)?;
            let node = vault.create_document(request)?;
            to_rpc_json(node, "node")
        }
        "create_node" => {
            let input: CreateNodeParams = parse_params(params)?;
            let mut meta_map = match input.meta {
                Some(Value::Object(m)) => m,
                Some(_) => {
                    return Err(RpcError::new(
                        "invalid_params",
                        "meta must be a JSON object",
                    ))
                }
                None => serde_json::Map::new(),
            };
            if let Some(tc) = input.trace {
                let normalized = tc.normalized()?;
                meta_map.insert(
                    "trace".into(),
                    serde_json::to_value(normalized)
                        .map_err(|e| RpcError::new("internal", e.to_string()))?,
                );
            }
            let node = vault.create_document(CreateDocumentRequest {
                text: input.content,
                kind: input.kind,
                visibility: input.visibility,
                meta: if meta_map.is_empty() {
                    None
                } else {
                    Some(Value::Object(meta_map))
                },
                local_meta: input.local_meta,
            })?;
            to_rpc_json(node, "node")
        }
        "save_essay_draft" => {
            let request: SaveEssayDraftRequest = parse_params(params)?;
            let outcome = vault.save_essay_draft(request)?;
            to_rpc_json(outcome, "essay draft")
        }
        "load_essay_automerge" => {
            let request: LoadEssayAutomergeRequest = parse_params(params)?;
            let outcome = vault.load_essay_automerge(request)?;
            to_rpc_json(outcome, "essay automerge")
        }
        "cite_external_source" => {
            let request: CiteExternalSourceRequest = parse_params(params)?;
            let outcome = vault.cite_external_source(request)?;
            to_rpc_json(outcome, "cite external source")
        }
        "ingest_trace" | "ingest_v8_pulse" => {
            let outcome = vault.ingest_trace(params)?;
            to_rpc_json(outcome, "trace outcome")
        }
        "settle_edition" => {
            let request: SettleEditionRequest = parse_params(params)?;
            let outcome = vault.settle_edition(request)?;
            to_rpc_json(outcome, "settle edition")
        }
        "set_visibility" | "set_node_visibility" => {
            let input: SetVisibilityParams = parse_params(params)?;
            let node = vault.set_visibility(&input.node_id, input.visibility)?;
            to_rpc_json(node, "node")
        }
        "update_local_meta" => {
            let input: UpdateLocalMetaParams = parse_params(params)?;
            let node = vault.update_local_meta(&input.node_id, input.patch)?;
            to_rpc_json(node, "node")
        }
        "set_ui_state" => {
            let input: SetUiStateParams = parse_params(params)?;
            let node =
                vault.update_local_meta(&input.node_id, json!({"ui_state": input.ui_state}))?;
            to_rpc_json(node, "node")
        }
        "prune_node" => {
            let input: PruneNodeParams = parse_params(params)?;
            let (node, attestation) = vault.prune_or_restore_node(&input.node_id, input.restore)?;
            Ok(json!({
                "node": node,
                "attestation": attestation,
            }))
        }
        "create_arrow" => {
            let request: CreateArrowRequest = parse_params(params)?;
            let arrow = vault.create_arrow(request)?;
            to_rpc_json(arrow, "arrow")
        }
        "attest_arrow" | "attest_standing" => {
            let input: FlexibleAttestParams = parse_params(params)?;
            let standing = input.standing.or(input.status).ok_or_else(|| {
                RpcError::new(
                    "invalid_params",
                    "standing (`canon`, `pruned`, or `revoked`) is required",
                )
            })?;
            let explicit_arrow_id = input.arrow_id.filter(|s| !s.trim().is_empty());
            let target_id = input.target_id.filter(|s| !s.trim().is_empty());
            if let Some(candidate_id) = explicit_arrow_id.as_ref().or(target_id.as_ref()) {
                if explicit_arrow_id.is_some() || vault.arrow(candidate_id)?.is_some() {
                    let outcome = vault.attest_arrow(AttestArrowRequest {
                        arrow_id: candidate_id.clone(),
                        standing,
                        valid_until: input.valid_until,
                    })?;
                    return to_rpc_json(outcome, "attestation outcome");
                }
            }
            let node_id = input
                .node_id
                .or(target_id)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| RpcError::new("invalid_params", "arrow_id or target_id required"))?;
            let restore = standing == AttestationStanding::Canon;
            let (_, attestation) = vault.prune_or_restore_node(&node_id, restore)?;
            to_rpc_json(attestation, "attestation")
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
        "mint_quote_span" | "mintQuoteSpan" => {
            let request: MintQuoteSpanRequest = parse_params(params)?;
            let outcome = vault.mint_quote_span(request)?;
            to_rpc_json(outcome, "quote span")
        }
        "stage_prompt_trace" | "stagePromptTrace" => {
            let request: StagePromptTraceRequest = parse_params(params)?;
            let outcome = vault.stage_prompt_trace(request)?;
            to_rpc_json(outcome, "staged prompt trace")
        }
        "import_dsh_turn" => {
            let raw: RpcImportDshTurnParams = parse_params(params)?;
            let outcome = vault.import_dsh_turn_with_engagement(
                ImportDshTurnRequest {
                    session_id: raw.session_id,
                    turn: raw.turn,
                    prompt_text: raw.prompt_text,
                    response_text: raw.response_text,
                    started_at_ms: raw.started_at_ms,
                    ended_at_ms: raw.ended_at_ms,
                    outcome: raw.outcome,
                    provider: raw.provider,
                    model: raw.model,
                    parent_session_id: raw.parent_session_id,
                    prompt_event_seqs: raw.prompt_event_seqs,
                    response_event_seqs: raw.response_event_seqs,
                    prompt_message_ids: raw.prompt_message_ids,
                    response_message_ids: raw.response_message_ids,
                    extractor_version: raw.extractor_version,
                },
                ImportDshTurnEngagement {
                    engaged_refs: raw.engaged_refs,
                    tool_events: raw.tool_events,
                },
            )?;
            to_rpc_json(outcome, "DSH turn import")
        }
        "ensure_meme" => {
            let request: EnsureMemeRequest = parse_params(params)?;
            let outcome = vault.ensure_meme(request)?;
            to_rpc_json(outcome, "ensure meme")
        }
        "create_trace_gloss" => {
            let raw: RpcCreateTraceGlossParams = parse_params(params)?;
            let outcome = vault.create_trace_gloss_with_catalyst(
                CreateTraceGlossRequest {
                    doc_id: raw.doc_id,
                    block_id: raw.block_id,
                    burst_id: raw.burst_id,
                    burst_node_id: raw.burst_node_id,
                    gloss_kind: raw.gloss_kind,
                    summary: raw.summary,
                },
                raw.catalyzed_by_turn_id.as_deref(),
            )?;
            to_rpc_json(outcome, "trace gloss")
        }
        "seed_census" => {
            let state = vault.seed_genesis_census()?;
            to_rpc_json(state, "census state")
        }
        "census_state" => {
            let state = vault.census_state()?;
            to_rpc_json(state, "census state")
        }
        "answer_census" | "census_respond" => {
            let raw: FlexibleCensusAnswerParams = parse_params(params)?;
            let req = resolve_flexible_census_request(raw)?;
            let outcome = vault.answer_census(req)?;
            to_rpc_json(outcome, "census answer outcome")
        }
        "render_credo" => {
            let input: RenderCredoParams = if params.is_null() {
                RenderCredoParams::default()
            } else {
                parse_params(params)?
            };
            let format = input.format.unwrap_or(CredoFormat::Markdown);
            let credo = vault.render_living_credo(format, input.include_staged)?;
            to_rpc_json(credo, "living credo")
        }
        "diff_census" | "credo_diff" => {
            let input: DiffCensusParams = parse_params(params)?;
            let local_jsonl = vault.export_jsonl_with_options(input.include_staged)?.jsonl;
            let report = diff_census_jsonl(&local_jsonl, &input.peer_jsonl)?;
            to_rpc_json(report, "census diff")
        }
        "export_nostr" => {
            let input: ExportToggleParams = if params.is_null() {
                ExportToggleParams::default()
            } else {
                parse_params(params)?
            };
            let events = vault.export_nostr_events(input.include_staged)?;
            to_rpc_json(events, "nostr events")
        }
        "export_jsonl" => {
            let input: ExportToggleParams = if params.is_null() {
                ExportToggleParams::default()
            } else {
                parse_params(params)?
            };
            let mut outcome = to_rpc_json(
                vault.export_jsonl_full(input.include_staged, input.include_obfuscated_ghosts)?,
                "jsonl export",
            )?;
            if let Ok(credo) =
                vault.render_living_credo(CredoFormat::Markdown, input.include_staged)
            {
                if let Value::Object(ref mut map) = outcome {
                    map.insert("markdown".into(), Value::String(credo.content));
                }
            }
            Ok(outcome)
        }
        "import_jsonl" => {
            let input: ImportJsonlParams = parse_params(params)?;
            if let Some(slice_id) = input.slice_id.as_deref().filter(|s| !s.trim().is_empty()) {
                let report = vault.import_peer_jsonl(slice_id, &input.jsonl)?;
                return to_rpc_json(report, "peer import report");
            }
            let outcome =
                vault.import_jsonl(super::protocol::ImportJsonlRequest { jsonl: input.jsonl })?;
            to_rpc_json(outcome, "jsonl import")
        }
        "import_peer_jsonl" => {
            let input: ImportJsonlParams = parse_params(params)?;
            let slice_id = input.slice_id.as_deref().unwrap_or("peer");
            let report = vault.import_peer_jsonl(slice_id, &input.jsonl)?;
            to_rpc_json(report, "peer import report")
        }
        "list_peer_slices" => {
            let request: super::mcp_tools::ListPeerSlicesRequest = if params.is_null() {
                super::mcp_tools::ListPeerSlicesRequest::default()
            } else {
                parse_params(params)?
            };
            let outcome = vault.list_peer_slices(request)?;
            to_rpc_json(outcome, "peer slices")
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
        // ---- §10.2 MCP tools ----------------------------------------------------------------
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
            let raw: RpcCognitiveProfileParams = parse_params(params)?;
            let value = vault.get_cognitive_profile_for_model(
                CognitiveProfileRequest {
                    scope: raw.scope,
                    pubkey: raw.pubkey,
                },
                raw.model.as_deref(),
            )?;
            to_rpc_json(value, "cognitive profile")
        }
        "compute_superposition" => {
            let request: SuperpositionRequest = parse_params(params)?;
            let value = vault.compute_superposition(request)?;
            to_rpc_json(value, "superposition")
        }
        "propose_margin_card" => {
            let raw: RpcMarginCardParams = parse_params(params)?;
            let outcome = vault.propose_margin_card_for_model(
                NewMarginCardProposal {
                    node_id: raw.node_id,
                    target_block_id: raw.target_block_id,
                    anchor_tx_id: raw.anchor_tx_id,
                    action: raw.action,
                    rationale: raw.rationale,
                    body: raw.body,
                },
                "stet-mcp",
                raw.model.as_deref(),
            )?;
            to_rpc_json(outcome, "margin card")
        }
        "get_meme_web" => {
            let req: MemeWebQueryRequest = parse_params(params)?;
            let web = vault.query_meme_web(req)?;
            to_rpc_json(web, "meme web")
        }
        "get_chronology_findings" => {
            let req: ChronologyFindingsRequest = parse_params(params)?;
            let report = vault.list_chronology_findings(req)?;
            to_rpc_json(report, "chronology findings")
        }
        "stage_sensor_burst" => {
            let req: StageSensorBurstRequest = parse_params(params)?;
            let outcome = vault.stage_sensor_burst(req)?;
            to_rpc_json(outcome, "sensor burst")
        }
        // ---- Mutable edges, epigenetic memome flags, doctor & Markov crawlers ----------------
        "update_arrow" => {
            let req: UpdateArrowRequest = parse_params(params)?;
            let arrow = vault.update_arrow(req)?;
            to_rpc_json(arrow, "updated arrow")
        }
        "delete_arrow" => {
            let req: DeleteArrowRequest = parse_params(params)?;
            let outcome = vault.delete_arrow(req)?;
            to_rpc_json(outcome, "deleted arrow")
        }
        "set_memome_flag" => {
            let req: SetMemomeFlagRequest = parse_params(params)?;
            let flag = vault.set_memome_flag(req)?;
            to_rpc_json(flag, "memome flag")
        }
        "set_memome_flag_mcp" => {
            let req: SetMemomeFlagRequest = parse_params(params)?;
            let flag = vault.set_memome_flag_mcp(req)?;
            to_rpc_json(flag, "memome flag")
        }
        "clear_memome_flag" => {
            let req: ClearMemomeFlagRequest = parse_params(params)?;
            let deleted = vault.clear_memome_flag(req)?;
            Ok(json!({ "deleted": deleted }))
        }
        "list_memome_flags" => {
            let req: ListMemomeFlagsRequest = if params.is_null() {
                ListMemomeFlagsRequest::default()
            } else {
                parse_params(params)?
            };
            let flags = vault.list_memome_flags(req, false)?;
            to_rpc_json(flags, "memome flags")
        }
        "list_memome_flags_mcp" => {
            let req: ListMemomeFlagsRequest = if params.is_null() {
                ListMemomeFlagsRequest::default()
            } else {
                parse_params(params)?
            };
            let flags = vault.list_memome_flags(req, true)?;
            to_rpc_json(flags, "memome flags")
        }
        "emit_crawler_finding" => {
            let req: EmitCrawlerFindingRequest = parse_params(params)?;
            let outcome = vault.emit_crawler_finding(req)?;
            to_rpc_json(outcome, "emit crawler finding")
        }
        "get_subconscious_inbox" | "list_subconscious_inbox" => {
            let req: ListSubconsciousInboxRequest = if params.is_null() {
                ListSubconsciousInboxRequest::default()
            } else {
                parse_params(params)?
            };
            let inbox = vault.list_subconscious_inbox(req)?;
            to_rpc_json(inbox, "subconscious inbox")
        }
        "mark_inbox_surfaced" => {
            let ids: Vec<String> = params
                .get("arrow_ids")
                .and_then(Value::as_array)
                .ok_or_else(|| RpcError::new("invalid_params", "arrow_ids must be an array"))?
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect();
            let updated = vault.mark_inbox_surfaced(ids)?;
            Ok(json!({ "updated": updated }))
        }
        "resolve_inbox_item" => {
            let req: ResolveInboxItemRequest = parse_params(params)?;
            let outcome = vault.resolve_inbox_item(req)?;
            to_rpc_json(outcome, "resolve inbox item")
        }
        "get_memome_strands" | "memome_hasse_strands" => {
            let req: MemomeStrandsRequest = if params.is_null() {
                MemomeStrandsRequest::default()
            } else {
                parse_params(params)?
            };
            let report = vault.memome_hasse_strands(req)?;
            to_rpc_json(report, "memome strands")
        }
        "doctor_audit" => {
            let req: DoctorRequest = if params.is_null() {
                DoctorRequest::default()
            } else {
                parse_params(params)?
            };
            let report = vault.doctor_audit(req)?;
            to_rpc_json(report, "doctor report")
        }
        "run_crawler" => {
            let req: CrawlRequest = if params.is_null() {
                CrawlRequest::default()
            } else {
                parse_params(params)?
            };
            let report = vault.run_crawler(req)?;
            to_rpc_json(report, "crawl report")
        }
        _ => Err(RpcError::new(
            "unknown_method",
            format!("unknown method `{method}`"),
        )),
    }
}

// ---- Unix-socket server loop with optional idle shutdown ------------------------------------

fn now_epoch_ms_u64() -> u64 {
    now_ms().max(0) as u64
}

fn handle_client(
    stream: UnixStream,
    vault: Arc<Vault>,
    active_clients: Arc<AtomicUsize>,
    last_activity_ms: Arc<AtomicU64>,
) {
    struct ClientGuard {
        active_clients: Arc<AtomicUsize>,
        last_activity_ms: Arc<AtomicU64>,
    }
    impl Drop for ClientGuard {
        fn drop(&mut self) {
            self.active_clients.fetch_sub(1, Ordering::SeqCst);
            self.last_activity_ms
                .store(now_epoch_ms_u64(), Ordering::SeqCst);
        }
    }

    active_clients.fetch_add(1, Ordering::SeqCst);
    last_activity_ms.store(now_epoch_ms_u64(), Ordering::SeqCst);
    let _guard = ClientGuard {
        active_clients,
        last_activity_ms: Arc::clone(&last_activity_ms),
    };

    let reader_stream = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let writer_stream = Arc::new(std::sync::Mutex::new(stream));
    let reader = BufReader::new(reader_stream);
    for line in reader.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        last_activity_ms.store(now_epoch_ms_u64(), Ordering::SeqCst);
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Object(request)) => {
                let id = request.get("id").cloned().unwrap_or(Value::Null);
                let method = request
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
                let emit_progress = request
                    .get("progress")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let done_flag = Arc::new(AtomicBool::new(false));
                let progress_handle = if emit_progress {
                    let done_clone = Arc::clone(&done_flag);
                    let ws_clone = Arc::clone(&writer_stream);
                    let id_clone = id.clone();
                    let method_clone = method.clone();
                    Some(thread::spawn(move || {
                        let started = Instant::now();
                        let mut tick = 0u64;
                        while !done_clone.load(Ordering::Acquire) {
                            // Poll in 100 ms increments so fast calls finish with zero delay.
                            for _ in 0..50 {
                                if done_clone.load(Ordering::Acquire) {
                                    return;
                                }
                                thread::sleep(Duration::from_millis(100));
                            }
                            if done_clone.load(Ordering::Acquire) {
                                return;
                            }
                            tick += 1;
                            let frame = json!({
                                "id": id_clone,
                                "event": "progress",
                                "method": method_clone,
                                "tick": tick,
                                "elapsed_ms": started.elapsed().as_millis() as u64,
                            });
                            if let Ok(text) = serde_json::to_string(&frame) {
                                let Ok(mut guard) = ws_clone.lock() else {
                                    return;
                                };
                                if done_clone.load(Ordering::Acquire) {
                                    return;
                                }
                                if guard.write_all(text.as_bytes()).is_err()
                                    || guard.write_all(b"\n").is_err()
                                    || guard.flush().is_err()
                                {
                                    return;
                                }
                            }
                        }
                    }))
                } else {
                    None
                };

                let dispatched = dispatch_value(&vault, &method, params);
                done_flag.store(true, Ordering::Release);
                if let Some(handle) = progress_handle {
                    let _ = handle.join();
                }
                match dispatched {
                    Ok(value) => json!({"id": id, "ok": true, "value": value}),
                    Err(error) => json!({"id": id, "ok": false, "error": error}),
                }
            }
            _ => json!({
                "id": Value::Null, "ok": false,
                "error": {"code": "invalid_request", "message": "request must be a JSON object"}
            }),
        };
        if let Ok(text) = serde_json::to_string(&response) {
            let Ok(mut guard) = writer_stream.lock() else {
                break;
            };
            if guard.write_all(text.as_bytes()).is_err()
                || guard.write_all(b"\n").is_err()
                || guard.flush().is_err()
            {
                break;
            }
        }
        last_activity_ms.store(now_epoch_ms_u64(), Ordering::SeqCst);
    }
}

/// Run the Unix-socket daemon loop for `config`. Returns an OS exit code (`0` on clean idle
/// shutdown, `1` on vault/bind error, `2` on config error, `3` when another daemon already owns
/// the socket).
pub fn serve_daemon(config: VaultRuntimeConfig, create_key_on_missing: bool) -> i32 {
    let _ = create_key_on_missing;
    if let Some(parent) = config.socket_path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(error) = fs::create_dir_all(parent) {
                eprintln!("stet-vaultd: cannot create socket directory: {error}");
                return 2;
            }
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }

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

    let vault = match open_configured_vault(&config) {
        Ok(vault) => vault,
        Err(error) => {
            eprintln!("stet-vaultd: {error}");
            return 1;
        }
    };
    // Scrub key material from the daemon environment now that SQLCipher has unlocked the vault,
    // before spawning any client threads or child processes.
    env::remove_var("STET_VAULT_KEY_HEX");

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

    let vault = Arc::new(vault);
    let active_clients = Arc::new(AtomicUsize::new(0));
    let last_activity_ms = Arc::new(AtomicU64::new(now_epoch_ms_u64()));

    if let Some(idle_timeout) = config.idle_timeout {
        if let Err(err) = listener.set_nonblocking(true) {
            eprintln!("stet-vaultd: failed to set nonblocking listener: {err}");
            return 1;
        }
        let idle_ms = idle_timeout.as_millis().min(u64::MAX as u128) as u64;
        let started = Instant::now();
        let stop = AtomicBool::new(false);
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let vault = Arc::clone(&vault);
                    let active = Arc::clone(&active_clients);
                    let last = Arc::clone(&last_activity_ms);
                    thread::spawn(move || handle_client(stream, vault, active, last));
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    if active_clients.load(Ordering::SeqCst) == 0 {
                        let elapsed_since_last = now_epoch_ms_u64()
                            .saturating_sub(last_activity_ms.load(Ordering::SeqCst));
                        if started.elapsed() >= idle_timeout && elapsed_since_last >= idle_ms {
                            stop.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                Err(error) => {
                    eprintln!("stet-vaultd: accept failed: {error}");
                    thread::sleep(Duration::from_millis(25));
                }
            }
        }
        let _ = fs::remove_file(&config.socket_path);
        return 0;
    }

    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let vault = Arc::clone(&vault);
                let active = Arc::clone(&active_clients);
                let last = Arc::clone(&last_activity_ms);
                thread::spawn(move || handle_client(stream, vault, active, last));
            }
            Err(error) => eprintln!("stet-vaultd: accept failed: {error}"),
        }
    }
    0
}

/// Parse `stet daemon` / `stet-vaultd` CLI arguments (`--vault`, `--socket`, `--idle-timeout-ms`)
/// and run the daemon loop, returning the process exit code.
pub fn run_with_cli_args(
    default_vault_override: Option<&Path>,
    args: &[String],
    create_key_if_missing: bool,
) -> i32 {
    let mut vault_override = default_vault_override.map(Path::to_path_buf);
    let mut socket_override: Option<PathBuf> = None;
    let mut idle_timeout: Option<Duration> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: stet daemon [--vault <path>] [--socket <path>] [--idle-timeout-ms <ms>]"
                );
                return 0;
            }
            "--vault" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("stet-vaultd: --vault requires a path");
                    return 2;
                };
                vault_override = Some(PathBuf::from(val));
                i += 2;
            }
            "--socket" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("stet-vaultd: --socket requires a path");
                    return 2;
                };
                socket_override = Some(PathBuf::from(val));
                i += 2;
            }
            "--idle-timeout-ms" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("stet-vaultd: --idle-timeout-ms requires milliseconds");
                    return 2;
                };
                match val.parse::<u64>() {
                    Ok(ms) if ms > 0 => idle_timeout = Some(Duration::from_millis(ms)),
                    _ => {
                        eprintln!("stet-vaultd: --idle-timeout-ms must be a positive integer");
                        return 2;
                    }
                }
                i += 2;
            }
            other => {
                eprintln!("stet-vaultd: unknown argument `{other}`");
                return 2;
            }
        }
    }

    let mut config = match resolve_vault_runtime_config(
        vault_override.as_deref(),
        idle_timeout,
        create_key_if_missing,
    ) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("stet-vaultd: {err}");
            return 2;
        }
    };
    if let Some(sock) = socket_override {
        config.socket_path = sock;
    }
    serve_daemon(config, create_key_if_missing)
}
