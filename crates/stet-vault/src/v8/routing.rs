//! Role-Based Model Routing (`gate` / `compile` / `draft` / `embed`) and Headless Remote/Local
//! LLM Ontology & Formula Compiler (`v8::routing`).
//!
//! Design invariants:
//! 1. **Explicit Role Separation & Cost Guardrail:** Background high/medium-frequency roles
//!    (`gate` and `compile`) NEVER silently fall back to an expensive foreground chat model.
//!    `gate` falls back only to `compile` (when `compile` is configured); if unset, background
//!    LLM passes return `NO_OP` / skip cleanly in favor of deterministic Rust `autowire`.
//! 2. **Zero Raw Secret Storage:** Vault-persisted routing slots store `api_key_env` (the POSIX
//!    environment variable name, e.g. `OPENROUTER_API_KEY` or `DEEPSEEK_API_KEY`), never raw
//!    Bearer secret tokens. Inputs resembling raw keys are rejected at validation time.
//! 3. **Fail-Closed `vault_only` Zero Egress:** Any non-loopback (`is_remote == true`) compiler
//!    endpoint strictly excludes `effective_visibility = 'vault_only'` nodes from target batches,
//!    candidate prior context, and meme lists.
//! 4. **Zero-Argv TLS Transport:** `http://` and `unix://` use stdlib sockets; `https://` pipes
//!    `curl --config -` over `stdin` so Authorization headers never appear in process `argv`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::StoreError;

use super::autowire::{normalize_meme_label, stem_word};
use super::embedding::{decode_http_response, is_loopback_host, parse_host_port};
use super::model::{ArrowRole, ArrowStatus, ArrowType, AuthorRole, NewArrow, Node};
use super::posture::{derived_bot_label, normalize_optional_model_id};
use super::protocol::{
    ensure_meme_with_formula_in_tx, extract_meme_formula, extract_meme_synthesis,
    merge_meme_quote_glosses_in_tx, sanitize_meme_formula, upsert_witness_if_source_node_in_tx,
    MemeQuoteGloss,
};
use super::schema::sha256_hex;
use super::{
    ensure_derived_actor_in_tx, insert_arrow_returning_id_in_tx, now_ms, row_to_node, Vault,
    NODE_COLUMNS,
};

/// `vault_meta` key storing the serialized [`ModelRoutingConfig`].
pub const MODEL_ROUTING_META_KEY: &str = "model_routing";

const DEFAULT_COMPILER_TIMEOUT_MS: u64 = 90_000;
const DEFAULT_COMPILER_MAX_TOKENS: u32 = 2_200;
const DEFAULT_SYNTHESIS_MAX_TOKENS: u32 = 4_096;
const DEFAULT_ARGUMENT_MAX_TOKENS: u32 = 7_500;
const COMPILER_BATCH_SIZE: usize = 6;
const SYNTHESIS_BATCH_SIZE: usize = 3;
const COMPILER_CONCURRENCY: usize = 4;
const MAX_MEMES_PER_BLOCK: usize = 3;
const MAX_RELATIONS_PER_BLOCK: usize = 3;
const MAX_MEME_RELATIONS_PER_BLOCK: usize = 4;
const MAX_QUOTES_PER_MEME_SYNTHESIS: usize = 4;
const MAX_EQUIVALENTS_PER_MEME: usize = 5;

const COMPILE_META_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS v8_compile_meta (
  node_id      TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE RESTRICT,
  model        TEXT NOT NULL CHECK (length(trim(model)) > 0),
  content_hash TEXT NOT NULL CHECK (length(content_hash) = 64),
  action       TEXT NOT NULL CHECK (action IN ('COMPILE','NO_OP')),
  updated_at   INTEGER NOT NULL CHECK (updated_at >= 0)
) STRICT;
"#;

pub fn ensure_compile_meta_table(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(COMPILE_META_DDL)?;
    Ok(())
}

fn default_true() -> bool {
    true
}

/// Named model execution roles across Stet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelRole {
    /// Ultra-cheap Active Mode G1 `NO_OP` gatekeeper + L2 high-friction burst `trace_gloss`.
    Gate,
    /// Cheap structured-JSON `#meme` + `formula` + associative arrow compiler.
    Compile,
    /// Stronger reasoning/judgment model for chronological contradiction & mind-change auditing.
    Audit,
    /// Mid/strong Active Mode margin-card drafter (post-gate) & topic distillation writer.
    Draft,
    /// Semantic vector backfill & query embedding model (Plane 1/2 prose).
    Embed,
    /// Dedicated code embedding model for Plane 3 `stet-code` (`code_vec`), disjoint from `Embed`.
    CodeEmbed,
}

impl ModelRole {
    pub const ALL: [Self; 6] = [
        Self::Gate,
        Self::Compile,
        Self::Audit,
        Self::Draft,
        Self::Embed,
        Self::CodeEmbed,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gate => "gate",
            Self::Compile => "compile",
            Self::Audit => "audit",
            Self::Draft => "draft",
            Self::Embed => "embed",
            Self::CodeEmbed => "code_embed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "gate" => Some(Self::Gate),
            "compile" | "ontology" => Some(Self::Compile),
            "audit" | "judge" => Some(Self::Audit),
            "draft" => Some(Self::Draft),
            "embed" | "embedding" => Some(Self::Embed),
            "code_embed" | "code-embed" | "code_embedding" => Some(Self::CodeEmbed),
            _ => None,
        }
    }
}

/// Configuration for one model role slot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRoleSlot {
    /// Model route (`"provider/model"` in DSH, or model identifier for HTTP endpoints).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// Optional OpenAI-compatible HTTP(S) or `unix://` endpoint for headless CLI / daemon execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Environment variable name holding the Bearer API key (never the raw secret value).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// Explicit enable toggle (`None` = enabled whenever `route` or `endpoint` is present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

impl ModelRoleSlot {
    pub fn is_empty(&self) -> bool {
        self.route.is_none()
            && self.endpoint.is_none()
            && self.api_key_env.is_none()
            && self.enabled.is_none()
    }

    pub fn sanitize(&self, role: ModelRole) -> Result<Self, StoreError> {
        let route = match self.route.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(r) => {
                if r.chars().count() > 160 || r.chars().any(char::is_control) {
                    return Err(StoreError::InvalidInput(format!(
                        "{}.route must be 1..=160 printable characters",
                        role.as_str()
                    )));
                }
                Some(r.to_owned())
            }
        };

        let endpoint = match self.endpoint.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(ep) => {
                if ep.chars().count() > 512 || ep.chars().any(char::is_control) {
                    return Err(StoreError::InvalidInput(format!(
                        "{}.endpoint must be <= 512 printable characters",
                        role.as_str()
                    )));
                }
                if !ep.starts_with("http://")
                    && !ep.starts_with("https://")
                    && !ep.starts_with("unix://")
                {
                    return Err(StoreError::InvalidInput(format!(
                        "{}.endpoint must start with http://, https://, or unix://",
                        role.as_str()
                    )));
                }
                Some(ep.to_owned())
            }
        };

        let api_key_env = match self.api_key_env.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(env_name) => {
                validate_env_var_name(env_name, role)?;
                Some(env_name.to_owned())
            }
        };

        Ok(Self {
            route,
            endpoint,
            api_key_env,
            enabled: self.enabled,
        })
    }
}

const FORBIDDEN_INTERNAL_ENV_VARS: &[&str] = &[
    "STET_VAULT_KEY_HEX",
    "STET_VAULT_KEY_FILE",
    "STET_VAULT_DB",
    "STET_IPC_SOCKET",
];

fn validate_env_var_name(name: &str, role: ModelRole) -> Result<(), StoreError> {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("sk-")
        || lower.starts_with("bearer ")
        || lower.starts_with("hf_")
        || lower.starts_with("gsk_")
        || lower.starts_with("ghp_")
        || lower.starts_with("github_pat_")
        || lower.starts_with("aiza")
        || lower.starts_with("xoxb-")
        || lower.starts_with("xoxp-")
    {
        return Err(StoreError::InvalidInput(format!(
            "{}.api_key_env must be an environment variable name (e.g. OPENROUTER_API_KEY), never a raw API key",
            role.as_str()
        )));
    }
    let upper = name.to_ascii_uppercase();
    if FORBIDDEN_INTERNAL_ENV_VARS.contains(&upper.as_str()) {
        return Err(StoreError::InvalidInput(format!(
            "{}.api_key_env must not reference internal Stet vault/IPC secret environment variables",
            role.as_str()
        )));
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err(StoreError::InvalidInput(format!(
            "{}.api_key_env must not be empty",
            role.as_str()
        )));
    };
    let valid_first = first.is_ascii_uppercase() || first == '_';
    let valid_rest = chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    if !valid_first || !valid_rest || name.len() > 128 {
        return Err(StoreError::InvalidInput(format!(
            "{}.api_key_env must be a valid uppercase POSIX environment variable identifier (A-Z, 0-9, _, <= 128 chars) and never a raw secret",
            role.as_str()
        )));
    }
    Ok(())
}

/// Vault-persisted 5-slot model routing configuration (`vault_meta['model_routing']`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRoutingConfig {
    #[serde(default)]
    pub gate: ModelRoleSlot,
    #[serde(default)]
    pub compile: ModelRoleSlot,
    #[serde(default)]
    pub audit: ModelRoleSlot,
    #[serde(default)]
    pub draft: ModelRoleSlot,
    #[serde(default)]
    pub embed: ModelRoleSlot,
    #[serde(default)]
    pub code_embed: ModelRoleSlot,
    /// Allow `draft` (low-frequency Active Mode card writer) to fall back to the host's active chat
    /// model when `draft.route` is unset. `gate`, `compile`, and `audit` NEVER fall back to the chat model.
    #[serde(default = "default_true")]
    pub allow_chat_fallback_for_draft: bool,
}

impl Default for ModelRoutingConfig {
    fn default() -> Self {
        Self {
            gate: ModelRoleSlot::default(),
            compile: ModelRoleSlot::default(),
            audit: ModelRoleSlot::default(),
            draft: ModelRoleSlot::default(),
            embed: ModelRoleSlot::default(),
            code_embed: ModelRoleSlot::default(),
            allow_chat_fallback_for_draft: true,
        }
    }
}

impl ModelRoutingConfig {
    pub fn slot(&self, role: ModelRole) -> &ModelRoleSlot {
        match role {
            ModelRole::Gate => &self.gate,
            ModelRole::Compile => &self.compile,
            ModelRole::Audit => &self.audit,
            ModelRole::Draft => &self.draft,
            ModelRole::Embed => &self.embed,
            ModelRole::CodeEmbed => &self.code_embed,
        }
    }

    pub fn slot_mut(&mut self, role: ModelRole) -> &mut ModelRoleSlot {
        match role {
            ModelRole::Gate => &mut self.gate,
            ModelRole::Compile => &mut self.compile,
            ModelRole::Audit => &mut self.audit,
            ModelRole::Draft => &mut self.draft,
            ModelRole::Embed => &mut self.embed,
            ModelRole::CodeEmbed => &mut self.code_embed,
        }
    }
}

/// Partial update request for `set_model_routing`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetModelRoutingRequest {
    #[serde(default)]
    pub gate: Option<ModelRoleSlot>,
    #[serde(default)]
    pub compile: Option<ModelRoleSlot>,
    #[serde(default)]
    pub audit: Option<ModelRoleSlot>,
    #[serde(default)]
    pub draft: Option<ModelRoleSlot>,
    #[serde(default)]
    pub embed: Option<ModelRoleSlot>,
    #[serde(default)]
    pub code_embed: Option<ModelRoleSlot>,
    #[serde(default)]
    pub allow_chat_fallback_for_draft: Option<bool>,
    #[serde(default)]
    pub clear_roles: Vec<ModelRole>,
}

/// Resolved effective routing status for one role slot (safe for UI/JSON — no secret values).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveRoleRoute {
    pub role: ModelRole,
    pub enabled: bool,
    pub route: Option<String>,
    pub endpoint: Option<String>,
    pub api_key_env: Option<String>,
    pub api_key_present: bool,
    pub is_remote: bool,
    pub allow_chat_fallback: bool,
    pub source: String,
}

/// Full effective routing status across all five role slots.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveRoutingTable {
    pub gate: EffectiveRoleRoute,
    pub compile: EffectiveRoleRoute,
    pub audit: EffectiveRoleRoute,
    pub draft: EffectiveRoleRoute,
    pub embed: EffectiveRoleRoute,
    pub code_embed: EffectiveRoleRoute,
}

/// Overview returned by `get_model_routing` and `set_model_routing`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRoutingOverview {
    pub config: ModelRoutingConfig,
    pub effective: EffectiveRoutingTable,
}

fn endpoint_is_remote(endpoint: &str) -> bool {
    let trimmed = endpoint.trim();
    if trimmed.starts_with("unix://") {
        return false;
    }
    if let Some(rest) = trimmed.strip_prefix("https://") {
        let auth = rest.split('/').next().unwrap_or(rest);
        if let Ok((host, _)) = parse_host_port(auth, 443) {
            return !is_loopback_host(&host);
        }
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        let auth = rest.split('/').next().unwrap_or(rest);
        if let Ok((host, _)) = parse_host_port(auth, 80) {
            return !is_loopback_host(&host);
        }
        return true;
    }
    true
}

fn env_non_empty(var_name: &str) -> Option<String> {
    if let Some(val) = std::env::var(var_name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
    {
        return Some(val);
    }
    let home = std::env::var("HOME").ok()?;
    let dotenv_path = std::path::Path::new(&home).join(".env");
    let contents = std::fs::read_to_string(dotenv_path).ok()?;
    let mut found = None;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim();
        if let Some((k, v)) = line.split_once('=') {
            if k.trim() == var_name {
                let unquoted = v
                    .trim()
                    .trim_matches(|c: char| c == '"' || c == '\'')
                    .trim();
                if !unquoted.is_empty() {
                    found = Some(unquoted.to_owned());
                }
            }
        }
    }
    found
}

fn resolve_slot_with_env(
    role: ModelRole,
    slot: &ModelRoleSlot,
    url_env: &str,
    model_env: &str,
    direct_key_env: &str,
    allow_chat_fallback: bool,
    default_unconfigured_source: &str,
) -> EffectiveRoleRoute {
    if slot.enabled == Some(false) {
        return EffectiveRoleRoute {
            role,
            enabled: false,
            route: slot.route.clone(),
            endpoint: slot.endpoint.clone(),
            api_key_env: slot.api_key_env.clone(),
            api_key_present: false,
            is_remote: slot.endpoint.as_deref().is_some_and(endpoint_is_remote),
            allow_chat_fallback: false,
            source: "disabled".to_owned(),
        };
    }

    let env_url = env_non_empty(url_env);
    let env_model = env_non_empty(model_env);

    let route = slot.route.clone().or_else(|| env_model.clone());
    let endpoint = slot.endpoint.clone().or_else(|| env_url.clone());
    let api_key_env = slot.api_key_env.clone().or_else(|| {
        if env_non_empty(direct_key_env).is_some() {
            Some(direct_key_env.to_owned())
        } else {
            None
        }
    });
    let api_key_present = slot
        .api_key_env
        .as_deref()
        .and_then(env_non_empty)
        .is_some()
        || env_non_empty(direct_key_env).is_some();

    let has_vault = slot.route.is_some() || slot.endpoint.is_some();
    let has_env = env_url.is_some() || env_model.is_some();

    let (enabled, source) = if has_vault {
        (true, "vault".to_owned())
    } else if has_env {
        (true, "env".to_owned())
    } else if allow_chat_fallback {
        (true, "chat_fallback".to_owned())
    } else {
        (false, default_unconfigured_source.to_owned())
    };

    // In DSH mode, a route like `deepseek/deepseek-chat` without a custom loopback endpoint is remote.
    let is_remote = match endpoint.as_deref() {
        Some(ep) => endpoint_is_remote(ep),
        None => route.is_some() || allow_chat_fallback,
    };

    EffectiveRoleRoute {
        role,
        enabled,
        route,
        endpoint,
        api_key_env,
        api_key_present,
        is_remote,
        allow_chat_fallback,
        source,
    }
}

pub fn resolve_effective_routing(cfg: &ModelRoutingConfig) -> EffectiveRoutingTable {
    let compile = resolve_slot_with_env(
        ModelRole::Compile,
        &cfg.compile,
        "STET_COMPILE_URL",
        "STET_COMPILE_MODEL",
        "STET_COMPILE_API_KEY",
        false,
        "autowire_only",
    );

    let mut gate = resolve_slot_with_env(
        ModelRole::Gate,
        &cfg.gate,
        "STET_GATE_URL",
        "STET_GATE_MODEL",
        "STET_GATE_API_KEY",
        false,
        "unconfigured",
    );
    // When `gate` is not explicitly disabled and not directly configured, inherit the cheap `compile` slot!
    if cfg.gate.enabled != Some(false)
        && gate.route.is_none()
        && gate.endpoint.is_none()
        && compile.enabled
    {
        gate = EffectiveRoleRoute {
            role: ModelRole::Gate,
            enabled: true,
            route: compile.route.clone(),
            endpoint: compile.endpoint.clone(),
            api_key_env: compile.api_key_env.clone(),
            api_key_present: compile.api_key_present,
            is_remote: compile.is_remote,
            allow_chat_fallback: false,
            source: "fallback:compile".to_owned(),
        };
    }

    let mut audit = resolve_slot_with_env(
        ModelRole::Audit,
        &cfg.audit,
        "STET_AUDIT_URL",
        "STET_AUDIT_MODEL",
        "STET_AUDIT_API_KEY",
        false,
        "unconfigured",
    );
    if cfg.audit.enabled != Some(false) {
        if audit.route.is_none() && audit.endpoint.is_none() && compile.enabled {
            audit = EffectiveRoleRoute {
                role: ModelRole::Audit,
                enabled: true,
                route: compile.route.clone(),
                endpoint: compile.endpoint.clone(),
                api_key_env: compile.api_key_env.clone(),
                api_key_present: compile.api_key_present,
                is_remote: compile.is_remote,
                allow_chat_fallback: false,
                source: "fallback:compile".to_owned(),
            };
        } else if audit.route.is_some() && audit.endpoint.is_none() && compile.endpoint.is_some() {
            // Allow setting just `stet models set audit deepseek/deepseek-reasoner` to reuse
            // `compile`'s configured endpoint & API key env seamlessly.
            audit.endpoint = compile.endpoint.clone();
            if audit.api_key_env.is_none() {
                audit.api_key_env = compile.api_key_env.clone();
                audit.api_key_present = compile.api_key_present;
            }
            audit.is_remote = compile.is_remote;
        }
    }

    let draft = resolve_slot_with_env(
        ModelRole::Draft,
        &cfg.draft,
        "STET_DRAFT_URL",
        "STET_DRAFT_MODEL",
        "STET_DRAFT_API_KEY",
        cfg.allow_chat_fallback_for_draft,
        "unconfigured",
    );

    let embed = resolve_slot_with_env(
        ModelRole::Embed,
        &cfg.embed,
        "STET_EMBEDDING_URL",
        "STET_EMBEDDING_MODEL",
        "STET_EMBEDDING_API_KEY",
        false,
        "local_hash_fallback",
    );

    let code_embed = resolve_slot_with_env(
        ModelRole::CodeEmbed,
        &cfg.code_embed,
        "STET_CODE_EMBED_URL",
        "STET_CODE_EMBED_MODEL",
        "STET_CODE_EMBED_API_KEY",
        false,
        "lexical_fts_only",
    );

    EffectiveRoutingTable {
        gate,
        compile,
        audit,
        draft,
        embed,
        code_embed,
    }
}

pub(crate) fn load_model_routing_in_conn(
    conn: &Connection,
) -> Result<ModelRoutingConfig, StoreError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM vault_meta WHERE key = ?1",
            params![MODEL_ROUTING_META_KEY],
            |r| r.get(0),
        )
        .optional()?;
    let Some(json_str) = raw else {
        return Ok(ModelRoutingConfig::default());
    };
    serde_json::from_str::<ModelRoutingConfig>(&json_str)
        .map_err(|e| StoreError::Internal(format!("corrupt model_routing in vault_meta: {e}")))
}

fn save_model_routing_in_tx(
    tx: &Transaction<'_>,
    cfg: &ModelRoutingConfig,
) -> Result<(), StoreError> {
    let serialized = serde_json::to_string(cfg)
        .map_err(|e| StoreError::Internal(format!("serialize model_routing: {e}")))?;
    tx.execute(
        "INSERT INTO vault_meta(key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![MODEL_ROUTING_META_KEY, serialized],
    )?;
    Ok(())
}

// ---- Headless OpenAI-Compatible / Ollama HTTP(S) Chat Client --------------------------------

#[derive(Clone, Debug)]
pub struct HttpChatEndpoint {
    pub endpoint: String,
    pub model: String,
    pub api_key: Option<String>,
    pub timeout: Duration,
    pub is_remote: bool,
}

impl HttpChatEndpoint {
    pub fn resolve_for_compile(cfg: &ModelRoutingConfig) -> Result<Option<Self>, StoreError> {
        let eff = resolve_effective_routing(cfg).compile;
        if !eff.enabled {
            return Ok(None);
        }
        let Some(endpoint) = eff.endpoint.clone() else {
            return Ok(None);
        };
        let raw_route = eff.route.clone().ok_or_else(|| {
            StoreError::InvalidInput(
                "compile.route (model name) is required when compile.endpoint is set".into(),
            )
        })?;
        // For OpenRouter (`openrouter.ai`), keep full `provider/model`; for direct provider APIs
        // (`api.deepseek.com`, `api.openai.com`), strip a leading `deepseek/` or `openai/` prefix
        // only when talking directly to that provider's host, otherwise preserve verbatim.
        let model = normalize_http_model_name(&endpoint, &raw_route);
        let api_key = cfg
            .compile
            .api_key_env
            .as_deref()
            .and_then(env_non_empty)
            .or_else(|| env_non_empty("STET_COMPILE_API_KEY"));

        Ok(Some(Self {
            is_remote: endpoint_is_remote(&endpoint),
            endpoint,
            model,
            api_key,
            timeout: Duration::from_millis(DEFAULT_COMPILER_TIMEOUT_MS),
        }))
    }

    /// Resolve the judgment/contradiction-audit chat endpoint (`audit` role, falling back to
    /// `compile` when unset). Supports longer reasoning timeouts (e.g. `deepseek-reasoner`).
    pub fn resolve_for_audit(cfg: &ModelRoutingConfig) -> Result<Option<Self>, StoreError> {
        let eff = resolve_effective_routing(cfg).audit;
        if !eff.enabled {
            return Ok(None);
        }
        let Some(endpoint) = eff.endpoint.clone() else {
            return Ok(None);
        };
        let raw_route = eff.route.clone().ok_or_else(|| {
            StoreError::InvalidInput(
                "audit.route (model name) is required when audit.endpoint is set".into(),
            )
        })?;
        let model = normalize_http_model_name(&endpoint, &raw_route);
        let is_remote = endpoint_is_remote(&endpoint);
        let audit_inherited_compile_endpoint = eff.source == "fallback:compile"
            || (cfg.audit.endpoint.is_none() && env_non_empty("STET_AUDIT_URL").is_none());
        let is_local_http = !is_remote && endpoint.trim().starts_with("http://");
        let api_key = if audit_inherited_compile_endpoint {
            if is_local_http
                && cfg.audit.api_key_env.is_none()
                && cfg.compile.api_key_env.is_none()
                && cfg.compile.endpoint.is_some()
            {
                None
            } else {
                eff.api_key_env
                    .as_deref()
                    .and_then(env_non_empty)
                    .or_else(|| {
                        if is_local_http {
                            None
                        } else {
                            env_non_empty("STET_AUDIT_API_KEY")
                        }
                    })
                    .or_else(|| env_non_empty("STET_COMPILE_API_KEY"))
            }
        } else if let Some(explicit_env) = cfg.audit.api_key_env.as_deref() {
            env_non_empty(explicit_env)
        } else if is_local_http {
            None
        } else {
            eff.api_key_env
                .as_deref()
                .and_then(env_non_empty)
                .or_else(|| env_non_empty("STET_AUDIT_API_KEY"))
        };

        Ok(Some(Self {
            is_remote,
            endpoint,
            model,
            api_key,
            timeout: Duration::from_millis(DEFAULT_COMPILER_TIMEOUT_MS.max(240_000)),
        }))
    }
}

fn normalize_http_model_name(endpoint: &str, route: &str) -> String {
    let lower_ep = endpoint.to_ascii_lowercase();
    if lower_ep.contains("openrouter.ai")
        || lower_ep.contains("together.xyz")
        || lower_ep.contains("fireworks.ai")
    {
        return route.trim().to_owned();
    }
    if let Some((prov, rest)) = route.trim().split_once('/') {
        let p = prov.trim().to_ascii_lowercase();
        if (p == "deepseek" && lower_ep.contains("deepseek.com"))
            || (p == "openai" && lower_ep.contains("openai.com"))
            || (p == "anthropic" && lower_ep.contains("anthropic.com"))
            || (p == "google" && lower_ep.contains("googleapis.com"))
            || (p == "ollama" || p == "local")
        {
            return rest.trim().to_owned();
        }
    }
    route.trim().to_owned()
}

fn is_ollama_chat_path(path: &str) -> bool {
    path.trim_end_matches('/')
        .to_ascii_lowercase()
        .ends_with("/api/chat")
}

pub(crate) fn contains_header_control_chars(s: &str) -> bool {
    s.bytes().any(|b| b == b'\r' || b == b'\n' || b == b'\0')
}

pub fn call_chat_completion(
    client: &HttpChatEndpoint,
    system_prompt: &str,
    user_prompt: &str,
    max_tokens: u32,
) -> Result<String, String> {
    if contains_header_control_chars(&client.endpoint) {
        return Err("chat endpoint URL must not contain CR, LF, or NUL bytes".into());
    }
    if client
        .api_key
        .as_deref()
        .is_some_and(contains_header_control_chars)
    {
        return Err("chat API key must not contain CR, LF, or NUL bytes".into());
    }
    let raw = client.endpoint.trim();
    let is_ollama = is_ollama_chat_path(raw);
    // Reasoning models (e.g. `deepseek-reasoner`, `deepseek-r1`, `o1`/`o3`/`o4`) count
    // internal thinking (`reasoning_content`) against `max_tokens`; ensure enough headroom so
    // structured JSON answers aren't starved to empty `content: ""` on long essays.
    let model_low = client.model.to_ascii_lowercase();
    let is_reasoning_model = model_low.contains("reasoner")
        || model_low.contains("deepseek-r1")
        || model_low.starts_with("o1")
        || model_low.starts_with("o3")
        || model_low.starts_with("o4");
    let effective_max_tokens = if is_reasoning_model {
        max_tokens.max(32_000)
    } else {
        max_tokens
    };
    let body_json = if is_ollama {
        json!({
            "model": client.model,
            "stream": false,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_prompt }
            ]
        })
    } else {
        json!({
            "model": client.model,
            "temperature": 0.1,
            "max_tokens": effective_max_tokens,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_prompt }
            ]
        })
    };
    let payload = serde_json::to_vec(&body_json).map_err(|e| e.to_string())?;

    let (status, resp_body) = if let Some(rest) = raw.strip_prefix("unix://") {
        let (sock_path, req_path) = match rest.split_once('#') {
            Some((s, p)) if !p.trim().is_empty() => (s.trim(), p.trim()),
            _ => (rest.trim(), "/v1/chat/completions"),
        };
        if contains_header_control_chars(sock_path) || contains_header_control_chars(req_path) {
            return Err("unix chat socket/path must not contain CR, LF, or NUL bytes".into());
        }
        let mut stream = UnixStream::connect(sock_path)
            .map_err(|e| format!("connect unix `{sock_path}` failed: {e}"))?;
        let _ = stream.set_read_timeout(Some(client.timeout));
        let _ = stream.set_write_timeout(Some(client.timeout));
        let mut req = format!(
            "POST {req_path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
            payload.len()
        );
        if let Some(key) = &client.api_key {
            req.push_str(&format!("Authorization: Bearer {key}\r\n"));
        }
        req.push_str("\r\n");
        let mut wire = Vec::with_capacity(req.len() + payload.len());
        wire.extend_from_slice(req.as_bytes());
        wire.extend_from_slice(&payload);
        stream
            .write_all(&wire)
            .and_then(|_| stream.flush())
            .map_err(|e| format!("write unix chat HTTP request failed: {e}"))?;
        let mut raw_resp = Vec::new();
        stream
            .read_to_end(&mut raw_resp)
            .map_err(|e| format!("read unix chat HTTP response failed: {e}"))?;
        decode_http_response(&raw_resp)?
    } else if let Some(rest) = raw.strip_prefix("http://") {
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/v1/chat/completions"),
        };
        let (host, port) = parse_host_port(authority, 80)?;
        if contains_header_control_chars(&host) || contains_header_control_chars(path) {
            return Err("chat endpoint host/path must not contain CR, LF, or NUL bytes".into());
        }
        let host_header = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.clone()
        };
        let addr_str = format!("{host_header}:{port}");
        let addrs: Vec<SocketAddr> = addr_str
            .to_socket_addrs()
            .map_err(|e| format!("resolve `{addr_str}` failed: {e}"))?
            .collect();
        let addr = addrs
            .first()
            .copied()
            .ok_or_else(|| format!("no socket address resolved for `{addr_str}`"))?;
        let mut stream = TcpStream::connect_timeout(&addr, client.timeout)
            .map_err(|e| format!("connect `{addr}` failed: {e}"))?;
        let _ = stream.set_read_timeout(Some(client.timeout));
        let _ = stream.set_write_timeout(Some(client.timeout));
        let mut req = format!(
            "POST {path} HTTP/1.1\r\nHost: {host_header}:{port}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
            payload.len()
        );
        if let Some(key) = &client.api_key {
            req.push_str(&format!("Authorization: Bearer {key}\r\n"));
        }
        req.push_str("\r\n");
        let mut wire = Vec::with_capacity(req.len() + payload.len());
        wire.extend_from_slice(req.as_bytes());
        wire.extend_from_slice(&payload);
        stream
            .write_all(&wire)
            .and_then(|_| stream.flush())
            .map_err(|e| format!("write chat HTTP request failed: {e}"))?;
        let mut raw_resp = Vec::new();
        stream
            .read_to_end(&mut raw_resp)
            .map_err(|e| format!("read chat HTTP response failed: {e}"))?;
        decode_http_response(&raw_resp)?
    } else if raw.starts_with("https://") {
        post_https_via_curl_stdin(raw, client.api_key.as_deref(), &payload, client.timeout)?
    } else {
        return Err(format!("unsupported chat endpoint scheme `{raw}`"));
    };

    if !(200..300).contains(&status) {
        let preview: String = resp_body.chars().take(240).collect();
        return Err(format!("chat endpoint HTTP {status}: {preview}"));
    }
    extract_chat_content(&resp_body)
}

fn escape_curl_config_value(val: &str) -> String {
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

/// Execute an HTTPS POST using OS `curl --config -` so neither headers nor API keys ever appear
/// in `argv` / process listings, and redirects can never downgrade away from `https://`.
pub(crate) fn post_https_via_curl_stdin(
    url: &str,
    api_key: Option<&str>,
    payload: &[u8],
    timeout: Duration,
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
    let output = child
        .wait_with_output()
        .map_err(|e| format!("curl wait failed: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("curl HTTPS request failed: {}", stderr.trim()));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let Some((body, status_str)) = stdout.rsplit_once("\n__STET_HTTP_STATUS__:") else {
        return Err("missing HTTP status trailer from curl".into());
    };
    let status = status_str
        .trim()
        .parse::<u16>()
        .map_err(|_| format!("invalid curl HTTP status `{}`", status_str.trim()))?;
    Ok((status, body.to_owned()))
}

fn extract_chat_content(raw_body: &str) -> Result<String, String> {
    let parsed: Value =
        serde_json::from_str(raw_body).map_err(|e| format!("invalid chat JSON response: {e}"))?;
    if let Some(choices) = parsed.get("choices").and_then(Value::as_array) {
        if let Some(first) = choices.first() {
            if let Some(msg) = first.get("message") {
                if let Some(s) = msg.get("content").and_then(Value::as_str) {
                    return Ok(s.to_owned());
                }
                if let Some(parts) = msg.get("content").and_then(Value::as_array) {
                    let joined: String = parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("");
                    if !joined.trim().is_empty() {
                        return Ok(joined);
                    }
                }
            }
        }
    }
    if let Some(s) = parsed
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
    {
        return Ok(s.to_owned());
    }
    Err("chat response contained no assistant message.content".into())
}

// ---- Structured JSON Compiler Output Parsing & Batch Execution ------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledMemeSpec {
    pub label: String,
    pub formula: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledRelationSpec {
    pub target_id: String,
    pub arrow_type: ArrowType,
    pub rationale: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledMemeRelationSpec {
    pub source_meme: String,
    pub target_meme: String,
    pub arrow_type: ArrowType,
    pub rationale: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledBlockSpec {
    pub node_id: String,
    pub memes: Vec<CompiledMemeSpec>,
    pub relations: Vec<CompiledRelationSpec>,
    pub meme_relations: Vec<CompiledMemeRelationSpec>,
}

fn strip_json_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .strip_prefix("json")
            .or_else(|| rest.strip_prefix("JSON"))
            .unwrap_or(rest);
        if let Some(end) = after_lang.rfind("```") {
            return after_lang[..end].trim();
        }
    }
    trimmed
}

fn parse_meme_array(val: Option<&Value>) -> Vec<CompiledMemeSpec> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in arr {
        let (raw_label, raw_formula) = match entry {
            Value::String(s) => (Some(s.as_str()), None),
            Value::Object(map) => (
                map.get("label")
                    .or_else(|| map.get("meme"))
                    .and_then(Value::as_str),
                map.get("formula").and_then(Value::as_str),
            ),
            _ => (None, None),
        };
        let Some(lbl) = raw_label.and_then(normalize_meme_label) else {
            continue;
        };
        if !seen.insert(lbl.clone()) {
            continue;
        }
        let formula = raw_formula.and_then(|f| sanitize_meme_formula(f, &lbl));
        out.push(CompiledMemeSpec {
            label: lbl,
            formula,
        });
        if out.len() >= MAX_MEMES_PER_BLOCK {
            break;
        }
    }
    out
}

fn parse_relations_array(
    val: Option<&Value>,
    allowed_targets: &BTreeSet<String>,
) -> Vec<CompiledRelationSpec> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in arr {
        let Some(map) = entry.as_object() else {
            continue;
        };
        let Some(target_id) = map
            .get("target_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && allowed_targets.contains(*s))
        else {
            continue;
        };
        let Some(type_raw) = map.get("type").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        let arrow_type = match type_raw.to_ascii_lowercase().as_str() {
            "supports" => ArrowType::Supports,
            "contradicts" => ArrowType::Contradicts,
            "synthesizes" => ArrowType::Synthesizes,
            "abstracts" => ArrowType::Abstracts,
            "supersedes" => ArrowType::Supersedes,
            "aliases" => ArrowType::Aliases,
            _ => continue,
        };
        let Some(rationale) = map
            .get("rationale")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let dedup_key = format!("{target_id}:{}", arrow_type.as_str());
        if !seen.insert(dedup_key) {
            continue;
        }
        let clipped_rat: String = rationale.chars().take(240).collect();
        out.push(CompiledRelationSpec {
            target_id: target_id.to_owned(),
            arrow_type,
            rationale: clipped_rat,
        });
        if out.len() >= MAX_RELATIONS_PER_BLOCK {
            break;
        }
    }
    out
}

fn parse_meme_relations_array(val: Option<&Value>) -> Vec<CompiledMemeRelationSpec> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in arr {
        let Some(map) = entry.as_object() else {
            continue;
        };
        let Some(src_lbl) = map
            .get("source")
            .or_else(|| map.get("source_meme"))
            .or_else(|| map.get("from"))
            .and_then(Value::as_str)
            .and_then(normalize_meme_label)
        else {
            continue;
        };
        let Some(dst_lbl) = map
            .get("target")
            .or_else(|| map.get("target_meme"))
            .or_else(|| map.get("to"))
            .and_then(Value::as_str)
            .and_then(normalize_meme_label)
        else {
            continue;
        };
        if src_lbl == dst_lbl {
            continue;
        }
        let Some(type_raw) = map.get("type").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        let arrow_type = match type_raw.to_ascii_lowercase().as_str() {
            "supports" => ArrowType::Supports,
            "contradicts" => ArrowType::Contradicts,
            "synthesizes" => ArrowType::Synthesizes,
            "abstracts" => ArrowType::Abstracts,
            "supersedes" => ArrowType::Supersedes,
            "aliases" => ArrowType::Aliases,
            _ => continue,
        };
        let Some(rationale) = map
            .get("rationale")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let dedup_key = format!("{src_lbl}->{dst_lbl}:{}", arrow_type.as_str());
        if !seen.insert(dedup_key) {
            continue;
        }
        let clipped_rat: String = rationale.chars().take(240).collect();
        out.push(CompiledMemeRelationSpec {
            source_meme: src_lbl,
            target_meme: dst_lbl,
            arrow_type,
            rationale: clipped_rat,
        });
        if out.len() >= MAX_MEME_RELATIONS_PER_BLOCK {
            break;
        }
    }
    out
}

/// Parse constrained JSON output from the Ontology & Formula Compiler (`NO_OP` or `COMPILE`).
pub fn parse_compiler_json(
    raw_text: &str,
    valid_block_ids: &BTreeSet<String>,
    allowed_targets: &BTreeSet<String>,
) -> Option<Vec<CompiledBlockSpec>> {
    let cleaned = strip_json_fence(raw_text);
    if cleaned.is_empty() {
        return None;
    }
    let parsed: Value = serde_json::from_str(cleaned)
        .or_else(|_| {
            let start = cleaned.find('{').ok_or(())?;
            let end = cleaned.rfind('}').ok_or(())?;
            if end <= start {
                return Err(());
            }
            serde_json::from_str(&cleaned[start..=end]).map_err(|_| ())
        })
        .ok()?;

    let obj = parsed.as_object()?;
    let action = obj.get("action").and_then(Value::as_str)?;
    if action == "NO_OP" {
        return Some(Vec::new());
    }
    if action != "COMPILE" {
        return None;
    }

    if let Some(blocks) = obj.get("blocks").and_then(Value::as_array) {
        let mut out = Vec::new();
        for item in blocks {
            let Some(b_map) = item.as_object() else {
                continue;
            };
            let Some(nid) = b_map
                .get("node_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| valid_block_ids.contains(*id))
            else {
                continue;
            };
            let memes = parse_meme_array(b_map.get("memes"));
            let relations = parse_relations_array(b_map.get("relations"), allowed_targets);
            let meme_relations = parse_meme_relations_array(b_map.get("meme_relations"));
            if !memes.is_empty() || !relations.is_empty() || !meme_relations.is_empty() {
                out.push(CompiledBlockSpec {
                    node_id: nid.to_owned(),
                    memes,
                    relations,
                    meme_relations,
                });
            }
        }
        return Some(out);
    }

    if valid_block_ids.len() == 1 {
        let only_id = valid_block_ids.iter().next()?.clone();
        let memes = parse_meme_array(obj.get("memes"));
        let relations = parse_relations_array(obj.get("relations"), allowed_targets);
        let meme_relations = parse_meme_relations_array(obj.get("meme_relations"));
        if memes.is_empty() && relations.is_empty() && meme_relations.is_empty() {
            return Some(Vec::new());
        }
        return Some(vec![CompiledBlockSpec {
            node_id: only_id,
            memes,
            relations,
            meme_relations,
        }]);
    }
    Some(Vec::new())
}

fn compact_snippet(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let head: String = collapsed.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

fn compiler_stems(text: &str) -> BTreeSet<String> {
    text.chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .filter(|w| w.len() >= 4)
        .map(super::autowire::stem_word)
        .collect()
}

fn select_relevant_priors<'a>(
    chunk: &[(Node, String)],
    prior_pool: &'a [Node],
    batch_ids: &BTreeSet<String>,
    max_priors: usize,
) -> Vec<&'a Node> {
    let mut chunk_stems = BTreeSet::new();
    let mut chunk_parents = BTreeSet::new();
    for (n, _) in chunk {
        chunk_stems.extend(compiler_stems(&n.content));
        if let Some(pid) = &n.parent_id {
            chunk_parents.insert(pid.clone());
        } else {
            chunk_parents.insert(n.id.clone());
        }
    }

    let mut scored: Vec<(i64, usize, &'a Node)> = Vec::new();
    for (idx, cand) in prior_pool.iter().enumerate() {
        if batch_ids.contains(&cand.id) {
            continue;
        }
        let cand_root = cand.parent_id.as_deref().unwrap_or(&cand.id);
        let is_cross_doc = !chunk_parents.contains(cand_root);
        let is_root = cand.parent_id.is_none();
        let overlap = if chunk_stems.is_empty() {
            0usize
        } else {
            compiler_stems(&cand.content)
                .intersection(&chunk_stems)
                .count()
        };
        let mut score = (overlap as i64) * 10;
        if is_cross_doc && overlap > 0 {
            score += 25;
        }
        if is_root && overlap > 0 {
            score += 15;
        }
        scored.push((score, idx, cand));
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    let mut selected = Vec::with_capacity(max_priors);
    let mut per_doc_counts: BTreeMap<String, usize> = BTreeMap::new();
    for (_, _, cand) in &scored {
        let root_key = cand.parent_id.as_deref().unwrap_or(&cand.id).to_owned();
        let count = per_doc_counts.entry(root_key).or_insert(0);
        if *count >= 3 {
            continue;
        }
        *count += 1;
        selected.push(*cand);
        if selected.len() >= max_priors {
            break;
        }
    }
    selected
}

#[derive(Default)]
pub(crate) struct LlmCompileSummary {
    pub compiled_nodes: usize,
    pub batches: usize,
    pub minted_memes: usize,
    pub created_arrows: usize,
    pub model: Option<String>,
    pub skipped_reason: Option<String>,
}

impl Vault {
    /// Inspect the stored 4-slot model routing configuration and effective resolved routes.
    pub fn get_model_routing(&self) -> Result<ModelRoutingOverview, StoreError> {
        let config = self.read_only(load_model_routing_in_conn)?;
        let effective = resolve_effective_routing(&config);
        Ok(ModelRoutingOverview { config, effective })
    }

    /// Update one or more role slots in `vault_meta['model_routing']`.
    pub fn set_model_routing(
        &self,
        request: SetModelRoutingRequest,
    ) -> Result<ModelRoutingOverview, StoreError> {
        let clear_roles = request.clear_roles;
        let next_gate = request
            .gate
            .as_ref()
            .map(|s| s.sanitize(ModelRole::Gate))
            .transpose()?;
        let next_compile = request
            .compile
            .as_ref()
            .map(|s| s.sanitize(ModelRole::Compile))
            .transpose()?;
        let next_audit = request
            .audit
            .as_ref()
            .map(|s| s.sanitize(ModelRole::Audit))
            .transpose()?;
        let next_draft = request
            .draft
            .as_ref()
            .map(|s| s.sanitize(ModelRole::Draft))
            .transpose()?;
        let next_embed = request
            .embed
            .as_ref()
            .map(|s| s.sanitize(ModelRole::Embed))
            .transpose()?;
        let next_code_embed = request
            .code_embed
            .as_ref()
            .map(|s| s.sanitize(ModelRole::CodeEmbed))
            .transpose()?;
        let allow_fallback = request.allow_chat_fallback_for_draft;

        let config = self.writer.write_value(move |tx| {
            let mut cfg = load_model_routing_in_conn(tx)?;
            for r in &clear_roles {
                *cfg.slot_mut(*r) = ModelRoleSlot::default();
            }
            if let Some(slot) = next_gate {
                cfg.gate = slot;
            }
            if let Some(slot) = next_compile {
                cfg.compile = slot;
            }
            if let Some(slot) = next_audit {
                cfg.audit = slot;
            }
            if let Some(slot) = next_draft {
                cfg.draft = slot;
            }
            if let Some(slot) = next_embed {
                cfg.embed = slot;
            }
            if let Some(slot) = next_code_embed {
                cfg.code_embed = slot;
            }
            if let Some(flag) = allow_fallback {
                cfg.allow_chat_fallback_for_draft = flag;
            }
            save_model_routing_in_tx(tx, &cfg)?;
            Ok(cfg)
        })?;

        self.embedder.sync_from_routing(&config);
        let effective = resolve_effective_routing(&config);
        Ok(ModelRoutingOverview { config, effective })
    }

    pub(crate) fn run_llm_ontology_pass(
        &self,
        limit: usize,
        dry_run: bool,
        force: bool,
    ) -> Result<LlmCompileSummary, StoreError> {
        let routing = self.read_only(load_model_routing_in_conn)?;
        let Some(client) = HttpChatEndpoint::resolve_for_compile(&routing)? else {
            return Ok(LlmCompileSummary {
                skipped_reason: Some("no_compile_endpoint_configured".into()),
                ..LlmCompileSummary::default()
            });
        };

        let clean_model = normalize_optional_model_id(Some(&client.model))?
            .unwrap_or_else(|| client.model.clone());
        let bot_label = derived_bot_label("stet-mcp", Some(&clean_model))?;

        // Ensure `v8_compile_meta` exists before scanning pending nodes.
        self.writer
            .write_value(|tx| ensure_compile_meta_table(tx))?;

        let max_items = limit.clamp(1, 200);
        let model_for_scan = clean_model.clone();

        let (pending_nodes, existing_memes, prior_pool, root_titles) =
            self.read_only(move |conn| {
                // Fail-closed `vault_only` & quarantine boundary: never transmit `vault_only`,
                // pruned, off-the-record, reply-pruned, or quarantined `context_only` assistant
                // nodes over any HTTP compiler socket.
                let readable_pred = super::retrieval::READABLE_PREDICATE;
                let not_quarantined_pred =
                    super::retrieval::NOT_QUARANTINED_CONTEXT_ASSISTANT_PREDICATE;
                let sql = format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     LEFT JOIN v8_compile_meta cm ON cm.node_id = n.id \
                     WHERE {readable_pred} \
                       AND {not_quarantined_pred} \
                       AND n.kind IN ('block','turn_user','turn_assistant') \
                       AND length(trim(n.content)) >= 32 \
                       AND (n.parent_id IS NULL OR NOT EXISTS ( \
                            SELECT 1 FROM nodes p \
                            WHERE p.id = n.parent_id \
                              AND (COALESCE(json_extract(p.meta_json, '$.ui_state'), '') = 'pruned' \
                                OR COALESCE(json_extract(p.local_meta_json, '$.ui_state'), '') = 'pruned' \
                                OR COALESCE(json_extract(p.local_meta_json, '$.off_the_record'), 0) <> 0 \
                                OR EXISTS ( \
                                  SELECT 1 FROM arrows pa \
                                  WHERE pa.source_id = p.id AND pa.role = 'causal' \
                                    AND pa.type = 'replies_to' AND pa.status = 'pruned' \
                                    AND (pa.author_pubkey = p.author_pubkey \
                                         OR pa.author_pubkey IN (SELECT pubkey FROM actors WHERE author_role = 'human')) \
                                )) \
                       )) \
                     ORDER BY n.created_at ASC, n.id ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], row_to_node)?;
                let mut raw_candidates: Vec<(Node, String)> = Vec::new();
                let mut priors = Vec::new();
                let mut titles: BTreeMap<String, String> = BTreeMap::new();
                for row in rows {
                    let node = row?;
                    if node.parent_id.is_none() {
                        if let Ok(Value::Object(lm)) =
                            serde_json::from_str::<Value>(&node.local_meta_json)
                        {
                            if let Some(t) = lm
                                .get("title")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                titles.insert(node.id.clone(), t.to_owned());
                            }
                        }
                    }
                    let trimmed = node.content.trim();
                    if trimmed.starts_with("---") && trimmed.ends_with("---") {
                        continue;
                    }
                    let root_id = node.parent_id.as_deref().unwrap_or(&node.id);
                    if titles.get(root_id).is_some_and(|t| {
                        let low = t.to_ascii_lowercase();
                        low == "index" || low.ends_with("— index") || low.ends_with("- index")
                    }) {
                        continue;
                    }
                    let chash = sha256_hex(node.content.as_bytes());
                    let up_to_date = if force {
                        false
                    } else {
                        let already: Option<(String, String)> = conn
                            .query_row(
                                "SELECT model, content_hash FROM v8_compile_meta WHERE node_id = ?1",
                                params![node.id],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )
                            .optional()?;
                        already
                            .as_ref()
                            .is_some_and(|(m, h)| m == &model_for_scan && h == &chash)
                    };
                    priors.push(node.clone());
                    if !up_to_date {
                        raw_candidates.push((node, chash));
                    }
                }

                // Group pending blocks by root document (preferring substantive >= 120-char prose
                // argument paragraphs ahead of short headings) and interleave round-robin across
                // documents so `--limit N` samples across the entire corpus evenly.
                let mut by_doc: BTreeMap<String, Vec<(Node, String)>> = BTreeMap::new();
                let mut doc_order: Vec<String> = Vec::new();
                for (node, chash) in raw_candidates {
                    let rid = node.parent_id.clone().unwrap_or_else(|| node.id.clone());
                    if !by_doc.contains_key(&rid) {
                        doc_order.push(rid.clone());
                    }
                    by_doc.entry(rid).or_default().push((node, chash));
                }
                for list in by_doc.values_mut() {
                    list.sort_by_key(|(n, _)| {
                        let t = n.content.trim();
                        let is_heading = t.starts_with('#');
                        let is_substantive =
                            is_substantive_prose_block(t) && t.chars().count() >= 140;
                        (!is_substantive, is_heading, n.created_at)
                    });
                }
                let mut pending = Vec::with_capacity(max_items.min(priors.len()));
                let mut round = 0usize;
                loop {
                    let mut progressed = false;
                    for rid in &doc_order {
                        if let Some(list) = by_doc.get(rid) {
                            if let Some(item) = list.get(round) {
                                pending.push(item.clone());
                                progressed = true;
                                if pending.len() >= max_items {
                                    break;
                                }
                            }
                        }
                    }
                    if !progressed || pending.len() >= max_items {
                        break;
                    }
                    round += 1;
                }

                let meme_sql = format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     LEFT JOIN ( \
                       SELECT target_id AS mid, count(*) AS cnt FROM arrows \
                       WHERE role = 'associative' AND status <> 'pruned' AND valid_until IS NULL \
                       GROUP BY target_id \
                     ) ac ON ac.mid = n.id \
                     WHERE n.kind = 'meme' AND {readable_pred} \
                     ORDER BY COALESCE(ac.cnt, 0) DESC, n.created_at ASC, n.id ASC LIMIT 96"
                );
                let mut m_stmt = conn.prepare(&meme_sql)?;
                let m_rows = m_stmt.query_map([], row_to_node)?;
                let mut memes = Vec::new();
                for mr in m_rows {
                    let m = mr?;
                    memes.push((m.content.clone(), extract_meme_formula(&m)));
                }

                Ok((pending, memes, priors, titles))
            })?;

        if pending_nodes.is_empty() || dry_run {
            return Ok(LlmCompileSummary {
                compiled_nodes: 0,
                batches: 0,
                minted_memes: 0,
                created_arrows: 0,
                model: Some(clean_model),
                skipped_reason: if dry_run {
                    Some("dry_run".into())
                } else {
                    None
                },
            });
        }

        let mut summary = LlmCompileSummary {
            model: Some(clean_model.clone()),
            ..LlmCompileSummary::default()
        };
        let mut live_memes: Vec<(String, Option<String>)> = existing_memes;

        let all_chunks: Vec<&[(Node, String)]> =
            pending_nodes.chunks(COMPILER_BATCH_SIZE).collect();

        for wave in all_chunks.chunks(COMPILER_CONCURRENCY) {
            struct PreparedBatch {
                batch_ids: BTreeSet<String>,
                allowed_targets: BTreeSet<String>,
                chunk_meta: Vec<(String, String)>,
                system: String,
                user: String,
            }

            let memes_prompt = if live_memes.is_empty() {
                "(none yet)".to_owned()
            } else {
                live_memes
                    .iter()
                    .take(80)
                    .map(|(lbl, form)| match form {
                        Some(f) => format!("{lbl} [formula: {f}]"),
                        None => lbl.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            let doc_label = |n: &Node| -> String {
                let rid = n.parent_id.as_deref().unwrap_or(&n.id);
                root_titles
                    .get(rid)
                    .map(|t| format!(" essay=\"{}\"", compact_snippet(t, 56)))
                    .unwrap_or_default()
            };

            let system = [
                "You are the Stet v8 Ontological Graph & Formula Compiler.",
                "For each substantive block/turn, extract:",
                "1. `memes`: 1 to 3 concise lowercase theoretical concepts, mechanisms, claims, or structural patterns INSIDE the prose (NEVER emit essay/book titles or filenames as memes; reuse existing concept labels verbatim when applicable), with an optional 1-line `formula` capturing the repeatable relational invariant across domains.",
                "2. `meme_relations`: directed concept-to-concept ontological edges (`source -> target`) between specific meme concepts whenever the prose argues or demonstrates a conceptual move:",
                "   - `supersedes`: concept `source` replaces, refines, or retires an earlier/flawed concept `target`",
                "   - `contradicts`: concept `source` falsifies, refutes, or stands in structural tension with concept `target`",
                "   - `abstracts`: concept `source` extracts a higher-level invariant or law generalizing concept `target`",
                "   - `synthesizes`: concept `source` unifies or reconciles concept `target` with a complementary pole",
                "   - `supports`: concept `source` supplies formalization, mechanism, or evidence for concept `target`",
                "3. `relations`: optional block-to-block relations (`node_id -> target_id`) to listed candidate prior nodes.",
                "Skip purely operational/mechanical text.",
                "Return raw JSON only (no markdown fences) in one of these exact shapes:",
                "{\"action\":\"NO_OP\",\"reason\":\"...\"}",
                "{\"action\":\"COMPILE\",\"blocks\":[{\"node_id\":\"<exact node_id>\",\"memes\":[{\"label\":\"<concept>\",\"formula\":\"<optional 1-line invariant template>\"}],\"meme_relations\":[{\"source\":\"<concept x>\",\"target\":\"<concept y>\",\"type\":\"supersedes\"|\"contradicts\"|\"abstracts\"|\"synthesizes\"|\"supports\",\"rationale\":\"<one concise sentence>\"}],\"relations\":[{\"target_id\":\"<exact candidate or target node_id>\",\"type\":\"supersedes\"|\"contradicts\"|\"synthesizes\"|\"abstracts\"|\"supports\"|\"aliases\",\"rationale\":\"<one concise sentence>\"}]}]}",
            ]
            .join("\n");

            let prepared: Vec<PreparedBatch> = wave
                .iter()
                .map(|chunk| {
                    let batch_ids: BTreeSet<String> =
                        chunk.iter().map(|(n, _)| n.id.clone()).collect();
                    let candidate_priors: Vec<&Node> =
                        select_relevant_priors(chunk, &prior_pool, &batch_ids, 14);
                    let mut allowed_targets: BTreeSet<String> =
                        candidate_priors.iter().map(|n| n.id.clone()).collect();
                    allowed_targets.extend(batch_ids.iter().cloned());
                    let priors_prompt = if candidate_priors.is_empty() {
                        "Candidate prior nodes: (none)".to_owned()
                    } else {
                        format!(
                            "Candidate prior nodes:\n{}",
                            candidate_priors
                                .iter()
                                .map(|n| format!(
                                    "- {} ({}{}): {}",
                                    n.id,
                                    n.kind.as_str(),
                                    doc_label(n),
                                    compact_snippet(&n.content, 190)
                                ))
                                .collect::<Vec<_>>()
                                .join("\n")
                        )
                    };
                    let blocks_prompt = chunk
                        .iter()
                        .map(|(n, _)| {
                            format!(
                                "[node_id={} kind={}{}]\n{}",
                                n.id,
                                n.kind.as_str(),
                                doc_label(n),
                                compact_snippet(&n.content, 650)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    let user = format!(
                        "Existing meme hubs: {memes_prompt}\n\n{priors_prompt}\n\nTarget nodes:\n{blocks_prompt}\n\nReturn raw JSON only."
                    );
                    let chunk_meta: Vec<(String, String)> = chunk
                        .iter()
                        .map(|(n, chash)| (n.id.clone(), chash.clone()))
                        .collect();
                    PreparedBatch {
                        batch_ids,
                        allowed_targets,
                        chunk_meta,
                        system: system.clone(),
                        user,
                    }
                })
                .collect();

            summary.batches += prepared.len();
            let replies: Vec<Result<String, String>> = if prepared.len() == 1 {
                vec![call_chat_completion(
                    &client,
                    &prepared[0].system,
                    &prepared[0].user,
                    DEFAULT_COMPILER_MAX_TOKENS,
                )]
            } else {
                std::thread::scope(|s| {
                    let handles: Vec<_> = prepared
                        .iter()
                        .map(|pb| {
                            let c = &client;
                            s.spawn(move || {
                                call_chat_completion(
                                    c,
                                    &pb.system,
                                    &pb.user,
                                    DEFAULT_COMPILER_MAX_TOKENS,
                                )
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| {
                            h.join()
                                .unwrap_or_else(|_| Err("compiler worker panicked".into()))
                        })
                        .collect()
                })
            };

            for (pb, reply_res) in prepared.into_iter().zip(replies) {
                let raw_reply = reply_res.map_err(|e| {
                    StoreError::InvalidInput(format!("compile LLM call failed: {e}"))
                })?;
                let Some(compiled_blocks) =
                    parse_compiler_json(&raw_reply, &pb.batch_ids, &pb.allowed_targets)
                else {
                    continue;
                };

                for b in &compiled_blocks {
                    for m in &b.memes {
                        if let Some((_, existing_f)) =
                            live_memes.iter_mut().find(|(lbl, _)| lbl == &m.label)
                        {
                            if existing_f.is_none() && m.formula.is_some() {
                                *existing_f = m.formula.clone();
                            }
                        } else {
                            live_memes.push((m.label.clone(), m.formula.clone()));
                        }
                    }
                    for mr in &b.meme_relations {
                        if !live_memes.iter().any(|(lbl, _)| lbl == &mr.source_meme) {
                            live_memes.push((mr.source_meme.clone(), None));
                        }
                        if !live_memes.iter().any(|(lbl, _)| lbl == &mr.target_meme) {
                            live_memes.push((mr.target_meme.clone(), None));
                        }
                    }
                }

                let chunk_len = pb.chunk_meta.len();
                let chunk_meta = pb.chunk_meta;
                let bot_lbl = bot_label.clone();
                let model_tag = clean_model.clone();

                let (minted, arrows_created) = self.writer.write_value(move |tx| {
                    ensure_compile_meta_table(tx)?;
                    let now = now_ms();
                    let bot = ensure_derived_actor_in_tx(tx, AuthorRole::Bot, &bot_lbl)?;
                    let mut minted_count = 0usize;
                    let mut arrow_count = 0usize;
                    let mut compiled_set = BTreeSet::new();

                    let resolve_canonical_meme_id =
                        |tx: &Transaction<'_>, meme_id: &str| -> Result<String, StoreError> {
                            Ok(tx
                                .query_row(
                                    "SELECT target_id FROM arrows \
                                     WHERE source_id = ?1 AND role = 'associative' AND type = 'aliases' \
                                       AND status = 'canon' AND valid_until IS NULL \
                                     ORDER BY created_at, id LIMIT 1",
                                    params![meme_id],
                                    |r| r.get(0),
                                )
                                .optional()?
                                .unwrap_or_else(|| meme_id.to_owned()))
                        };

                    let ensure_block_tag = |tx: &Transaction<'_>,
                                            block_id: &str,
                                            meme_id: &str,
                                            meme_content: &str,
                                            bot_pubkey: &str,
                                            arrow_count: &mut usize|
                     -> Result<(), StoreError> {
                        if node_is_vault_only_in_tx(tx, block_id)? {
                            return Ok(());
                        }
                        let canon_mid = resolve_canonical_meme_id(tx, meme_id)?;
                        if node_is_vault_only_in_tx(tx, &canon_mid)? {
                            return Ok(());
                        }
                        let existing_tag: Option<String> = tx
                            .query_row(
                                "SELECT id FROM arrows \
                                 WHERE source_id = ?1 AND target_id = ?2 \
                                   AND role = 'associative' AND type = 'tagged_with' \
                                   AND status <> 'pruned' AND valid_until IS NULL \
                                 LIMIT 1",
                                params![block_id, canon_mid],
                                |r| r.get(0),
                            )
                            .optional()?;
                        let aid = match existing_tag {
                            Some(id) => id,
                            None => {
                                *arrow_count += 1;
                                insert_arrow_returning_id_in_tx(
                                    tx,
                                    &NewArrow {
                                        id: String::new(),
                                        source_id: block_id.to_owned(),
                                        target_id: canon_mid,
                                        role: ArrowRole::Associative,
                                        arrow_type: ArrowType::TaggedWith,
                                        author_pubkey: bot_pubkey.to_owned(),
                                        status: ArrowStatus::Proposed,
                                        rationale: Some(format!(
                                            "Compiled concept #{meme_content}"
                                        )),
                                        meta_json: None,
                                        valid_from: now,
                                        valid_until: None,
                                        created_at: now,
                                    },
                                )?
                            }
                        };
                        upsert_witness_if_source_node_in_tx(tx, block_id, &aid, true, now)?;
                        Ok(())
                    };

                    for block in &compiled_blocks {
                        if node_is_vault_only_in_tx(tx, &block.node_id)? {
                            continue;
                        }
                        compiled_set.insert(block.node_id.clone());
                        for meme_spec in &block.memes {
                            if meme_label_collides_with_vault_only_in_tx(tx, &meme_spec.label)? {
                                continue;
                            }
                            let outcome = match ensure_meme_with_formula_in_tx(
                                tx,
                                &meme_spec.label,
                                false,
                                meme_spec.formula.as_deref(),
                                now,
                            ) {
                                Ok(o) => o,
                                Err(StoreError::VaultOnly(_)) => continue,
                                Err(e) => return Err(e),
                            };
                            if node_is_vault_only_in_tx(tx, &outcome.node.id)? {
                                continue;
                            }
                            if !outcome.reused {
                                minted_count += 1;
                            }
                            ensure_block_tag(
                                tx,
                                &block.node_id,
                                &outcome.node.id,
                                &outcome.node.content,
                                &bot.pubkey,
                                &mut arrow_count,
                            )?;
                        }

                        // First-class `#meme_X --[epistemic]--> #meme_Y` concept arrows witnessed by `block.node_id`!
                        for mrel in &block.meme_relations {
                            if meme_label_collides_with_vault_only_in_tx(tx, &mrel.source_meme)?
                                || meme_label_collides_with_vault_only_in_tx(tx, &mrel.target_meme)?
                            {
                                continue;
                            }
                            let src_out = match ensure_meme_with_formula_in_tx(
                                tx,
                                &mrel.source_meme,
                                false,
                                None,
                                now,
                            ) {
                                Ok(o) => o,
                                Err(StoreError::VaultOnly(_)) => continue,
                                Err(e) => return Err(e),
                            };
                            if node_is_vault_only_in_tx(tx, &src_out.node.id)? {
                                continue;
                            }
                            let dst_out = match ensure_meme_with_formula_in_tx(
                                tx,
                                &mrel.target_meme,
                                false,
                                None,
                                now,
                            ) {
                                Ok(o) => o,
                                Err(StoreError::VaultOnly(_)) => continue,
                                Err(e) => return Err(e),
                            };
                            if node_is_vault_only_in_tx(tx, &dst_out.node.id)? {
                                continue;
                            }
                            if !src_out.reused {
                                minted_count += 1;
                            }
                            if !dst_out.reused {
                                minted_count += 1;
                            }
                            ensure_block_tag(
                                tx,
                                &block.node_id,
                                &src_out.node.id,
                                &src_out.node.content,
                                &bot.pubkey,
                                &mut arrow_count,
                            )?;
                            ensure_block_tag(
                                tx,
                                &block.node_id,
                                &dst_out.node.id,
                                &dst_out.node.content,
                                &bot.pubkey,
                                &mut arrow_count,
                            )?;

                            let src_id = resolve_canonical_meme_id(tx, &src_out.node.id)?;
                            let dst_id = resolve_canonical_meme_id(tx, &dst_out.node.id)?;
                            if src_id == dst_id
                                || node_is_vault_only_in_tx(tx, &src_id)?
                                || node_is_vault_only_in_tx(tx, &dst_id)?
                            {
                                continue;
                            }
                            let existing_mrel: Option<String> = tx
                                .query_row(
                                    "SELECT id FROM arrows \
                                     WHERE source_id = ?1 AND target_id = ?2 \
                                       AND role = 'associative' AND type = ?3 \
                                       AND status <> 'pruned' AND valid_until IS NULL \
                                     LIMIT 1",
                                    params![src_id, dst_id, mrel.arrow_type.as_str()],
                                    |r| r.get(0),
                                )
                                .optional()?;
                            let maid = match existing_mrel {
                                Some(id) => id,
                                None => {
                                    let cand = NewArrow {
                                        id: String::new(),
                                        source_id: src_id,
                                        target_id: dst_id,
                                        role: ArrowRole::Associative,
                                        arrow_type: mrel.arrow_type.clone(),
                                        author_pubkey: bot.pubkey.clone(),
                                        status: ArrowStatus::Proposed,
                                        rationale: Some(mrel.rationale.clone()),
                                        meta_json: None,
                                        valid_from: now,
                                        valid_until: None,
                                        created_at: now,
                                    };
                                    let merged = super::merge_meta(
                                        json!({ "rationale": mrel.rationale }),
                                        None,
                                    )?;
                                    let expected_id =
                                        super::signing::compute_arrow_id(&cand, &merged);
                                    if super::arrow_in_tx(tx, &expected_id)?.is_some() {
                                        expected_id
                                    } else {
                                        arrow_count += 1;
                                        insert_arrow_returning_id_in_tx(tx, &cand)?
                                    }
                                }
                            };
                            upsert_witness_if_source_node_in_tx(
                                tx,
                                &block.node_id,
                                &maid,
                                true,
                                now,
                            )?;
                        }

                        for rel in &block.relations {
                            if rel.target_id == block.node_id
                                || node_is_vault_only_in_tx(tx, &rel.target_id)?
                            {
                                continue;
                            }
                            let existing_rel: Option<String> = tx
                                .query_row(
                                    "SELECT id FROM arrows \
                                     WHERE source_id = ?1 AND target_id = ?2 \
                                       AND role = 'associative' AND type = ?3 \
                                       AND status <> 'pruned' AND valid_until IS NULL \
                                     LIMIT 1",
                                    params![block.node_id, rel.target_id, rel.arrow_type.as_str()],
                                    |r| r.get(0),
                                )
                                .optional()?;
                            let aid = match existing_rel {
                                Some(id) => id,
                                None => {
                                    let cand = NewArrow {
                                        id: String::new(),
                                        source_id: block.node_id.clone(),
                                        target_id: rel.target_id.clone(),
                                        role: ArrowRole::Associative,
                                        arrow_type: rel.arrow_type.clone(),
                                        author_pubkey: bot.pubkey.clone(),
                                        status: ArrowStatus::Proposed,
                                        rationale: Some(rel.rationale.clone()),
                                        meta_json: None,
                                        valid_from: now,
                                        valid_until: None,
                                        created_at: now,
                                    };
                                    let merged = super::merge_meta(
                                        json!({ "rationale": rel.rationale }),
                                        None,
                                    )?;
                                    let expected_id =
                                        super::signing::compute_arrow_id(&cand, &merged);
                                    if super::arrow_in_tx(tx, &expected_id)?.is_some() {
                                        expected_id
                                    } else {
                                        arrow_count += 1;
                                        insert_arrow_returning_id_in_tx(tx, &cand)?
                                    }
                                }
                            };
                            upsert_witness_if_source_node_in_tx(
                                tx,
                                &block.node_id,
                                &aid,
                                true,
                                now,
                            )?;
                        }
                    }

                    for (nid, chash) in &chunk_meta {
                        let act = if compiled_set.contains(nid) {
                            "COMPILE"
                        } else {
                            "NO_OP"
                        };
                        tx.execute(
                            "INSERT INTO v8_compile_meta(node_id, model, content_hash, action, updated_at) \
                             VALUES (?1, ?2, ?3, ?4, ?5) \
                             ON CONFLICT(node_id) DO UPDATE SET \
                               model = excluded.model, \
                               content_hash = excluded.content_hash, \
                               action = excluded.action, \
                               updated_at = excluded.updated_at",
                            params![nid, model_tag, chash, act, now],
                        )?;
                    }

                    Ok((minted_count, arrow_count))
                })?;

                summary.compiled_nodes += chunk_len;
                summary.minted_memes += minted;
                summary.created_arrows += arrows_created;
            }
        }

        Ok(summary)
    }

    /// Synthesize quote-grounded `#meme` definitions, 1-to-1 direct-quote AI translations,
    /// distinctive structural formulas, and cross-register equivalent-formulation (`aliases`)
    /// arrows across readable non-`vault_only` body prose.
    pub(crate) fn run_meme_synthesis_pass(
        &self,
        limit: usize,
        dry_run: bool,
        force: bool,
    ) -> Result<MemeSynthesisSummary, StoreError> {
        let routing = self.read_only(load_model_routing_in_conn)?;
        let Some(client) = HttpChatEndpoint::resolve_for_compile(&routing)? else {
            return Ok(MemeSynthesisSummary {
                skipped_reason: Some("no_compile_endpoint_configured".into()),
                ..MemeSynthesisSummary::default()
            });
        };

        let clean_model = normalize_optional_model_id(Some(&client.model))?
            .unwrap_or_else(|| client.model.clone());
        let bot_label = derived_bot_label("stet-mcp", Some(&clean_model))?;

        self.writer
            .write_value(|tx| ensure_compile_meta_table(tx))?;

        let max_memes = limit.clamp(1, 250);
        let model_for_scan = clean_model.clone();

        struct MemeCandidateInput {
            meme: Node,
            existing_formula: Option<String>,
            quotes: Vec<HarvestedQuote>,
            content_hash: String,
        }

        #[derive(Clone)]
        struct HarvestedQuote {
            block_id: String,
            essay_title: String,
            full_text: String,
        }

        let (pending_memes, all_meme_labels, label_to_id) = self.read_only(move |conn| {
            let readable_pred = super::retrieval::READABLE_PREDICATE;

            // 1. Load all readable unpruned `#meme` nodes.
            let meme_sql = format!(
                "SELECT {NODE_COLUMNS} FROM nodes n \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE n.kind = 'meme' AND {readable_pred} \
                 ORDER BY n.created_at ASC, n.id ASC"
            );
            let mut m_stmt = conn.prepare(&meme_sql)?;
            let memes: Vec<Node> = m_stmt
                .query_map([], row_to_node)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if memes.is_empty() {
                return Ok((Vec::new(), Vec::new(), BTreeMap::new()));
            }

            let meme_id_set: BTreeSet<String> = memes.iter().map(|m| m.id.clone()).collect();
            let mut lbl_to_id: BTreeMap<String, String> = BTreeMap::new();
            for m in &memes {
                lbl_to_id
                    .entry(m.content.trim().to_lowercase())
                    .or_insert_with(|| m.id.clone());
            }

            // 2. Load readable non-`vault_only` blocks & root essay titles.
            let blk_sql = format!(
                "SELECT {NODE_COLUMNS} FROM nodes n \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE {readable_pred} \
                   AND n.kind IN ('block','turn_user') \
                   AND (n.parent_id IS NULL OR NOT EXISTS ( \
                        SELECT 1 FROM nodes p \
                        WHERE p.id = n.parent_id \
                          AND (COALESCE(json_extract(p.meta_json, '$.ui_state'), '') = 'pruned' \
                            OR COALESCE(json_extract(p.local_meta_json, '$.ui_state'), '') = 'pruned' \
                            OR COALESCE(json_extract(p.local_meta_json, '$.off_the_record'), 0) <> 0 \
                            OR EXISTS ( \
                              SELECT 1 FROM arrows pa \
                              WHERE pa.source_id = p.id AND pa.role = 'causal' \
                                AND pa.type = 'replies_to' AND pa.status = 'pruned' \
                                AND (pa.author_pubkey = p.author_pubkey \
                                     OR pa.author_pubkey IN (SELECT pubkey FROM actors WHERE author_role = 'human')) \
                            )) \
                   )) \
                 ORDER BY n.created_at ASC, n.id ASC"
            );
            let mut b_stmt = conn.prepare(&blk_sql)?;
            let all_blocks: Vec<Node> = b_stmt
                .query_map([], row_to_node)?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            let mut root_titles: BTreeMap<String, String> = BTreeMap::new();
            let mut index_roots: BTreeSet<String> = BTreeSet::new();
            for b in &all_blocks {
                if b.parent_id.is_none() {
                    if let Ok(Value::Object(lm)) = serde_json::from_str::<Value>(&b.local_meta_json)
                    {
                        if let Some(t) = lm
                            .get("title")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            let low = t.to_ascii_lowercase();
                            if low == "index"
                                || low.ends_with("— index")
                                || low.ends_with("- index")
                            {
                                index_roots.insert(b.id.clone());
                            }
                            root_titles.insert(b.id.clone(), t.to_owned());
                        }
                    }
                }
            }

            let mut body_blocks: Vec<IndexedBodyBlock> = Vec::new();
            let mut body_idx_by_id: BTreeMap<String, usize> = BTreeMap::new();
            let mut block_root_by_id: BTreeMap<String, String> = BTreeMap::new();
            for b in &all_blocks {
                let rid = b.parent_id.clone().unwrap_or_else(|| b.id.clone());
                block_root_by_id.insert(b.id.clone(), rid.clone());
                if index_roots.contains(&rid) || !is_substantive_prose_block(&b.content) {
                    continue;
                }
                let essay_title = root_titles
                    .get(&rid)
                    .cloned()
                    .unwrap_or_else(|| "Untitled Essay".to_owned());
                let idx = body_blocks.len();
                body_idx_by_id.insert(b.id.clone(), idx);
                let lower = b.content.to_lowercase();
                let stems = meaningful_stems(&b.content);
                body_blocks.push(IndexedBodyBlock {
                    id: b.id.clone(),
                    root_id: rid,
                    essay_title,
                    content: b.content.clone(),
                    lower,
                    stems,
                });
            }

            // 3. Collect direct `tagged_with` and `#meme -> #meme` `arrow_witnesses` links.
            let mut meme_dag_degree: BTreeMap<String, usize> = BTreeMap::new();
            let mut direct_blocks_by_meme: BTreeMap<String, Vec<(u8, String)>> = BTreeMap::new();
            let mut essays_by_meme: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

            {
                let mut a_stmt = conn.prepare(
                    "SELECT id, source_id, target_id, type FROM arrows \
                     WHERE role = 'associative' AND status <> 'pruned' AND valid_until IS NULL",
                )?;
                let mut meme_arrow_endpoints: BTreeMap<String, (String, String)> = BTreeMap::new();
                let rows = a_stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })?;
                for row in rows {
                    let (aid, src, dst, ty) = row?;
                    if ty == "tagged_with" && meme_id_set.contains(&dst) {
                        if let Some(rid) = block_root_by_id.get(&src) {
                            if !index_roots.contains(rid) {
                                essays_by_meme
                                    .entry(dst.clone())
                                    .or_default()
                                    .insert(rid.clone());
                            }
                        }
                        if body_idx_by_id.contains_key(&src) {
                            direct_blocks_by_meme.entry(dst).or_default().push((1, src));
                        }
                    } else if ty != "tagged_with"
                        && ty != "aliases"
                        && meme_id_set.contains(&src)
                        && meme_id_set.contains(&dst)
                    {
                        *meme_dag_degree.entry(src.clone()).or_insert(0) += 1;
                        *meme_dag_degree.entry(dst.clone()).or_insert(0) += 1;
                        meme_arrow_endpoints.insert(aid, (src, dst));
                    }
                }

                // Pull witness blocks directly anchoring `#meme -> #meme` epistemic arrows (priority 0!).
                let mut w_stmt = conn.prepare(
                    "SELECT content_node_id, arrow_id FROM arrow_witnesses WHERE survived = 1",
                )?;
                let w_rows = w_stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                for row in w_rows {
                    let (blk_id, aid) = row?;
                    if let Some((src_m, dst_m)) = meme_arrow_endpoints.get(&aid) {
                        if let Some(rid) = block_root_by_id.get(&blk_id) {
                            if !index_roots.contains(rid) {
                                essays_by_meme
                                    .entry(src_m.clone())
                                    .or_default()
                                    .insert(rid.clone());
                                essays_by_meme
                                    .entry(dst_m.clone())
                                    .or_default()
                                    .insert(rid.clone());
                            }
                        }
                        if body_idx_by_id.contains_key(&blk_id) {
                            direct_blocks_by_meme
                                .entry(src_m.clone())
                                .or_default()
                                .push((0, blk_id.clone()));
                            direct_blocks_by_meme
                                .entry(dst_m.clone())
                                .or_default()
                                .push((0, blk_id));
                        }
                    }
                }
            }

            // Order all memes by epistemic relevance (memeDag degree DESC, direct witnesses DESC).
            let mut ordered_memes = memes;
            ordered_memes.sort_by(|a, b| {
                let da = meme_dag_degree.get(&a.id).copied().unwrap_or(0);
                let db = meme_dag_degree.get(&b.id).copied().unwrap_or(0);
                let wa = direct_blocks_by_meme.get(&a.id).map_or(0, Vec::len);
                let wb = direct_blocks_by_meme.get(&b.id).map_or(0, Vec::len);
                db.cmp(&da)
                    .then_with(|| wb.cmp(&wa))
                    .then_with(|| a.content.cmp(&b.content))
            });

            let glossary_labels: Vec<String> = ordered_memes
                .iter()
                .map(|m| m.content.clone())
                .take(250)
                .collect();
            let glossary_hash = sha256_hex(glossary_labels.join("|").as_bytes());

            let mut pending = Vec::new();
            for m in ordered_memes {
                let meme_stems = meaningful_stems(&m.content);
                let meme_lower = m.content.trim().to_lowercase();
                let meme_essays = essays_by_meme.get(&m.id);

                let mut chosen_indices: Vec<usize> = Vec::new();
                let mut used_ids: BTreeSet<String> = BTreeSet::new();
                let mut used_essays: BTreeSet<String> = BTreeSet::new();

                // Tier A: direct witness substantive blocks (diversified across essays first).
                if let Some(mut direct) = direct_blocks_by_meme.get(&m.id).cloned() {
                    direct.sort_by(|a, b| {
                        let ba = &body_blocks[body_idx_by_id[&a.1]];
                        let bb = &body_blocks[body_idx_by_id[&b.1]];
                        let sa = score_block_for_meme(ba, &meme_lower, &meme_stems, meme_essays);
                        let sb = score_block_for_meme(bb, &meme_lower, &meme_stems, meme_essays);
                        a.0.cmp(&b.0).then_with(|| sb.cmp(&sa))
                    });
                    for (_, bid) in &direct {
                        if chosen_indices.len() >= MAX_QUOTES_PER_MEME_SYNTHESIS {
                            break;
                        }
                        if let Some(&bidx) = body_idx_by_id.get(bid) {
                            let b = &body_blocks[bidx];
                            if !used_ids.contains(&b.id) && !used_essays.contains(&b.root_id) {
                                used_ids.insert(b.id.clone());
                                used_essays.insert(b.root_id.clone());
                                chosen_indices.push(bidx);
                            }
                        }
                    }
                    for (_, bid) in &direct {
                        if chosen_indices.len() >= MAX_QUOTES_PER_MEME_SYNTHESIS {
                            break;
                        }
                        if let Some(&bidx) = body_idx_by_id.get(bid) {
                            let b = &body_blocks[bidx];
                            if !used_ids.contains(&b.id) {
                                used_ids.insert(b.id.clone());
                                chosen_indices.push(bidx);
                            }
                        }
                    }
                }

                // Tier B: enrich up to `MAX_QUOTES_PER_MEME_SYNTHESIS` from substantive body
                // paragraphs matching the concept's phrasing/stems across the corpus.
                if chosen_indices.len() < MAX_QUOTES_PER_MEME_SYNTHESIS && !meme_stems.is_empty() {
                    let min_stem_hits = if meme_stems.len() == 1 { 1 } else { 2 };
                    let mut scored: Vec<(usize, usize)> = Vec::new();
                    for (bidx, b) in body_blocks.iter().enumerate() {
                        if used_ids.contains(&b.id) {
                            continue;
                        }
                        let exact = meme_lower.len() >= 5 && b.lower.contains(&meme_lower);
                        let stem_hits = meme_stems.iter().filter(|s| b.stems.contains(*s)).count();
                        if !exact && stem_hits < min_stem_hits {
                            continue;
                        }
                        let sc = score_block_for_meme(b, &meme_lower, &meme_stems, meme_essays);
                        if sc > 0 {
                            scored.push((sc, bidx));
                        }
                    }
                    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                    for (_, bidx) in &scored {
                        if chosen_indices.len() >= MAX_QUOTES_PER_MEME_SYNTHESIS {
                            break;
                        }
                        let b = &body_blocks[*bidx];
                        if !used_essays.contains(&b.root_id) {
                            used_ids.insert(b.id.clone());
                            used_essays.insert(b.root_id.clone());
                            chosen_indices.push(*bidx);
                        }
                    }
                    for (_, bidx) in &scored {
                        if chosen_indices.len() >= MAX_QUOTES_PER_MEME_SYNTHESIS {
                            break;
                        }
                        let b = &body_blocks[*bidx];
                        if !used_ids.contains(&b.id) {
                            used_ids.insert(b.id.clone());
                            chosen_indices.push(*bidx);
                        }
                    }
                }

                if chosen_indices.is_empty() {
                    continue;
                }

                let quotes: Vec<HarvestedQuote> = chosen_indices
                    .into_iter()
                    .map(|bidx| {
                        let b = &body_blocks[bidx];
                        HarvestedQuote {
                            block_id: b.id.clone(),
                            essay_title: b.essay_title.clone(),
                            full_text: b.content.clone(),
                        }
                    })
                    .collect();

                let mut hash_input = format!("synth:v1:{}:{}", m.content, &glossary_hash[..16]);
                for q in &quotes {
                    hash_input.push('|');
                    hash_input.push_str(&q.block_id);
                }
                let chash = sha256_hex(hash_input.as_bytes());
                let up_to_date = if force {
                    false
                } else {
                    let already: Option<(String, String, String)> = conn
                        .query_row(
                            "SELECT model, content_hash, action FROM v8_compile_meta WHERE node_id = ?1",
                            params![m.id],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )
                        .optional()?;
                    already.as_ref().is_some_and(|(mod_s, h, act)| {
                        mod_s == &model_for_scan && h == &chash && act == "COMPILE"
                    })
                };
                if !up_to_date {
                    let existing_formula = extract_meme_formula(&m);
                    pending.push(MemeCandidateInput {
                        meme: m,
                        existing_formula,
                        quotes,
                        content_hash: chash,
                    });
                    if pending.len() >= max_memes {
                        break;
                    }
                }
            }

            Ok((pending, glossary_labels, lbl_to_id))
        })?;

        if pending_memes.is_empty() || dry_run {
            return Ok(MemeSynthesisSummary {
                synthesized_memes: 0,
                equivalence_arrows: 0,
                batches: 0,
                model: Some(clean_model),
                skipped_reason: if dry_run {
                    Some("dry_run".into())
                } else {
                    None
                },
            });
        }

        let glossary_prompt = all_meme_labels
            .iter()
            .enumerate()
            .map(|(i, lbl)| format!("#{i}:{lbl}"))
            .collect::<Vec<_>>()
            .join(" | ");

        let mut summary = MemeSynthesisSummary {
            model: Some(clean_model.clone()),
            ..MemeSynthesisSummary::default()
        };

        let all_chunks: Vec<&[MemeCandidateInput]> =
            pending_memes.chunks(SYNTHESIS_BATCH_SIZE).collect();

        for wave in all_chunks.chunks(COMPILER_CONCURRENCY) {
            struct PreparedSynthBatch {
                allowed_meme_ids: BTreeSet<String>,
                allowed_block_ids: BTreeSet<String>,
                quotes_by_meme: BTreeMap<String, Vec<(String, String, String)>>,
                meta_updates: Vec<(String, String)>,
                system: String,
                user: String,
            }

            let mut prepared = Vec::with_capacity(wave.len());
            for chunk in wave {
                summary.batches += 1;
                let mut allowed_meme_ids = BTreeSet::new();
                let mut allowed_block_ids = BTreeSet::new();
                let mut quotes_by_meme: BTreeMap<String, Vec<(String, String, String)>> =
                    BTreeMap::new();
                let mut meta_updates = Vec::with_capacity(chunk.len());
                let mut items_text = String::new();

                for item in *chunk {
                    allowed_meme_ids.insert(item.meme.id.clone());
                    meta_updates.push((item.meme.id.clone(), item.content_hash.clone()));
                    items_text.push_str(&format!(
                        "\n- meme_id={} label=\"{}\"",
                        item.meme.id, item.meme.content
                    ));
                    if let Some(ref f) = item.existing_formula {
                        items_text
                            .push_str(&format!(" current_formula=\"{}\"", compact_snippet(f, 140)));
                    }
                    items_text.push('\n');
                    let mut q_entries = Vec::new();
                    for q in &item.quotes {
                        allowed_block_ids.insert(q.block_id.clone());
                        q_entries.push((
                            q.block_id.clone(),
                            q.essay_title.clone(),
                            q.full_text.clone(),
                        ));
                        items_text.push_str(&format!(
                            "    quote block_id={} essay=\"{}\": {}\n",
                            q.block_id,
                            compact_snippet(&q.essay_title, 56),
                            compact_snippet(&q.full_text, 560)
                        ));
                    }
                    quotes_by_meme.insert(item.meme.id.clone(), q_entries);
                }

                let system = concat!(
                    "You are Stet's quote-grounded concept lexicographer and equivalence linker. ",
                    "Given a batch of `#meme` concepts, verbatim direct quotes from the author's essays, and the corpus glossary of all existing `#meme` labels, return STRICT JSON ONLY (no markdown fences) with:\n",
                    "1. `definition`: 1 to 2 crisp, COMPLETELY SELF-CONTAINED plain-English sentences that any reader can understand cold without seeing graph relations or reading the essay (define any specialized, math, or Sanskrit term inline), stating what this concept claims and rules out, grounded strictly in its direct quotes (never generic copy-paste across distinct concepts).\n",
                    "2. `formula`: a distinctive 1-line relational template (e.g. `A -> B -> C` or `X ⊥ Y -> Z`) specific to THIS concept.\n",
                    "3. `quote_translations`: for EACH relevant direct quote (aim to link 2-4 quotes when provided), emit `{block_id, excerpt, translation}` where `excerpt` is copied VERBATIM character-for-character (1-2 sentences) from that quote and `translation` is ONE concise sentence translating what that exact direct quote contributes to the concept.\n",
                    "4. `equivalents`: up to 4 entries `{target_label, kind, rationale}` pointing to OTHER labels in `existing_meme_glossary` that express the SAME underlying concept or invariant across essays or registers (`kind`: `\"equivalent\"` for near-synonymous formulations, `\"register_variant\"` for the same structural pattern expressed in another domain/register such as theology vs physics vs consciousness). Only link genuine equivalences or cross-register restatements; omit weak topical overlap.\n",
                    "Schema:\n",
                    "{\"action\":\"SYNTHESIZE_MEMES\",\"memes\":[{\"meme_id\":\"<exact meme_id>\",\"definition\":\"<1-2 sentences>\",\"formula\":\"<distinctive 1-line template>\",\"quote_translations\":[{\"block_id\":\"<exact block_id>\",\"excerpt\":\"<exact verbatim substring from quote>\",\"translation\":\"<1-sentence AI translation of this quote>\"}],\"equivalents\":[{\"target_label\":\"<exact label from glossary>\",\"kind\":\"equivalent\"|\"register_variant\",\"rationale\":\"<1 concise sentence>\"}]}]}"
                )
                .to_owned();

                let user = format!(
                    "Existing corpus #meme glossary:\n{glossary_prompt}\n\nConcepts and verbatim direct quotes to synthesize:\n{items_text}"
                );

                prepared.push(PreparedSynthBatch {
                    allowed_meme_ids,
                    allowed_block_ids,
                    quotes_by_meme,
                    meta_updates,
                    system,
                    user,
                });
            }

            let replies: Vec<Result<String, String>> = if prepared.len() == 1 {
                vec![call_chat_completion(
                    &client,
                    &prepared[0].system,
                    &prepared[0].user,
                    DEFAULT_SYNTHESIS_MAX_TOKENS,
                )]
            } else {
                std::thread::scope(|s| {
                    let handles: Vec<_> = prepared
                        .iter()
                        .map(|pb| {
                            let c = &client;
                            s.spawn(move || {
                                call_chat_completion(
                                    c,
                                    &pb.system,
                                    &pb.user,
                                    DEFAULT_SYNTHESIS_MAX_TOKENS,
                                )
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| {
                            h.join()
                                .unwrap_or_else(|_| Err("synthesis worker panicked".into()))
                        })
                        .collect()
                })
            };

            for (pb, reply_res) in prepared.into_iter().zip(replies) {
                let raw_reply = reply_res.map_err(|e| {
                    StoreError::InvalidInput(format!("meme synthesis LLM call failed: {e}"))
                })?;
                let Some(parsed_memes) = parse_meme_synthesis_json(
                    &raw_reply,
                    &pb.allowed_meme_ids,
                    &pb.allowed_block_ids,
                ) else {
                    continue;
                };

                let bot_lbl = bot_label.clone();
                let model_tag = clean_model.clone();
                let lbl_map = label_to_id.clone();
                let quotes_by_meme = pb.quotes_by_meme;
                let meta_updates = pb.meta_updates;

                let (synth_cnt, eq_cnt) = self.writer.write_value(move |tx| {
                    ensure_compile_meta_table(tx)?;
                    let now = now_ms();
                    let bot = ensure_derived_actor_in_tx(tx, AuthorRole::Bot, &bot_lbl)?;
                    let mut synth_done = 0usize;
                    let mut eq_created = 0usize;
                    let mut done_ids = BTreeSet::new();

                    for item in &parsed_memes {
                        if node_is_vault_only_in_tx(tx, &item.meme_id)? {
                            continue;
                        }
                        let Some(raw_quotes) = quotes_by_meme.get(&item.meme_id) else {
                            continue;
                        };
                        let mut verified_glosses: Vec<MemeQuoteGloss> = Vec::new();
                        let mut seen_b = BTreeSet::new();
                        for qt in &item.quote_translations {
                            if !seen_b.insert(qt.block_id.clone()) {
                                continue;
                            }
                            if let Some((_, essay_title, full_text)) =
                                raw_quotes.iter().find(|(bid, _, _)| bid == &qt.block_id)
                            {
                                let exact_quote = verify_verbatim_quote_excerpt(
                                    full_text,
                                    qt.excerpt.as_deref(),
                                    360,
                                );
                                let prov = super::node_in_tx(tx, &qt.block_id)?
                                    .map(|bn| resolve_block_provenance_in_conn(tx, &bn, None));
                                verified_glosses.push(MemeQuoteGloss {
                                    block_id: qt.block_id.clone(),
                                    essay: Some(essay_title.clone()),
                                    authored_at: None,
                                    author_role: prov.as_ref().map(|p| p.author_role.clone()),
                                    author_label: prov.as_ref().map(|p| p.author_label.clone()),
                                    traced: prov.as_ref().map(|p| p.traced),
                                    provenance_source: prov
                                        .as_ref()
                                        .map(|p| p.provenance_source.clone()),
                                    quote: exact_quote,
                                    translation: qt.translation.clone(),
                                });
                            }
                        }

                        if merge_meme_quote_glosses_in_tx(
                            tx,
                            &item.meme_id,
                            item.definition.as_deref(),
                            item.formula.as_deref(),
                            &verified_glosses,
                        )? {
                            synth_done += 1;
                            done_ids.insert(item.meme_id.clone());
                        }

                        let primary_witness_block = verified_glosses
                            .first()
                            .map(|g| g.block_id.as_str())
                            .or_else(|| raw_quotes.first().map(|(bid, _, _)| bid.as_str()));

                        for eq in &item.equivalents {
                            let Some(target_id) = lbl_map.get(&eq.target_label) else {
                                continue;
                            };
                            if target_id == &item.meme_id
                                || node_is_vault_only_in_tx(tx, target_id)?
                            {
                                continue;
                            }
                            let existing_sym: Option<String> = tx
                                .query_row(
                                    "SELECT id FROM arrows \
                                     WHERE ((source_id = ?1 AND target_id = ?2) OR (source_id = ?2 AND target_id = ?1)) \
                                       AND role = 'associative' AND type = 'aliases' \
                                       AND status <> 'pruned' AND valid_until IS NULL \
                                     LIMIT 1",
                                    params![item.meme_id, target_id],
                                    |r| r.get(0),
                                )
                                .optional()?;
                            let aid = match existing_sym {
                                Some(id) => id,
                                None => {
                                    let extra_meta = json!({
                                        "equivalence_kind": eq.kind,
                                        "rationale": eq.rationale,
                                    });
                                    let cand = NewArrow {
                                        id: String::new(),
                                        source_id: item.meme_id.clone(),
                                        target_id: target_id.clone(),
                                        role: ArrowRole::Associative,
                                        arrow_type: ArrowType::Aliases,
                                        author_pubkey: bot.pubkey.clone(),
                                        status: ArrowStatus::Proposed,
                                        rationale: Some(eq.rationale.clone()),
                                        meta_json: Some(extra_meta.to_string()),
                                        valid_from: now,
                                        valid_until: None,
                                        created_at: now,
                                    };
                                    let merged = super::merge_meta(
                                        json!({ "rationale": eq.rationale }),
                                        cand.meta_json.as_deref(),
                                    )?;
                                    let expected_id =
                                        super::signing::compute_arrow_id(&cand, &merged);
                                    if super::arrow_in_tx(tx, &expected_id)?.is_some() {
                                        expected_id
                                    } else {
                                        eq_created += 1;
                                        insert_arrow_returning_id_in_tx(tx, &cand)?
                                    }
                                }
                            };
                            if let Some(w_bid) = primary_witness_block {
                                upsert_witness_if_source_node_in_tx(tx, w_bid, &aid, true, now)?;
                            }
                        }
                    }

                    for (mid, chash) in &meta_updates {
                        let act = if done_ids.contains(mid) {
                            "COMPILE"
                        } else {
                            "NO_OP"
                        };
                        tx.execute(
                            "INSERT INTO v8_compile_meta(node_id, model, content_hash, action, updated_at) \
                             VALUES (?1, ?2, ?3, ?4, ?5) \
                             ON CONFLICT(node_id) DO UPDATE SET \
                               model = excluded.model, \
                               content_hash = excluded.content_hash, \
                               action = excluded.action, \
                               updated_at = excluded.updated_at",
                            params![mid, model_tag, chash, act, now],
                        )?;
                    }

                    Ok((synth_done, eq_created))
                })?;

                summary.synthesized_memes += synth_cnt;
                summary.equivalence_arrows += eq_cnt;
            }
        }

        Ok(summary)
    }

    /// Decompose a readable (non-`vault_only`) essay purely into raw `#meme` nodes (each anchored
    /// to verified verbatim quotes + 1-to-1 AI translations merged across essays) and pure
    /// argumentative/epistemic relations (`stet:thesis_of`, `stet:premise_of`, `stet:evidence_for`,
    /// `stet:objection_to`, `stet:rebuttal_to`, `stet:concession_on`, `stet:falsifier_of`,
    /// `supersedes`, `synthesizes`, `abstracts`, `aliases`).
    ///
    /// Because no static role (`thesis`/`premise`/`objection`/etc.) is baked into a node, the same
    /// `#meme` naturally overlaps across essays: a `#meme` can be `stet:thesis_of` one essay,
    /// `stet:premise_of` another meme in a second essay, and `stet:objection_to` a third.
    pub fn analyze_essay_argument(
        &self,
        essay_query: &str,
        force: bool,
    ) -> Result<EssayArgumentMap, StoreError> {
        let query_clean = essay_query.trim().to_owned();
        if query_clean.is_empty() {
            return Err(StoreError::InvalidInput(
                "essay selector (doc_id or title) must be non-empty".into(),
            ));
        }
        let query_low = query_clean.to_lowercase();

        let (
            root_node,
            root_title,
            essay_authored_at,
            essay_date_source,
            essay_provenance,
            cached_map,
            ordered_blocks,
            glossary_labels,
        ) = self.read_only(move |conn| {
                // Fail-closed: never analyze or transmit `vault_only`, pruned, off-the-record,
                // or reply-pruned essays over HTTP.
                let readable_pred = super::retrieval::READABLE_PREDICATE;
                let root_sql = format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'block' AND n.parent_id IS NULL \
                       AND {readable_pred} \
                     ORDER BY n.created_at ASC, n.id ASC"
                );
                let mut r_stmt = conn.prepare(&root_sql)?;
                let roots: Vec<Node> = r_stmt
                    .query_map([], row_to_node)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;

                let title_of = |n: &Node| -> String {
                    if let Ok(Value::Object(lm)) = serde_json::from_str::<Value>(&n.local_meta_json)
                    {
                        if let Some(t) = lm
                            .get("title")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            return t.to_owned();
                        }
                    }
                    n.content
                        .lines()
                        .next()
                        .unwrap_or("Untitled Essay")
                        .trim_start_matches('#')
                        .trim()
                        .to_owned()
                };

                let mut matched: Option<(Node, String)> = None;
                for r in &roots {
                    let t = title_of(r);
                    if r.id == query_clean || t.to_lowercase() == query_low {
                        matched = Some((r.clone(), t));
                        break;
                    }
                }
                if matched.is_none() {
                    let prefix_hits: Vec<(Node, String)> = roots
                        .iter()
                        .filter_map(|r| {
                            let t = title_of(r);
                            if r.id.starts_with(&query_clean)
                                || t.to_lowercase().contains(&query_low)
                            {
                                Some((r.clone(), t))
                            } else {
                                None
                            }
                        })
                        .collect();
                    if prefix_hits.len() == 1 {
                        matched = Some(prefix_hits[0].clone());
                    } else if prefix_hits.len() > 1 {
                        let names = prefix_hits
                            .iter()
                            .take(6)
                            .map(|(_, t)| t.as_str())
                            .collect::<Vec<_>>()
                            .join(", ");
                        return Err(StoreError::InvalidInput(format!(
                            "ambiguous essay selector `{query_clean}` matched multiple essays: {names}"
                        )));
                    }
                }

                let Some((root, title)) = matched else {
                    return Err(StoreError::PostNotFound(format!(
                        "readable non-vault_only essay matching `{query_clean}` not found"
                    )));
                };

                let readable_titles: BTreeSet<String> = roots.iter().map(&title_of).collect();
                let (essay_authored_at, essay_date_source) =
                    resolve_essay_authored_at_in_conn(conn, &root);
                let essay_provenance = resolve_essay_provenance_in_conn(conn, &root);
                let cached: Option<EssayArgumentMap> =
                    serde_json::from_str::<Value>(&root.local_meta_json)
                        .ok()
                        .and_then(|v| v.get("argument_map").cloned())
                        .and_then(|am| serde_json::from_value::<EssayArgumentMap>(am).ok())
                        .map(|mut map| {
                            if map.authored_at <= 0 || map.date_iso.trim().is_empty() {
                                map.authored_at = essay_authored_at;
                                map.date_iso = format_epoch_ms_iso_date(essay_authored_at);
                            }
                            if map.author_role.trim().is_empty() {
                                map.author_role = essay_provenance.author_role.clone();
                                map.author_label = essay_provenance.author_label.clone();
                                map.traced = essay_provenance.traced;
                                map.provenance_source = essay_provenance.provenance_source.clone();
                            }
                            if map.chronology_audit.is_none() {
                                map.chronology_audit =
                                    serde_json::from_str::<Value>(&root.local_meta_json)
                                        .ok()
                                        .and_then(|v| v.get("chronology_audit").cloned())
                                        .and_then(|ca| {
                                            serde_json::from_value::<ChronologyAuditReport>(ca).ok()
                                        });
                            }
                            if let Some(ref mut audit) = map.chronology_audit {
                                filter_chronology_audit_in_conn(conn, audit, &readable_titles);
                            }
                            map
                        });

                // Load ordered readable child blocks under `root.id` (excluding any `vault_only`,
                // pruned, off-the-record, or reply-pruned block).
                let blk_sql = format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE (n.parent_id = ?1 OR n.id = ?1) \
                       AND n.kind = 'block' \
                       AND {readable_pred} \
                     ORDER BY CASE WHEN n.id = ?1 THEN 0 ELSE 1 END, n.created_at ASC, n.id ASC"
                );
                let mut b_stmt = conn.prepare(&blk_sql)?;
                let raw_blocks: Vec<Node> = b_stmt
                    .query_map(params![root.id], row_to_node)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;

                // Walk blocks in order, tracking nearest ATX heading for each substantive paragraph.
                let mut current_section: Option<String> = None;
                let mut body_blocks: Vec<(Node, Option<String>)> = Vec::new();
                for b in raw_blocks {
                    let t = b.content.trim();
                    if t.is_empty() || t == "---" {
                        continue;
                    }
                    if t.starts_with("---")
                        && (t.ends_with("---") || t.contains("\nname:") || t.contains("\ntitle:"))
                    {
                        continue;
                    }
                    if t.starts_with('#') && !t.contains('\n') {
                        let heading = t.trim_start_matches('#').trim().to_owned();
                        if !heading.is_empty() && !heading.eq_ignore_ascii_case(&title) {
                            current_section = Some(heading);
                        }
                        continue;
                    }
                    if t.chars().count() < 45 {
                        continue;
                    }
                    body_blocks.push((b, current_section.clone()));
                }

                // Build a prioritized vault `#meme` glossary so the analyzer REUSES existing
                // `#meme` nodes across essays (creating direct cross-essay overlap).
                // Priority: (1) `#meme`s already participating in argumentative relations or
                // `stet:thesis_of`, (2) `#meme`s tagging blocks in this essay, (3) lexically
                // relevant / high-mention non-`vault_only` vault `#meme`s.
                let essay_stems: BTreeSet<String> = body_blocks
                    .iter()
                    .flat_map(|(b, _)| {
                        b.content
                            .split(|c: char| !c.is_alphanumeric())
                            .filter(|w| w.len() >= 4)
                            .map(|w| stem_word(&w.to_lowercase()))
                            .collect::<Vec<_>>()
                    })
                    .collect();
                let bset: BTreeSet<String> =
                    body_blocks.iter().map(|(n, _)| n.id.clone()).collect();

                let mut arg_meme_ids: BTreeSet<String> = BTreeSet::new();
                let mut arg_stmt = conn.prepare(
                    "SELECT source_id, target_id FROM arrows \
                     WHERE role = 'associative' AND status <> 'pruned' AND valid_until IS NULL \
                       AND type IN ('stet:thesis_of','stet:premise_of','stet:evidence_for',\
                                    'stet:objection_to','stet:rebuttal_to','stet:concession_on',\
                                    'stet:falsifier_of','supersedes','synthesizes','abstracts')",
                )?;
                let arg_rows = arg_stmt.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                for row in arg_rows {
                    let (s, t) = row?;
                    arg_meme_ids.insert(s);
                    arg_meme_ids.insert(t);
                }

                let mut tagged_here: BTreeSet<String> = BTreeSet::new();
                let mut tag_stmt = conn.prepare(
                    "SELECT source_id, target_id FROM arrows \
                     WHERE role = 'associative' AND type = 'tagged_with' \
                       AND status <> 'pruned' AND valid_until IS NULL",
                )?;
                let tag_rows = tag_stmt.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                for row in tag_rows {
                    let (src, tgt) = row?;
                    if bset.contains(&src) {
                        tagged_here.insert(tgt);
                    }
                }

                let mut gm_stmt = conn.prepare(
                    "SELECT m.id, LOWER(TRIM(m.content)) AS lbl, \
                            (SELECT COUNT(*) FROM arrows a \
                             JOIN node_effective_visibility sev ON sev.node_id = a.source_id \
                             WHERE a.target_id = m.id AND a.role = 'associative' \
                               AND a.type = 'tagged_with' AND a.status <> 'pruned' \
                               AND a.valid_until IS NULL AND sev.effective_visibility <> 'vault_only') AS hits \
                     FROM nodes m \
                     JOIN node_effective_visibility ev ON ev.node_id = m.id \
                     WHERE m.kind = 'meme' AND ev.effective_visibility <> 'vault_only' \
                       AND COALESCE(json_extract(m.meta_json, '$.ui_state'), '') <> 'pruned' \
                       AND COALESCE(json_extract(m.local_meta_json, '$.ui_state'), '') <> 'pruned'",
                )?;
                let mut scored: Vec<(i64, String)> = gm_stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                    .into_iter()
                    .filter(|(_, lbl, _)| !lbl.is_empty() && !is_opaque_filename_meme(lbl))
                    .map(|(id, lbl, hits)| {
                        let in_arg = if arg_meme_ids.contains(&id) { 500 } else { 0 };
                        let in_here = if tagged_here.contains(&id) { 300 } else { 0 };
                        let lex: i64 = lbl
                            .split(|c: char| !c.is_alphanumeric())
                            .filter(|w| w.len() >= 4)
                            .filter(|w| essay_stems.contains(&stem_word(w)))
                            .count() as i64
                            * 40;
                        (in_arg + in_here + lex + hits.min(80), lbl)
                    })
                    .collect();
                scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                let mut glossary: Vec<String> = Vec::new();
                let mut seen_lbl = BTreeSet::new();
                for (_, lbl) in scored {
                    if seen_lbl.insert(lbl.clone()) {
                        glossary.push(lbl);
                        if glossary.len() >= 220 {
                            break;
                        }
                    }
                }

                Ok((
                    root,
                    title,
                    essay_authored_at,
                    essay_date_source,
                    essay_provenance,
                    cached,
                    body_blocks,
                    glossary,
                ))
            })?;

        if !force {
            if let Some(map) = cached_map {
                if !map.memes.is_empty() {
                    return Ok(map);
                }
            }
        }

        if ordered_blocks.is_empty() {
            return Err(StoreError::InvalidInput(format!(
                "essay `{root_title}` has no substantive readable paragraphs to analyze"
            )));
        }

        let routing = self.read_only(load_model_routing_in_conn)?;
        let Some(client) = HttpChatEndpoint::resolve_for_audit(&routing)? else {
            return Err(StoreError::InvalidInput(
                "no `audit` or `compile` model endpoint configured (configure via `stet models set audit ...` or `stet models set compile ...`)"
                    .into(),
            ));
        };
        let clean_model = normalize_optional_model_id(Some(&client.model))?
            .unwrap_or_else(|| client.model.clone());
        let bot_label = derived_bot_label("stet-mcp", Some(&clean_model))?;

        // Cap at 36 evenly spaced paragraphs for ultra-long essays so the full arc fits in one holistic call.
        let selected_blocks: Vec<(Node, Option<String>)> = if ordered_blocks.len() <= 36 {
            ordered_blocks
        } else {
            let step = ordered_blocks.len() as f64 / 36.0;
            (0..36)
                .map(|i| {
                    let idx = ((i as f64 * step).floor() as usize).min(ordered_blocks.len() - 1);
                    ordered_blocks[idx].clone()
                })
                .collect()
        };

        let mut allowed_blocks: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
        let mut block_alias_map: BTreeMap<String, String> = BTreeMap::new();
        let mut essay_prompt = String::new();
        for (idx, (blk, sec)) in selected_blocks.iter().enumerate() {
            let ptag = format!("P{}", idx + 1);
            allowed_blocks.insert(blk.id.clone(), (blk.content.clone(), sec.clone()));
            block_alias_map.insert(ptag.clone(), blk.id.clone());
            block_alias_map.insert(ptag.to_lowercase(), blk.id.clone());
            block_alias_map.insert(blk.id.clone(), blk.id.clone());
            if blk.id.chars().count() >= 8 {
                block_alias_map.insert(blk.id.chars().take(8).collect::<String>(), blk.id.clone());
            }
            let sec_tag = sec
                .as_deref()
                .map(|s| format!(" section=\"{s}\""))
                .unwrap_or_default();
            essay_prompt.push_str(&format!(
                "\n[{ptag}{sec_tag}]\n{}\n",
                compact_snippet(&blk.content, 1100)
            ));
        }

        let glossary_text = if glossary_labels.is_empty() {
            "(none yet)".to_owned()
        } else {
            glossary_labels
                .iter()
                .map(|l| format!("#{l}"))
                .collect::<Vec<_>>()
                .join(" | ")
        };
        let glossary_set: BTreeSet<String> = glossary_labels.into_iter().collect();

        let system = concat!(
            "You are Stet's pure-meme relational argument compiler.\n",
            "CRITICAL ONTOLOGY RULE: There are NO thesis/premise/objection/rebuttal node types! ",
            "EVERY node in the graph is simply a raw `#meme` that STANDS COMPLETELY ON ITS OWN without needing its graph neighbors to be understood, and cites the verbatim direct quote(s) showing why it exists. ",
            "Thesis, premise, evidence, objection, rebuttal, concession, and falsifier are PURELY RELATIONS (edges) between `#meme`s (and `thesis_memes` marks which `#meme` serves as `stet:thesis_of` this essay).\n",
            "STANDALONE INTELLIGIBILITY RULE:\n",
            "- NEVER use date/filenames (`2026-...`), vague section headers (`the datum, and the one exit...`), or cryptic insider nicknames (`constantine as the sword`, `honest boundary`) as `#meme` labels. Every `#meme` handle must be a clear, plain-English propositional title (2-8 words, <= 60 chars).\n",
            "- For EVERY `#meme`, write a `statement` (1 to 2 crisp, SELF-CONTAINED plain-English sentences) that a reader can pick up completely in isolation — with ZERO graph edges or essay context — and immediately understand what the meme asserts and why it matters. Define any specialized term (e.g. `svabhāva`, `prajñāpti`, `J_ℓ`, `Stag Hunt`) inline in plain English.\n",
            "- Cite the exact character-for-character VERBATIM `excerpt` from `[P#]` proving why this meme exists, plus a 1-sentence `translation` explaining how that cited quote grounds the meme.\n",
            "CROSS-ESSAY OVERLAP RULE: You are given the existing vault `#meme` glossary from other essays. Whenever a paragraph expresses, invokes, challenges, or refines a concept already in that glossary (and its label is clear, not a filename/nickname), REUSE THE EXACT GLOSSARY `#meme` LABEL character-for-character so essays overlap on the same `#meme` nodes!\n",
            "Return STRICT JSON ONLY (no markdown fences):\n",
            "1. `memes`: 12 to 22 raw standalone `#meme` entries covering every major section of the essay. Each entry has:\n",
            "   - `meme`: clear plain-English lowercase handle (reused verbatim from glossary whenever concepts overlap, <= 60 chars)\n",
            "   - `statement`: 1-2 self-contained plain-English sentences completely intelligible on their own without any relations or essay context\n",
            "   - `block_id`: exact paragraph tag (`\"P1\"`, `\"P2\"`, ...)\n",
            "   - `excerpt`: exact character-for-character VERBATIM 1-sentence direct quote from that paragraph citing why this meme exists\n",
            "   - `translation`: 1 crisp sentence explaining how this cited quote grounds or illustrates the meme\n",
            "   - `formula` (optional): concise 1-line structural template (e.g. `structure ⊥ feeling -> dim presence base`)\n",
            "2. `thesis_memes`: array of 1 (or at most 2) `#meme` labels from `memes` that are the central thesis of this essay (wired as `meme --[stet:thesis_of]--> essay`).\n",
            "3. `relations`: 16 to 34 directed `#meme -> #meme` arrows where `source` is in `memes` and `target` is in `memes` OR in the existing vault glossary (for cross-essay links!). Allowed `relation` values:\n",
            "   - `stet:premise_of` (source meme is a load-bearing premise supporting target meme)\n",
            "   - `stet:evidence_for` (source meme gives concrete evidence, example, clinical/textual case, or mechanism backing target meme)\n",
            "   - `stet:objection_to` (source meme raises an objection or counterargument challenging target meme)\n",
            "   - `stet:rebuttal_to` (source meme answers, refutes, or dissolves objection target meme)\n",
            "   - `stet:concession_on` (source meme concedes an owned cost, caveat, or scope boundary on target meme)\n",
            "   - `stet:falsifier_of` (source meme specifies an explicit falsifier or test condition for target meme)\n",
            "   - `supersedes` (source meme replaces or updates an older/prior meme)\n",
            "   - `synthesizes` (source meme unifies/synthesizes target meme)\n",
            "   - `abstracts` (source meme generalizes/abstracts target meme)\n",
            "   - `aliases` (source meme is an equivalent formulation / register variant of target meme)\n",
            "4. Every meme in `memes` should connect into the relational web (directly or via a chain to `thesis_memes`).\n",
            "Schema:\n",
            "{\"action\":\"MEME_ARGUMENT_GRAPH\",\"thesis_memes\":[\"<meme label>\"],\"memes\":[{\"meme\":\"<clear lowercase handle>\",\"statement\":\"<1-2 standalone self-contained sentences understandable without context>\",\"block_id\":\"P2\",\"excerpt\":\"<exact verbatim 1-sentence quote>\",\"translation\":\"<1-sentence note linking quote to meme>\",\"formula\":\"<optional 1-line template>\"}],\"relations\":[{\"source\":\"<meme label>\",\"target\":\"<meme label>\",\"relation\":\"stet:premise_of\"|\"stet:evidence_for\"|\"stet:objection_to\"|\"stet:rebuttal_to\"|\"stet:concession_on\"|\"stet:falsifier_of\"|\"supersedes\"|\"synthesizes\"|\"abstracts\"|\"aliases\",\"rationale\":\"<1 concise sentence>\"}]}"
        );

        let user = format!(
            "Essay Title: \"{root_title}\"\n\nExisting vault #meme glossary (REUSE exact labels whenever concepts overlap!):\n{glossary_text}\n\nOrdered Paragraphs:\n{essay_prompt}"
        );
        let raw_reply = call_chat_completion(&client, system, &user, DEFAULT_ARGUMENT_MAX_TOKENS)
            .map_err(|e| {
            StoreError::InvalidInput(format!("essay argument LLM call failed: {e}"))
        })?;

        let Some((parsed_theses, parsed_memes, parsed_edges)) =
            parse_essay_argument_json(&raw_reply, &block_alias_map, &glossary_set)
        else {
            let tail: String = raw_reply
                .chars()
                .rev()
                .take(120)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            return Err(StoreError::InvalidInput(format!(
                "compiler LLM returned invalid or empty MEME_ARGUMENT_GRAPH JSON (len={}, head={:?}, tail={:?})",
                raw_reply.len(),
                compact_snippet(&raw_reply, 120),
                compact_snippet(&tail, 120)
            )));
        };

        // Verify every direct quote character-for-character against SQLCipher block content.
        struct VerifiedMemeOcc {
            label: String,
            statement: String,
            block_id: String,
            section: Option<String>,
            quote: String,
            translation: String,
            formula: Option<String>,
        }
        let mut verified_occs: Vec<VerifiedMemeOcc> = Vec::with_capacity(parsed_memes.len());
        let mut primary_block_by_label: BTreeMap<String, String> = BTreeMap::new();
        for pm in parsed_memes {
            let Some((full_text, sec)) = allowed_blocks.get(&pm.block_id) else {
                continue;
            };
            let quote = verify_verbatim_quote_excerpt(full_text, pm.excerpt.as_deref(), 360);
            primary_block_by_label
                .entry(pm.label.clone())
                .or_insert_with(|| pm.block_id.clone());
            verified_occs.push(VerifiedMemeOcc {
                label: pm.label,
                statement: pm.statement,
                block_id: pm.block_id,
                section: sec.clone(),
                quote,
                translation: pm.translation,
                formula: pm.formula,
            });
        }

        let analyzed_at = now_ms();
        let doc_id = root_node.id.clone();
        let root_node_for_tx = root_node.clone();
        let title_clone = root_title.clone();
        let model_clone = clean_model.clone();
        let bot_lbl = bot_label.clone();
        let authored_at = essay_authored_at;
        let date_source = essay_date_source;
        let date_iso = format_epoch_ms_iso_date(authored_at);
        let essay_prov = essay_provenance;

        let full_map = self.writer.write_value(move |tx| {
            let now = analyzed_at;
            let bot = ensure_derived_actor_in_tx(tx, AuthorRole::Bot, &bot_lbl)?;

            let mut label_to_id: BTreeMap<String, String> = BTreeMap::new();
            let mut label_reused: BTreeMap<String, bool> = BTreeMap::new();
            let mut reused_memes = 0usize;
            let mut minted_memes = 0usize;
            let mut arrow_count = 0usize;
            let mut essay_memes: Vec<EssayMemeItem> = Vec::with_capacity(verified_occs.len());

            // 1. Ensure/reuse every raw `#meme` node, merge its verbatim quote + AI translation
            //    (preserving quotes from all other essays!), and link `block --[tagged_with]--> meme`.
            for occ in &verified_occs {
                if node_is_vault_only_in_tx(tx, &occ.block_id)? {
                    continue;
                }
                let (meme_id, reused) = if let Some(mid) = label_to_id.get(&occ.label) {
                    (mid.clone(), *label_reused.get(&occ.label).unwrap_or(&true))
                } else {
                    if meme_label_collides_with_vault_only_in_tx(tx, &occ.label)? {
                        continue;
                    }
                    let outcome = match ensure_meme_with_formula_in_tx(
                        tx,
                        &occ.label,
                        false,
                        occ.formula.as_deref(),
                        now,
                    ) {
                        Ok(o) => o,
                        Err(StoreError::VaultOnly(_)) => continue,
                        Err(e) => return Err(e),
                    };
                    if node_is_vault_only_in_tx(tx, &outcome.node.id)? {
                        continue;
                    }
                    if outcome.reused {
                        reused_memes += 1;
                    } else {
                        minted_memes += 1;
                    }
                    label_to_id.insert(occ.label.clone(), outcome.node.id.clone());
                    label_reused.insert(occ.label.clone(), outcome.reused);
                    (outcome.node.id, outcome.reused)
                };

                let blk_prov = super::node_in_tx(tx, &occ.block_id)?
                    .map(|bn| resolve_block_provenance_in_conn(tx, &bn, Some(&root_node_for_tx)))
                    .unwrap_or_else(|| essay_prov.clone());

                let gloss = MemeQuoteGloss {
                    block_id: occ.block_id.clone(),
                    essay: Some(title_clone.clone()),
                    authored_at: Some(authored_at),
                    author_role: Some(blk_prov.author_role.clone()),
                    author_label: Some(blk_prov.author_label.clone()),
                    traced: Some(blk_prov.traced),
                    provenance_source: Some(blk_prov.provenance_source.clone()),
                    quote: occ.quote.clone(),
                    translation: occ.translation.clone(),
                };
                let _ = merge_meme_quote_glosses_in_tx(
                    tx,
                    &meme_id,
                    Some(occ.statement.as_str()),
                    occ.formula.as_deref(),
                    &[gloss],
                )?;

                // Wire provenance: `block --[tagged_with]--> meme`
                let existing_tag: Option<String> = tx
                    .query_row(
                        "SELECT id FROM arrows \
                         WHERE source_id = ?1 AND target_id = ?2 \
                           AND role = 'associative' AND type = 'tagged_with' \
                           AND status <> 'pruned' AND valid_until IS NULL \
                         LIMIT 1",
                        params![occ.block_id, meme_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let tag_aid = match existing_tag {
                    Some(id) => id,
                    None => {
                        let cand = NewArrow {
                            id: String::new(),
                            source_id: occ.block_id.clone(),
                            target_id: meme_id.clone(),
                            role: ArrowRole::Associative,
                            arrow_type: ArrowType::TaggedWith,
                            author_pubkey: bot.pubkey.clone(),
                            status: ArrowStatus::Proposed,
                            rationale: Some(occ.translation.clone()),
                            meta_json: Some(json!({ "essay": title_clone }).to_string()),
                            valid_from: authored_at,
                            valid_until: None,
                            created_at: now,
                        };
                        let merged = super::merge_meta(
                            json!({ "rationale": occ.translation }),
                            cand.meta_json.as_deref(),
                        )?;
                        let expected_id = super::signing::compute_arrow_id(&cand, &merged);
                        if super::arrow_in_tx(tx, &expected_id)?.is_some() {
                            expected_id
                        } else {
                            insert_arrow_returning_id_in_tx(tx, &cand)?
                        }
                    }
                };
                upsert_witness_if_source_node_in_tx(tx, &occ.block_id, &tag_aid, true, now)?;

                essay_memes.push(EssayMemeItem {
                    meme_id,
                    label: occ.label.clone(),
                    statement: occ.statement.clone(),
                    reused,
                    block_id: occ.block_id.clone(),
                    section: occ.section.clone(),
                    quote: occ.quote.clone(),
                    translation: occ.translation.clone(),
                    formula: occ.formula.clone(),
                    author_role: Some(blk_prov.author_role),
                    author_label: Some(blk_prov.author_label),
                    traced: Some(blk_prov.traced),
                });
            }

            // Helper to resolve any existing glossary `#meme` target referenced cross-essay.
            let lookup_existing_meme_id =
                |tx: &Transaction<'_>, lbl: &str| -> Result<Option<String>, StoreError> {
                    tx.query_row(
                        "SELECT m.id FROM nodes m \
                         JOIN node_effective_visibility ev ON ev.node_id = m.id \
                         WHERE m.kind = 'meme' AND LOWER(TRIM(m.content)) = ?1 \
                           AND ev.effective_visibility <> 'vault_only' \
                           AND COALESCE(json_extract(m.meta_json, '$.ui_state'), '') <> 'pruned' \
                           AND COALESCE(json_extract(m.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                         ORDER BY m.created_at, m.id LIMIT 1",
                        params![lbl],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(Into::into)
                };

            let mut relations_out: Vec<MemeRelationItem> = Vec::new();
            let mut thesis_meme_ids: Vec<String> = Vec::new();

            // 2. Wire `meme --[stet:thesis_of]--> essay_root_id` relations!
            let thesis_arrow_type = ArrowType::parse("stet:thesis_of").expect("valid namespaced predicate");
            for t_lbl in &parsed_theses {
                let Some(mid) = label_to_id.get(t_lbl).cloned() else {
                    continue;
                };
                if !thesis_meme_ids.contains(&mid) {
                    thesis_meme_ids.push(mid.clone());
                }
                let witness_bid = primary_block_by_label.get(t_lbl).cloned();
                let rationale = format!("#{t_lbl} is the central thesis of \"{title_clone}\".");
                let existing: Option<String> = tx
                    .query_row(
                        "SELECT id FROM arrows \
                         WHERE source_id = ?1 AND target_id = ?2 \
                           AND role = 'associative' AND type = 'stet:thesis_of' \
                           AND status <> 'pruned' AND valid_until IS NULL \
                         LIMIT 1",
                        params![mid, doc_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let aid = match existing {
                    Some(id) => id,
                    None => {
                        let cand = NewArrow {
                            id: String::new(),
                            source_id: mid.clone(),
                            target_id: doc_id.clone(),
                            role: ArrowRole::Associative,
                            arrow_type: thesis_arrow_type.clone(),
                            author_pubkey: bot.pubkey.clone(),
                            status: ArrowStatus::Proposed,
                            rationale: Some(rationale.clone()),
                            meta_json: Some(json!({ "essay": title_clone, "rationale": rationale }).to_string()),
                            valid_from: authored_at,
                            valid_until: None,
                            created_at: now,
                        };
                        let merged = super::merge_meta(
                            json!({ "rationale": rationale }),
                            cand.meta_json.as_deref(),
                        )?;
                        let expected_id = super::signing::compute_arrow_id(&cand, &merged);
                        if super::arrow_in_tx(tx, &expected_id)?.is_some() {
                            expected_id
                        } else {
                            arrow_count += 1;
                            insert_arrow_returning_id_in_tx(tx, &cand)?
                        }
                    }
                };
                if let Some(ref wbid) = witness_bid {
                    upsert_witness_if_source_node_in_tx(tx, wbid, &aid, true, now)?;
                }
                relations_out.push(MemeRelationItem {
                    source_meme_id: mid,
                    source_label: t_lbl.clone(),
                    target_id: doc_id.clone(),
                    target_label: title_clone.clone(),
                    relation: "stet:thesis_of".to_owned(),
                    rationale,
                    witness_block_id: witness_bid,
                });
            }

            // 3. Wire pure `#meme -> #meme` argumentative & epistemic relations!
            for pe in &parsed_edges {
                let Some(src_id) = label_to_id.get(&pe.source).cloned() else {
                    continue;
                };
                let dst_id = match label_to_id.get(&pe.target).cloned() {
                    Some(id) => id,
                    None => match lookup_existing_meme_id(tx, &pe.target)? {
                        Some(id) => id,
                        None => continue,
                    },
                };
                if src_id == dst_id {
                    continue;
                }
                let Some(arrow_type) = ArrowType::parse(&pe.relation) else {
                    continue;
                };
                let witness_bid = primary_block_by_label.get(&pe.source).cloned();
                let existing: Option<String> = tx
                    .query_row(
                        "SELECT id FROM arrows \
                         WHERE source_id = ?1 AND target_id = ?2 \
                           AND role = 'associative' AND type = ?3 \
                           AND status <> 'pruned' AND valid_until IS NULL \
                         LIMIT 1",
                        params![src_id, dst_id, arrow_type.as_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                let aid = match existing {
                    Some(id) => id,
                    None => {
                        let extra_meta = json!({
                            "rationale": pe.rationale,
                            "essay": title_clone,
                        });
                        let cand = NewArrow {
                            id: String::new(),
                            source_id: src_id.clone(),
                            target_id: dst_id.clone(),
                            role: ArrowRole::Associative,
                            arrow_type,
                            author_pubkey: bot.pubkey.clone(),
                            status: ArrowStatus::Proposed,
                            rationale: Some(pe.rationale.clone()),
                            meta_json: Some(extra_meta.to_string()),
                            valid_from: authored_at,
                            valid_until: None,
                            created_at: now,
                        };
                        let merged = super::merge_meta(
                            json!({ "rationale": pe.rationale }),
                            cand.meta_json.as_deref(),
                        )?;
                        let expected_id = super::signing::compute_arrow_id(&cand, &merged);
                        if super::arrow_in_tx(tx, &expected_id)?.is_some() {
                            expected_id
                        } else {
                            arrow_count += 1;
                            insert_arrow_returning_id_in_tx(tx, &cand)?
                        }
                    }
                };
                if let Some(ref wbid) = witness_bid {
                    upsert_witness_if_source_node_in_tx(tx, wbid, &aid, true, now)?;
                }
                relations_out.push(MemeRelationItem {
                    source_meme_id: src_id,
                    source_label: pe.source.clone(),
                    target_id: dst_id,
                    target_label: pe.target.clone(),
                    relation: pe.relation.clone(),
                    rationale: pe.rationale.clone(),
                    witness_block_id: witness_bid,
                });
            }

            // 4. Cache `EssayArgumentMap` and resolved chronology in the essay root's `local_meta_json`.
            let full_map = EssayArgumentMap {
                doc_id: doc_id.clone(),
                title: title_clone,
                authored_at,
                date_iso,
                author_role: essay_prov.author_role.clone(),
                author_label: essay_prov.author_label.clone(),
                traced: essay_prov.traced,
                provenance_source: essay_prov.provenance_source.clone(),
                model: model_clone,
                analyzed_at: now,
                thesis_meme_ids,
                memes: essay_memes,
                relations: relations_out,
                reused_memes,
                minted_memes,
                persisted_arrows: arrow_count,
                chronology_audit: None,
            };
            if let Some(rnode) = super::node_in_tx(tx, &doc_id)? {
                let mut obj = serde_json::from_str::<Value>(&rnode.local_meta_json)
                    .ok()
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                obj.insert("authored_at".into(), json!(authored_at));
                obj.insert("date_source".into(), json!(date_source));
                obj.insert(
                    "argument_map".into(),
                    serde_json::to_value(&full_map).unwrap_or(Value::Null),
                );
                let next_local = Value::Object(obj).to_string();
                tx.execute(
                    "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                    params![next_local, doc_id],
                )?;
            }

            Ok(full_map)
        })?;

        Ok(full_map)
    }

    /// Run a chronological contradiction, supersession (mind-change), and scope-refinement audit
    /// comparing `essay_query`'s standalone `#meme` claims against earlier (and same-day peer)
    /// non-`vault_only` essays in the vault.
    ///
    /// Persists verified `contradicts`, `supersedes`, and `stet:concession_on` arrows stamped with
    /// `valid_from = target_authored_at` and caches the resulting [`ChronologyAuditReport`] in the
    /// essay root's `local_meta_json`. Fail-closed against `vault_only` documents and future essays.
    pub fn audit_essay_chronology(
        &self,
        essay_query: &str,
    ) -> Result<ChronologyAuditReport, StoreError> {
        let query_clean = essay_query.trim().to_owned();
        if query_clean.is_empty() {
            return Err(StoreError::InvalidInput(
                "essay selector must be non-empty".into(),
            ));
        }
        let query_low = query_clean.to_lowercase();

        #[derive(Clone)]
        struct CandidateMemeBrief {
            meme_id: String,
            label: String,
            statement: String,
            essay_title: String,
            authored_at: i64,
            author_role: String,
            author_label: String,
            witness_block_id: Option<String>,
            is_thesis: bool,
        }

        let (
            target_root,
            target_title,
            target_authored_at,
            target_date_source,
            target_memes,
            prior_memes,
        ) = self.read_only(move |conn| {
            let readable_pred = super::retrieval::READABLE_PREDICATE;
            let root_sql = format!(
                "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'block' AND n.parent_id IS NULL \
                       AND {readable_pred} \
                     ORDER BY n.created_at ASC, n.id ASC"
            );
            let mut r_stmt = conn.prepare(&root_sql)?;
            let roots: Vec<Node> = r_stmt
                .query_map([], row_to_node)?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            let title_of = |n: &Node| -> String {
                if let Ok(Value::Object(lm)) = serde_json::from_str::<Value>(&n.local_meta_json) {
                    if let Some(t) = lm
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return t.to_owned();
                    }
                }
                n.content
                    .lines()
                    .next()
                    .unwrap_or("Untitled Essay")
                    .trim_start_matches('#')
                    .trim()
                    .to_owned()
            };

            let mut matched: Option<(Node, String)> = None;
            for r in &roots {
                let t = title_of(r);
                if r.id == query_clean || t.to_lowercase() == query_low {
                    matched = Some((r.clone(), t));
                    break;
                }
            }
            if matched.is_none() {
                let hits: Vec<(Node, String)> = roots
                    .iter()
                    .filter_map(|r| {
                        let t = title_of(r);
                        if r.id.starts_with(&query_clean) || t.to_lowercase().contains(&query_low) {
                            Some((r.clone(), t))
                        } else {
                            None
                        }
                    })
                    .collect();
                if hits.len() == 1 {
                    matched = Some(hits[0].clone());
                } else if hits.len() > 1 {
                    let names = hits
                        .iter()
                        .take(6)
                        .map(|(_, t)| t.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(StoreError::InvalidInput(format!(
                        "ambiguous essay selector `{query_clean}` matched multiple essays: {names}"
                    )));
                }
            }

            let Some((target_root, target_title)) = matched else {
                return Err(StoreError::PostNotFound(format!(
                    "readable non-vault_only essay matching `{query_clean}` not found"
                )));
            };

            let (target_authored_at, target_date_source) =
                resolve_essay_authored_at_in_conn(conn, &target_root);

            // Resolve dates and titles for all readable essays.
            let mut root_meta: BTreeMap<String, (String, i64)> = BTreeMap::new();
            for r in &roots {
                let t = title_of(r);
                let (dt, _) = resolve_essay_authored_at_in_conn(conn, r);
                root_meta.insert(r.id.clone(), (t, dt));
            }

            // Map every non-`vault_only` block to its owning essay root id.
            let mut block_to_root: BTreeMap<String, String> = BTreeMap::new();
            for r in &roots {
                block_to_root.insert(r.id.clone(), r.id.clone());
            }
            let mut b_stmt = conn.prepare(&format!(
                "SELECT n.id, n.parent_id FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'block' AND n.parent_id IS NOT NULL \
                       AND {readable_pred}"
            ))?;
            for row in
                b_stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            {
                let (bid, pid) = row?;
                if root_meta.contains_key(&pid) {
                    block_to_root.insert(bid, pid);
                }
            }

            // Load active readable `#meme` nodes for standalone definitions.
            let m_sql = format!(
                "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'meme' AND {readable_pred}"
            );
            let mut m_stmt = conn.prepare(&m_sql)?;
            let mut meme_by_id: BTreeMap<String, Node> = BTreeMap::new();
            for mn in m_stmt
                .query_map([], row_to_node)?
                .collect::<rusqlite::Result<Vec<_>>>()?
            {
                if !is_opaque_filename_meme(&mn.content) {
                    meme_by_id.insert(mn.id.clone(), mn);
                }
            }

            let collect_essay_memes = |r: &Node,
                                       essay_title: &str,
                                       authored_at: i64,
                                       conn: &Connection|
             -> Result<Vec<CandidateMemeBrief>, StoreError> {
                let essay_prov = resolve_essay_provenance_in_conn(conn, r);
                let mut out: Vec<CandidateMemeBrief> = Vec::new();
                let mut seen: BTreeSet<String> = BTreeSet::new();
                if let Some(am) = serde_json::from_str::<Value>(&r.local_meta_json)
                    .ok()
                    .and_then(|v| v.get("argument_map").cloned())
                    .and_then(|am| serde_json::from_value::<EssayArgumentMap>(am).ok())
                {
                    let thesis_set: BTreeSet<String> = am.thesis_meme_ids.iter().cloned().collect();
                    for m in &am.memes {
                        if !meme_by_id.contains_key(&m.meme_id) || !seen.insert(m.meme_id.clone()) {
                            continue;
                        }
                        let synth_def = meme_by_id
                            .get(&m.meme_id)
                            .and_then(|n| extract_meme_synthesis(n).definition);
                        let stmt = if !m.statement.trim().is_empty() {
                            m.statement.trim().to_owned()
                        } else if let Some(d) = synth_def {
                            d
                        } else if !m.translation.trim().is_empty() {
                            m.translation.trim().to_owned()
                        } else {
                            m.quote.trim().to_owned()
                        };
                        let blk_prov = super::node_in_tx(conn, &m.block_id)?
                            .map(|bn| resolve_block_provenance_in_conn(conn, &bn, Some(r)))
                            .unwrap_or_else(|| essay_prov.clone());
                        out.push(CandidateMemeBrief {
                            meme_id: m.meme_id.clone(),
                            label: m.label.clone(),
                            statement: stmt,
                            essay_title: essay_title.to_owned(),
                            authored_at,
                            author_role: blk_prov.author_role,
                            author_label: blk_prov.author_label,
                            witness_block_id: Some(m.block_id.clone()),
                            is_thesis: thesis_set.contains(&m.meme_id),
                        });
                    }
                }

                if out.is_empty() {
                    // Fallback for essays tagged via `tagged_with` without a cached argument_map.
                    let mut tg_stmt = conn.prepare(
                        "SELECT a.source_id, a.target_id, a.meta_json FROM arrows a \
                             WHERE a.role = 'associative' AND a.type = 'tagged_with' \
                               AND a.status <> 'pruned' AND a.valid_until IS NULL",
                    )?;
                    let rows = tg_stmt.query_map([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    })?;
                    for row in rows {
                        let (bid, mid, meta_raw) = row?;
                        if block_to_root.get(&bid).map(String::as_str) != Some(r.id.as_str()) {
                            continue;
                        }
                        let Some(mn) = meme_by_id.get(&mid) else {
                            continue;
                        };
                        if !seen.insert(mid.clone()) {
                            continue;
                        }
                        let synth = extract_meme_synthesis(mn);
                        let stmt = synth
                            .definition
                            .or_else(|| {
                                synth
                                    .quote_glosses
                                    .iter()
                                    .find(|g| g.block_id == bid)
                                    .map(|g| g.translation.clone())
                            })
                            .or_else(|| {
                                serde_json::from_str::<Value>(&meta_raw).ok().and_then(|v| {
                                    v.get("rationale")
                                        .and_then(Value::as_str)
                                        .map(str::to_owned)
                                })
                            })
                            .unwrap_or_else(|| format!("#{}", mn.content));
                        let blk_prov = super::node_in_tx(conn, &bid)?
                            .map(|bn| resolve_block_provenance_in_conn(conn, &bn, Some(r)))
                            .unwrap_or_else(|| essay_prov.clone());
                        out.push(CandidateMemeBrief {
                            meme_id: mid,
                            label: mn.content.clone(),
                            statement: stmt,
                            essay_title: essay_title.to_owned(),
                            authored_at,
                            author_role: blk_prov.author_role,
                            author_label: blk_prov.author_label,
                            witness_block_id: Some(bid),
                            is_thesis: false,
                        });
                    }
                }
                Ok(out)
            };

            let target_memes =
                collect_essay_memes(&target_root, &target_title, target_authored_at, conn)?;

            // Collect earlier & same-day peer essays' `#meme`s (`other_authored_at <= target_authored_at`).
            // Never inspect future essays or `vault_only` essays! Self-loops (`newer_id == older_id`)
            // are still blocked in `parse_chronology_audit_json` and arrow persistence, while keeping
            // earlier shared memes eligible as targets for *other* newer memes in the target essay.
            let mut prior_by_meme: BTreeMap<String, CandidateMemeBrief> = BTreeMap::new();
            for r in &roots {
                if r.id == target_root.id {
                    continue;
                }
                let Some((other_title, other_authored_at)) = root_meta.get(&r.id) else {
                    continue;
                };
                if *other_authored_at > target_authored_at {
                    continue;
                }
                let memes = collect_essay_memes(r, other_title, *other_authored_at, conn)?;
                for m in memes {
                    // Keep earliest authored instance of each prior meme so chronology dates reflect
                    // when the claim originally entered the vault.
                    let replace = match prior_by_meme.get(&m.meme_id) {
                        None => true,
                        Some(prev) => {
                            m.authored_at < prev.authored_at
                                || (m.authored_at == prev.authored_at
                                    && m.is_thesis
                                    && !prev.is_thesis)
                        }
                    };
                    if replace {
                        prior_by_meme.insert(m.meme_id.clone(), m);
                    }
                }
            }

            let mut prior_list: Vec<CandidateMemeBrief> = prior_by_meme.into_values().collect();
            prior_list.sort_by(|a, b| {
                a.authored_at
                    .cmp(&b.authored_at)
                    .then_with(|| b.is_thesis.cmp(&a.is_thesis))
                    .then_with(|| a.label.cmp(&b.label))
            });

            Ok((
                target_root,
                target_title,
                target_authored_at,
                target_date_source,
                target_memes,
                prior_list,
            ))
        })?;

        let audited_at = now_ms();
        let target_date_iso = format_epoch_ms_iso_date(target_authored_at);

        // If the essay has no memes yet or there are no earlier/same-day peer memes (e.g. oldest
        // essay in the vault), record an empty clean audit without wasting an LLM call.
        if target_memes.is_empty() || prior_memes.is_empty() {
            let empty_report = ChronologyAuditReport {
                target_doc_id: target_root.id.clone(),
                target_title,
                target_authored_at,
                target_date_iso,
                audited_at,
                compared_earlier_memes: 0,
                contradictions: Vec::new(),
                supersessions: Vec::new(),
                refinements: Vec::new(),
                persisted_arrows: 0,
            };
            let doc_id = target_root.id.clone();
            let report_clone = empty_report.clone();
            self.writer.write_value(move |tx| {
                if let Some(rnode) = super::node_in_tx(tx, &doc_id)? {
                    let mut obj = serde_json::from_str::<Value>(&rnode.local_meta_json)
                        .ok()
                        .and_then(|v| v.as_object().cloned())
                        .unwrap_or_default();
                    obj.insert("authored_at".into(), json!(target_authored_at));
                    obj.insert("date_source".into(), json!(target_date_source));
                    obj.insert(
                        "chronology_audit".into(),
                        serde_json::to_value(&report_clone).unwrap_or(Value::Null),
                    );
                    tx.execute(
                        "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                        params![Value::Object(obj).to_string(), doc_id],
                    )?;
                }
                Ok(())
            })?;
            return Ok(empty_report);
        }

        let routing = self.read_only(load_model_routing_in_conn)?;
        let Some(client) = HttpChatEndpoint::resolve_for_audit(&routing)? else {
            return Err(StoreError::InvalidInput(
                "no `audit` or `compile` model endpoint configured (configure via `stet models set audit ...` or `stet models set compile ...`)"
                    .into(),
            ));
        };
        let clean_model = normalize_optional_model_id(Some(&client.model))?
            .unwrap_or_else(|| client.model.clone());
        let bot_label = derived_bot_label("stet-mcp", Some(&clean_model))?;

        // Rank & cap prior memes to 90 when the corpus grows large.
        let target_stems: BTreeSet<String> = target_memes
            .iter()
            .flat_map(|m| {
                format!("{} {}", m.label, m.statement)
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| w.len() >= 4)
                    .map(|w| stem_word(&w.to_lowercase()))
                    .collect::<Vec<_>>()
            })
            .collect();

        let selected_prior: Vec<CandidateMemeBrief> = if prior_memes.len() <= 90 {
            prior_memes
        } else {
            let mut scored: Vec<(i64, CandidateMemeBrief)> = prior_memes
                .into_iter()
                .map(|m| {
                    let lex = format!("{} {}", m.label, m.statement)
                        .split(|c: char| !c.is_alphanumeric())
                        .filter(|w| w.len() >= 4)
                        .filter(|w| target_stems.contains(&stem_word(&w.to_lowercase())))
                        .count() as i64;
                    let thesis_bonus = if m.is_thesis { 15 } else { 0 };
                    (lex * 10 + thesis_bonus, m)
                })
                .collect();
            scored.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| b.1.authored_at.cmp(&a.1.authored_at))
                    .then_with(|| a.1.label.cmp(&b.1.label))
            });
            scored.into_iter().take(90).map(|(_, m)| m).collect()
        };

        let mut newer_alias_map: BTreeMap<String, String> = BTreeMap::new();
        let mut newer_by_id: BTreeMap<String, CandidateMemeBrief> = BTreeMap::new();
        let mut newer_prompt = String::new();
        for (idx, m) in target_memes.iter().enumerate() {
            let tag = format!("N{}", idx + 1);
            newer_alias_map.insert(tag.clone(), m.meme_id.clone());
            newer_alias_map.insert(tag.to_lowercase(), m.meme_id.clone());
            newer_alias_map.insert(m.label.to_lowercase(), m.meme_id.clone());
            newer_alias_map.insert(m.meme_id.clone(), m.meme_id.clone());
            newer_by_id.insert(m.meme_id.clone(), m.clone());
            let th_mark = if m.is_thesis { " [THESIS]" } else { "" };
            newer_prompt.push_str(&format!(
                "- [{tag}{th_mark}] #{} (by {}: {}) — {}\n",
                m.label,
                m.author_role,
                m.author_label,
                compact_snippet(&m.statement, 360)
            ));
        }

        let mut older_alias_map: BTreeMap<String, String> = BTreeMap::new();
        let mut older_by_id: BTreeMap<String, CandidateMemeBrief> = BTreeMap::new();
        let mut older_prompt = String::new();
        for (idx, m) in selected_prior.iter().enumerate() {
            let tag = format!("O{}", idx + 1);
            older_alias_map.insert(tag.clone(), m.meme_id.clone());
            older_alias_map.insert(tag.to_lowercase(), m.meme_id.clone());
            older_alias_map.insert(m.label.to_lowercase(), m.meme_id.clone());
            older_alias_map.insert(m.meme_id.clone(), m.meme_id.clone());
            older_by_id.insert(m.meme_id.clone(), m.clone());
            let odate = format_epoch_ms_iso_date(m.authored_at);
            let th_mark = if m.is_thesis { " [THESIS]" } else { "" };
            older_prompt.push_str(&format!(
                "- [{tag}{th_mark}] #{} (\"{}\" · {odate} · {}: {}) — {}\n",
                m.label,
                m.essay_title,
                m.author_role,
                m.author_label,
                compact_snippet(&m.statement, 340)
            ));
        }

        let system = concat!(
            "You are Stet's chronological intellectual-evolution and contradiction auditor.\n",
            "Given the standalone `#meme` claims of a NEWER essay (tagged N1, N2, ...) and the standalone `#meme` claims of EARLIER or SAME-DAY PEER essays (tagged O1, O2, ...), detect genuine diachronic tensions, mind-changes, or scope refinements.\n",
            "STRICT PRECISION RULES:\n",
            "- Be intellectually honest and selective! Only report substantive epistemic conflicts, explicit pivots/updates, or genuine scope-narrowing refinements. Do NOT invent false conflicts between unrelated topics or claims that simply agree.\n",
            "- Classify each finding into exactly one `kind`:\n",
            "  1. `contradiction`: The newer `#meme` asserts a claim in genuine unresolved tension or direct contradiction with the earlier/peer `#meme` without explicitly acknowledging or retiring it (a silent contradiction or live doctrinal clash).\n",
            "  2. `supersession`: The newer `#meme` deliberately replaces, updates, reframes, or retires the earlier `#meme` (a mind-change or framework upgrade across time).\n",
            "  3. `refinement`: The newer `#meme` narrows the scope, concedes a cost/boundary, or adds an important caveat qualifying the earlier `#meme` without rejecting its core claim.\n",
            "- Return at most 8 highest-signal findings (or an empty `findings` array if none exist).\n",
            "- In `rationale`, ALWAYS refer to claims by their plain-English `#meme` names or essay titles — NEVER write internal tag codes like `N1`, `N11`, `O4`, or `O13`.\n",
            "Return STRICT JSON ONLY (no markdown fences):\n",
            "{\"action\":\"CHRONOLOGY_AUDIT\",\"findings\":[{\"kind\":\"contradiction\"|\"supersession\"|\"refinement\",\"newer_meme\":\"N1\",\"older_meme\":\"O4\",\"rationale\":\"<1-2 concise sentences stating the exact conflict, pivot, or scope refinement across the two dated essays>\"}]}"
        );

        let user = format!(
            "NEWER ESSAY: \"{target_title}\" [{target_date_iso}]\n\
             Newer essay standalone #memes:\n{newer_prompt}\n\
             EARLIER / SAME-DAY PEER ESSAYS' STANDALONE #MEMES:\n{older_prompt}\n\
             Return the CHRONOLOGY_AUDIT JSON now."
        );

        let raw = call_chat_completion(&client, system, &user, DEFAULT_COMPILER_MAX_TOKENS)
            .map_err(StoreError::InvalidInput)?;
        let parsed_findings = parse_chronology_audit_json(&raw, &newer_alias_map, &older_alias_map)
            .ok_or_else(|| {
                StoreError::InvalidInput(format!(
                    "compiler returned invalid CHRONOLOGY_AUDIT JSON: {}",
                    compact_snippet(&raw, 280)
                ))
            })?;

        let compared_earlier_memes = selected_prior.len();
        let doc_id = target_root.id.clone();
        let target_title_clone = target_title.clone();
        let bot_lbl = bot_label.clone();

        let report = self.writer.write_value(move |tx| {
            let now = audited_at;
            let bot = ensure_derived_actor_in_tx(tx, AuthorRole::Bot, &bot_lbl)?;

            let mut contradictions: Vec<ChronologyFinding> = Vec::new();
            let mut supersessions: Vec<ChronologyFinding> = Vec::new();
            let mut refinements: Vec<ChronologyFinding> = Vec::new();
            let mut persisted_arrows = 0usize;

            for pf in &parsed_findings {
                let Some(newer) = newer_by_id.get(&pf.newer_meme_id) else {
                    continue;
                };
                let Some(older) = older_by_id.get(&pf.older_meme_id) else {
                    continue;
                };
                if newer.meme_id == older.meme_id {
                    continue;
                }
                let (relation_str, arrow_type) = match pf.kind.as_str() {
                    "contradiction" => ("contradicts", ArrowType::Contradicts),
                    "supersession" => ("supersedes", ArrowType::Supersedes),
                    "refinement" => (
                        "stet:concession_on",
                        ArrowType::parse("stet:concession_on").expect("valid namespaced predicate"),
                    ),
                    _ => continue,
                };

                let existing: Option<String> = tx
                    .query_row(
                        "SELECT id FROM arrows \
                         WHERE source_id = ?1 AND target_id = ?2 \
                           AND role = 'associative' AND type = ?3 \
                           AND status <> 'pruned' AND valid_until IS NULL \
                         LIMIT 1",
                        params![newer.meme_id, older.meme_id, arrow_type.as_str()],
                        |r| r.get(0),
                    )
                    .optional()?;

                let aid = match existing {
                    Some(id) => id,
                    None => {
                        let extra_meta = json!({
                            "rationale": pf.rationale,
                            "essay": target_title_clone,
                            "chronology_kind": pf.kind,
                            "newer_essay": target_title_clone,
                            "newer_authored_at": target_authored_at,
                            "older_essay": older.essay_title,
                            "older_authored_at": older.authored_at,
                        });
                        let cand = NewArrow {
                            id: String::new(),
                            source_id: newer.meme_id.clone(),
                            target_id: older.meme_id.clone(),
                            role: ArrowRole::Associative,
                            arrow_type,
                            author_pubkey: bot.pubkey.clone(),
                            status: ArrowStatus::Proposed,
                            rationale: Some(pf.rationale.clone()),
                            meta_json: Some(extra_meta.to_string()),
                            valid_from: target_authored_at,
                            valid_until: None,
                            created_at: now,
                        };
                        let merged = super::merge_meta(
                            json!({ "rationale": pf.rationale }),
                            cand.meta_json.as_deref(),
                        )?;
                        let expected_id = super::signing::compute_arrow_id(&cand, &merged);
                        if super::arrow_in_tx(tx, &expected_id)?.is_some() {
                            expected_id
                        } else {
                            persisted_arrows += 1;
                            insert_arrow_returning_id_in_tx(tx, &cand)?
                        }
                    }
                };

                if let Some(ref wbid) = newer.witness_block_id {
                    upsert_witness_if_source_node_in_tx(tx, wbid, &aid, true, now)?;
                }

                let prov_pair = format_provenance_pair(&newer.author_role, &older.author_role);
                let finding = ChronologyFinding {
                    kind: pf.kind.clone(),
                    relation: relation_str.to_owned(),
                    newer_meme_id: newer.meme_id.clone(),
                    newer_meme_label: newer.label.clone(),
                    newer_essay: target_title_clone.clone(),
                    newer_authored_at: target_authored_at,
                    newer_author_role: Some(newer.author_role.clone()),
                    newer_author_label: Some(newer.author_label.clone()),
                    older_meme_id: older.meme_id.clone(),
                    older_meme_label: older.label.clone(),
                    older_essay: older.essay_title.clone(),
                    older_authored_at: older.authored_at,
                    older_author_role: Some(older.author_role.clone()),
                    older_author_label: Some(older.author_label.clone()),
                    provenance_pair: Some(prov_pair),
                    rationale: pf.rationale.clone(),
                    arrow_id: Some(aid),
                };
                match pf.kind.as_str() {
                    "contradiction" => contradictions.push(finding),
                    "supersession" => supersessions.push(finding),
                    _ => refinements.push(finding),
                }
            }

            let report = ChronologyAuditReport {
                target_doc_id: doc_id.clone(),
                target_title: target_title_clone,
                target_authored_at,
                target_date_iso,
                audited_at: now,
                compared_earlier_memes,
                contradictions,
                supersessions,
                refinements,
                persisted_arrows,
            };

            if let Some(rnode) = super::node_in_tx(tx, &doc_id)? {
                let mut obj = serde_json::from_str::<Value>(&rnode.local_meta_json)
                    .ok()
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                obj.insert("authored_at".into(), json!(target_authored_at));
                obj.insert("date_source".into(), json!(target_date_source));
                let report_val = serde_json::to_value(&report).unwrap_or(Value::Null);
                obj.insert("chronology_audit".into(), report_val.clone());
                if let Some(am_obj) = obj.get_mut("argument_map").and_then(Value::as_object_mut) {
                    am_obj.insert("authored_at".into(), json!(target_authored_at));
                    am_obj.insert(
                        "date_iso".into(),
                        json!(format_epoch_ms_iso_date(target_authored_at)),
                    );
                    am_obj.insert("chronology_audit".into(), report_val);
                }
                tx.execute(
                    "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                    params![Value::Object(obj).to_string(), doc_id],
                )?;
            }

            Ok(report)
        })?;

        Ok(report)
    }

    /// Export a unified overlapping pure-`#meme` argument web across one or more analyzed essays.
    ///
    /// Every node in the returned [`MemeArgumentWeb`] is a raw `#meme` carrying merged verbatim
    /// quotes + AI translations from every selected essay that voices it; every argumentative role
    /// (`stet:thesis_of`, `stet:premise_of`, `stet:evidence_for`, `stet:objection_to`,
    /// `stet:rebuttal_to`, `stet:concession_on`, `stet:falsifier_of`, `supersedes`,
    /// `synthesizes`, `abstracts`, `supports`, `contradicts`, `aliases`) is represented purely as
    /// directed edges with essay witness provenance. Fail-closed against `vault_only` documents.
    pub fn export_meme_argument_web(
        &self,
        essay_filters: &[String],
    ) -> Result<MemeArgumentWeb, StoreError> {
        let filters: Vec<String> = essay_filters
            .iter()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        self.read_only(move |conn| {
            let readable_pred = super::retrieval::READABLE_PREDICATE;
            let root_sql = format!(
                "SELECT {NODE_COLUMNS} FROM nodes n \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE n.kind = 'block' AND n.parent_id IS NULL \
                   AND {readable_pred} \
                 ORDER BY n.created_at ASC, n.id ASC"
            );
            let mut r_stmt = conn.prepare(&root_sql)?;
            let all_roots: Vec<Node> = r_stmt
                .query_map([], row_to_node)?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            let title_of = |n: &Node| -> String {
                if let Ok(Value::Object(lm)) = serde_json::from_str::<Value>(&n.local_meta_json) {
                    if let Some(t) = lm
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return t.to_owned();
                    }
                }
                n.content
                    .lines()
                    .next()
                    .unwrap_or("Untitled Essay")
                    .trim_start_matches('#')
                    .trim()
                    .to_owned()
            };

            let mut root_titles: BTreeMap<String, String> = BTreeMap::new();
            let mut root_authored: BTreeMap<String, (i64, String)> = BTreeMap::new();
            let mut root_nodes_by_id: BTreeMap<String, Node> = BTreeMap::new();
            let mut root_provenance: BTreeMap<String, QuoteProvenance> = BTreeMap::new();
            let mut root_prov_by_title: BTreeMap<String, QuoteProvenance> = BTreeMap::new();
            let mut all_root_cached_meme_blocks: Vec<(String, String)> = Vec::new();
            let mut selected_roots: Vec<(Node, String, i64, String, Option<EssayArgumentMap>)> =
                Vec::new();
            for r in all_roots {
                let title = title_of(&r);
                let (authored_at, date_source) = resolve_essay_authored_at_in_conn(conn, &r);
                let prov = resolve_essay_provenance_in_conn(conn, &r);
                root_titles.insert(r.id.clone(), title.clone());
                root_authored.insert(r.id.clone(), (authored_at, date_source.clone()));
                root_provenance.insert(r.id.clone(), prov.clone());
                root_prov_by_title.insert(title.clone(), prov);
                root_nodes_by_id.insert(r.id.clone(), r.clone());
                let cached = serde_json::from_str::<Value>(&r.local_meta_json)
                    .ok()
                    .and_then(|v| v.get("argument_map").cloned())
                    .and_then(|am| serde_json::from_value::<EssayArgumentMap>(am).ok())
                    .filter(|m| !m.memes.is_empty());
                if let Some(ref am) = cached {
                    for m in &am.memes {
                        all_root_cached_meme_blocks.push((m.meme_id.clone(), m.block_id.clone()));
                    }
                }

                let matches = if filters.is_empty() {
                    cached.is_some()
                } else {
                    let tlow = title.to_lowercase();
                    filters.iter().any(|f| {
                        r.id == *f || r.id.starts_with(f) || tlow == *f || tlow.contains(f)
                    })
                };
                if matches {
                    selected_roots.push((r, title, authored_at, date_source, cached));
                }
            }
            // Sort selected essays chronologically oldest -> newest.
            selected_roots.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.1.cmp(&b.1)));

            let selected_doc_ids: BTreeSet<String> = selected_roots
                .iter()
                .map(|(r, _, _, _, _)| r.id.clone())
                .collect();
            let selected_titles: BTreeSet<String> = selected_roots
                .iter()
                .map(|(_, t, _, _, _)| t.clone())
                .collect();
            let essay_authored_by_title: BTreeMap<String, i64> = selected_roots
                .iter()
                .map(|(_, t, dt, _, _)| (t.clone(), *dt))
                .collect();

            // Map every readable block_id -> (owning essay title, authored_at, root_id) for provenance.
            let mut block_to_essay: BTreeMap<String, String> = BTreeMap::new();
            let mut block_to_authored: BTreeMap<String, i64> = BTreeMap::new();
            let mut block_to_root_id: BTreeMap<String, String> = BTreeMap::new();
            for (rid, title) in &root_titles {
                block_to_essay.insert(rid.clone(), title.clone());
                block_to_root_id.insert(rid.clone(), rid.clone());
                if let Some((dt, _)) = root_authored.get(rid) {
                    block_to_authored.insert(rid.clone(), *dt);
                }
            }
            let mut b_stmt = conn.prepare(&format!(
                "SELECT n.id, n.parent_id FROM nodes n \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE n.kind = 'block' AND n.parent_id IS NOT NULL \
                   AND {readable_pred}"
            ))?;
            let b_rows =
                b_stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in b_rows {
                let (bid, pid) = row?;
                if let Some(title) = root_titles.get(&pid) {
                    block_to_essay.insert(bid.clone(), title.clone());
                    block_to_root_id.insert(bid.clone(), pid.clone());
                }
                if let Some((dt, _)) = root_authored.get(&pid) {
                    block_to_authored.insert(bid, *dt);
                }
            }

            // Track `#meme` IDs backed by at least one currently readable essay in `all_roots`
            // (never exposing a `#meme`'s definition/formula whose sole witnessing essay was
            // demoted to `vault_only`, `off_the_record`, or `pruned`).
            let mut meme_backed_by_all_roots: BTreeSet<String> = BTreeSet::new();
            for (mid, bid) in all_root_cached_meme_blocks {
                if block_to_essay.contains_key(&bid) {
                    meme_backed_by_all_roots.insert(mid);
                }
            }

            // Collect participating `#meme` IDs, per-meme essay memberships, and `stet:thesis_of`.
            let mut meme_essays: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            let mut meme_thesis_of: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            let mut essay_theses: BTreeMap<String, Vec<String>> = BTreeMap::new();
            let mut active_meme_ids: BTreeSet<String> = BTreeSet::new();

            for (root, title, _, _, cached) in &selected_roots {
                if let Some(am) = cached {
                    for m in &am.memes {
                        if block_to_essay.contains_key(&m.block_id) {
                            active_meme_ids.insert(m.meme_id.clone());
                            meme_essays
                                .entry(m.meme_id.clone())
                                .or_default()
                                .insert(title.clone());
                        }
                    }
                    for tid in &am.thesis_meme_ids {
                        active_meme_ids.insert(tid.clone());
                        meme_essays
                            .entry(tid.clone())
                            .or_default()
                            .insert(title.clone());
                        meme_thesis_of
                            .entry(tid.clone())
                            .or_default()
                            .insert(title.clone());
                        let entry = essay_theses.entry(root.id.clone()).or_default();
                        if !entry.contains(tid) {
                            entry.push(tid.clone());
                        }
                    }
                    // Also pull in cross-essay target `#meme`s directly linked from this essay's relations.
                    for rel in &am.relations {
                        if rel.relation != "stet:thesis_of" {
                            active_meme_ids.insert(rel.target_id.clone());
                        }
                    }
                }
            }

            // Also honor persisted `stet:thesis_of` arrows in SQLCipher for readable docs.
            let mut th_stmt = conn.prepare(
                "SELECT source_id, target_id FROM arrows \
                 WHERE role = 'associative' AND type = 'stet:thesis_of' \
                   AND status <> 'pruned' AND valid_until IS NULL",
            )?;
            let th_rows =
                th_stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in th_rows {
                let (mid, did) = row?;
                if root_titles.contains_key(&did) {
                    meme_backed_by_all_roots.insert(mid.clone());
                }
                if selected_doc_ids.contains(&did) {
                    if let Some(title) = root_titles.get(&did) {
                        active_meme_ids.insert(mid.clone());
                        meme_essays
                            .entry(mid.clone())
                            .or_default()
                            .insert(title.clone());
                        meme_thesis_of
                            .entry(mid.clone())
                            .or_default()
                            .insert(title.clone());
                        let entry = essay_theses.entry(did).or_default();
                        if !entry.contains(&mid) {
                            entry.push(mid);
                        }
                    }
                }
            }

            // Enrich `meme_essays` and `meme_backed_by_all_roots` from active `tagged_with` arrows.
            let mut tg_stmt = conn.prepare(
                "SELECT source_id, target_id FROM arrows \
                 WHERE role = 'associative' AND type = 'tagged_with' \
                   AND status <> 'pruned' AND valid_until IS NULL",
            )?;
            let tg_rows =
                tg_stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in tg_rows {
                let (bid, mid) = row?;
                if let Some(title) = block_to_essay.get(&bid) {
                    meme_backed_by_all_roots.insert(mid.clone());
                    if active_meme_ids.contains(&mid) && selected_titles.contains(title) {
                        meme_essays.entry(mid).or_default().insert(title.clone());
                    }
                }
            }

            // Load active readable `#meme` nodes.
            let m_sql = format!(
                "SELECT {NODE_COLUMNS} FROM nodes n \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE n.kind = 'meme' AND {readable_pred}"
            );
            let mut m_stmt = conn.prepare(&m_sql)?;
            let all_meme_nodes: Vec<Node> = m_stmt
                .query_map([], row_to_node)?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            let mut readable_meme_ids: BTreeSet<String> = BTreeSet::new();
            let mut id_to_label: BTreeMap<String, String> = BTreeMap::new();
            let mut web_memes: Vec<WebMemeNode> = Vec::new();
            for mn in all_meme_nodes {
                if is_opaque_filename_meme(&mn.content) {
                    continue;
                }
                let synth = extract_meme_synthesis(&mn);
                let has_readable_quote_in_all_roots = synth
                    .quote_glosses
                    .iter()
                    .any(|g| block_to_essay.contains_key(&g.block_id));
                let is_backed =
                    meme_backed_by_all_roots.contains(&mn.id) || has_readable_quote_in_all_roots;
                if !is_backed {
                    continue;
                }
                readable_meme_ids.insert(mn.id.clone());
                if !active_meme_ids.contains(&mn.id) {
                    continue;
                }
                let mut essays_set = meme_essays.remove(&mn.id).unwrap_or_default();
                let mut quotes: Vec<MemeQuoteGloss> = Vec::new();
                for mut g in synth.quote_glosses {
                    // Fail-closed: only keep quotes from readable non-`vault_only` blocks.
                    let Some(owner_essay) = block_to_essay.get(&g.block_id) else {
                        continue;
                    };
                    if g.essay.is_none() {
                        g.essay = Some(owner_essay.clone());
                    }
                    if let Some(&bdt) = block_to_authored.get(&g.block_id) {
                        g.authored_at = Some(bdt);
                    }
                    // Always resolve fresh quote-level speaker/model provenance from SQLCipher block + essay root!
                    let owner_root = block_to_root_id
                        .get(&g.block_id)
                        .and_then(|rid| root_nodes_by_id.get(rid));
                    if let Some(bnode) = super::node_in_tx(conn, &g.block_id)? {
                        let qprov = resolve_block_provenance_in_conn(conn, &bnode, owner_root);
                        g.author_role = Some(qprov.author_role);
                        g.author_label = Some(qprov.author_label);
                        g.traced = Some(qprov.traced);
                        g.provenance_source = Some(qprov.provenance_source);
                    }
                    if selected_titles.is_empty() || selected_titles.contains(owner_essay) {
                        essays_set.insert(owner_essay.clone());
                        quotes.push(g);
                    }
                }
                quotes.sort_by(|a, b| {
                    a.authored_at
                        .unwrap_or(i64::MAX)
                        .cmp(&b.authored_at.unwrap_or(i64::MAX))
                        .then_with(|| a.essay.cmp(&b.essay))
                });
                let (grounding, authors, human_quote_count, model_quote_count) =
                    classify_meme_grounding(&quotes);
                id_to_label.insert(mn.id.clone(), mn.content.clone());
                let mut essays_vec: Vec<String> = essays_set.into_iter().collect();
                essays_vec.sort_by(|a, b| {
                    essay_authored_by_title
                        .get(a)
                        .copied()
                        .unwrap_or(i64::MAX)
                        .cmp(&essay_authored_by_title.get(b).copied().unwrap_or(i64::MAX))
                        .then_with(|| a.cmp(b))
                });
                let thesis_vec: Vec<String> = meme_thesis_of
                    .remove(&mn.id)
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                let mut seen_times: Vec<i64> = quotes
                    .iter()
                    .filter_map(|q| q.authored_at)
                    .chain(
                        essays_vec
                            .iter()
                            .filter_map(|t| essay_authored_by_title.get(t).copied()),
                    )
                    .collect();
                seen_times.sort();
                let first_seen_at = seen_times.first().copied();
                let latest_seen_at = seen_times.last().copied();
                web_memes.push(WebMemeNode {
                    id: mn.id,
                    label: mn.content,
                    definition: synth.definition,
                    formula: synth.formula,
                    first_seen_at,
                    latest_seen_at,
                    grounding,
                    authors,
                    human_quote_count,
                    model_quote_count,
                    essays: essays_vec,
                    thesis_of_essays: thesis_vec,
                    quotes,
                });
            }
            web_memes.sort_by(|a, b| {
                b.essays
                    .len()
                    .cmp(&a.essays.len())
                    .then_with(|| b.thesis_of_essays.len().cmp(&a.thesis_of_essays.len()))
                    .then_with(|| a.label.cmp(&b.label))
            });
            let valid_meme_ids: BTreeSet<String> = web_memes.iter().map(|m| m.id.clone()).collect();

            // Load witness essay attribution for arrows (`arrow_id -> set of essay titles`).
            let mut arrow_essays: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            let mut w_stmt = conn.prepare(
                "SELECT arrow_id, content_node_id FROM arrow_witnesses WHERE survived = 1",
            )?;
            let w_rows =
                w_stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in w_rows {
                let (aid, cnode) = row?;
                if let Some(title) = block_to_essay.get(&cnode) {
                    if selected_titles.is_empty() || selected_titles.contains(title) {
                        arrow_essays.entry(aid).or_default().insert(title.clone());
                    }
                }
            }

            // Load all associative `#meme -> #meme` argumentative & equivalence edges between active memes.
            let mut e_stmt = conn.prepare(
                "SELECT id, source_id, target_id, type, meta_json, valid_from, valid_until FROM arrows \
                 WHERE role = 'associative' AND status <> 'pruned' AND valid_until IS NULL \
                   AND type IN ('stet:premise_of','stet:evidence_for','stet:objection_to',\
                                'stet:rebuttal_to','stet:concession_on','stet:falsifier_of',\
                                'stet:entails','supersedes','synthesizes','abstracts','supports',\
                                'contradicts','aliases')",
            )?;
            let e_rows = e_stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                ))
            })?;

            let mut web_edges: Vec<WebMemeEdge> = Vec::new();
            let mut seen_edge_triples: BTreeSet<(String, String, String)> = BTreeSet::new();
            for row in e_rows {
                let (aid, sid, tid, rtype, meta_raw, valid_from, valid_until) = row?;
                if !valid_meme_ids.contains(&sid) || !valid_meme_ids.contains(&tid) || sid == tid {
                    continue;
                }
                if !seen_edge_triples.insert((sid.clone(), tid.clone(), rtype.clone())) {
                    continue;
                }
                let meta_val = serde_json::from_str::<Value>(&meta_raw).ok();
                let rationale = meta_val
                    .as_ref()
                    .and_then(|v| v.get("rationale").and_then(Value::as_str))
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                let chronology_kind = meta_val
                    .as_ref()
                    .and_then(|v| v.get("chronology_kind").and_then(Value::as_str))
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                let mut essays_set = arrow_essays.remove(&aid).unwrap_or_default();
                if let Some(em) = meta_val
                    .as_ref()
                    .and_then(|v| v.get("essay").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if selected_titles.is_empty() || selected_titles.contains(em) {
                        essays_set.insert(em.to_owned());
                    }
                }
                web_edges.push(WebMemeEdge {
                    id: aid,
                    source_label: id_to_label.get(&sid).cloned().unwrap_or_default(),
                    target_label: id_to_label.get(&tid).cloned().unwrap_or_default(),
                    source_id: sid,
                    target_id: tid,
                    relation: rtype,
                    rationale,
                    valid_from,
                    valid_until,
                    chronology_kind,
                    essays: essays_set.into_iter().collect(),
                });
            }

            // Collect deduplicated chronological findings cached across selected essays.
            let mut chronology_findings: Vec<ChronologyFinding> = Vec::new();
            let mut seen_findings: BTreeSet<(String, String, String)> = BTreeSet::new();
            for (r, _, _, _, _) in &selected_roots {
                let audit_opt = serde_json::from_str::<Value>(&r.local_meta_json)
                    .ok()
                    .and_then(|v| v.get("chronology_audit").cloned())
                    .and_then(|ca| serde_json::from_value::<ChronologyAuditReport>(ca).ok());
                if let Some(audit) = audit_opt {
                    for mut f in audit
                        .contradictions
                        .into_iter()
                        .chain(audit.supersessions.into_iter())
                        .chain(audit.refinements.into_iter())
                    {
                        if !valid_meme_ids.contains(&f.newer_meme_id)
                            || !readable_meme_ids.contains(&f.older_meme_id)
                        {
                            continue;
                        }
                        let Some(op) = root_prov_by_title.get(&f.older_essay) else {
                            continue;
                        };
                        if let Some(ref aid) = f.arrow_id {
                            if is_arrow_pruned_in_conn(conn, aid)? {
                                continue;
                            }
                        }
                        if f.newer_author_role.is_none() {
                            if let Some(np) = root_prov_by_title.get(&f.newer_essay) {
                                f.newer_author_role = Some(np.author_role.clone());
                                f.newer_author_label = Some(np.author_label.clone());
                            }
                        }
                        if f.older_author_role.is_none() {
                            f.older_author_role = Some(op.author_role.clone());
                            f.older_author_label = Some(op.author_label.clone());
                        }
                        if f.provenance_pair.is_none() {
                            let nr = f.newer_author_role.as_deref().unwrap_or("unverified");
                            let or = f.older_author_role.as_deref().unwrap_or("unverified");
                            f.provenance_pair = Some(format_provenance_pair(nr, or));
                        }
                        if seen_findings.insert((
                            f.newer_meme_id.clone(),
                            f.older_meme_id.clone(),
                            f.relation.clone(),
                        )) {
                            chronology_findings.push(f);
                        }
                    }
                }
            }
            chronology_findings.sort_by(|a, b| {
                a.newer_authored_at
                    .cmp(&b.newer_authored_at)
                    .then_with(|| a.kind.cmp(&b.kind))
                    .then_with(|| a.newer_meme_label.cmp(&b.newer_meme_label))
            });

            let overlapping_meme_count = web_memes.iter().filter(|m| m.essays.len() >= 2).count();
            let essays_summary: Vec<WebEssaySummary> = selected_roots
                .into_iter()
                .map(|(r, title, authored_at, date_source, _)| {
                    let count = web_memes
                        .iter()
                        .filter(|m| m.essays.contains(&title))
                        .count();
                    let mut thesis_ids = essay_theses.remove(&r.id).unwrap_or_default();
                    thesis_ids.retain(|id| valid_meme_ids.contains(id));
                    let prov = root_provenance.remove(&r.id).unwrap_or_else(|| QuoteProvenance {
                        author_role: "unverified".to_owned(),
                        author_label: "unverified import".to_owned(),
                        traced: false,
                        provenance_source: "unverified_import".to_owned(),
                    });
                    WebEssaySummary {
                        doc_id: r.id,
                        title,
                        authored_at,
                        date_iso: format_epoch_ms_iso_date(authored_at),
                        date_source,
                        author_role: prov.author_role,
                        author_label: prov.author_label,
                        traced: prov.traced,
                        provenance_source: prov.provenance_source,
                        thesis_meme_ids: thesis_ids,
                        meme_count: count,
                    }
                })
                .collect();

            Ok(MemeArgumentWeb {
                essays: essays_summary,
                memes: web_memes,
                edges: web_edges,
                overlapping_meme_count,
                chronology_findings,
            })
        })
    }
}

/// Speaker/model provenance resolved for a single essay, block, or verbatim quote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuoteProvenance {
    /// `"human"` | `"human_accepted_ai"` | `"bot"` | `"external"` | `"unverified"`
    pub author_role: String,
    /// Specific person, model, or external source (e.g. `"Peter Wei"`, `"claude-opus"`, `"Gemini"`).
    pub author_label: String,
    /// `true` iff backed by a verified `stet.trace.v1` biometric keystroke proof.
    pub traced: bool,
    /// `"keystroke_trace"` | `"actor_signature"` | `"cli_override"` | `"yaml_frontmatter"` |
    /// `"inline_attribution"` | `"unverified_import"`
    pub provenance_source: String,
}

/// One raw `#meme` occurrence anchored to a standalone self-contained statement and a verified
/// verbatim quote + AI translation in an essay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EssayMemeItem {
    pub meme_id: String,
    pub label: String,
    #[serde(default)]
    pub statement: String,
    pub reused: bool,
    pub block_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    pub quote: String,
    pub translation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formula: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traced: Option<bool>,
}

/// One directed argumentative or epistemic relation (`stet:thesis_of`, `stet:premise_of`,
/// `stet:evidence_for`, `stet:objection_to`, `stet:rebuttal_to`, `stet:concession_on`,
/// `stet:falsifier_of`, `supersedes`, `synthesizes`, `abstracts`, `aliases`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemeRelationItem {
    pub source_meme_id: String,
    pub source_label: String,
    pub target_id: String,
    pub target_label: String,
    pub relation: String,
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub witness_block_id: Option<String>,
}

/// One chronological contradiction, supersession (mind-change), or scope refinement detected
/// between a newer essay's `#meme` and an earlier (or same-day peer) essay's `#meme`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChronologyFinding {
    pub kind: String,
    pub relation: String,
    pub newer_meme_id: String,
    pub newer_meme_label: String,
    pub newer_essay: String,
    pub newer_authored_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_author_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_author_label: Option<String>,
    pub older_meme_id: String,
    pub older_meme_label: String,
    pub older_essay: String,
    pub older_authored_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older_author_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older_author_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_pair: Option<String>,
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arrow_id: Option<String>,
}

/// Result of auditing a newer essay's `#meme` claims against earlier/peer vault `#meme`s.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChronologyAuditReport {
    pub target_doc_id: String,
    pub target_title: String,
    pub target_authored_at: i64,
    pub target_date_iso: String,
    pub audited_at: i64,
    pub compared_earlier_memes: usize,
    pub contradictions: Vec<ChronologyFinding>,
    pub supersessions: Vec<ChronologyFinding>,
    pub refinements: Vec<ChronologyFinding>,
    pub persisted_arrows: usize,
}

/// Pure-meme decomposition of a single essay: raw `#meme` nodes + argumentative relations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EssayArgumentMap {
    pub doc_id: String,
    pub title: String,
    #[serde(default)]
    pub authored_at: i64,
    #[serde(default)]
    pub date_iso: String,
    #[serde(default)]
    pub author_role: String,
    #[serde(default)]
    pub author_label: String,
    #[serde(default)]
    pub traced: bool,
    #[serde(default)]
    pub provenance_source: String,
    pub model: String,
    pub analyzed_at: i64,
    pub thesis_meme_ids: Vec<String>,
    pub memes: Vec<EssayMemeItem>,
    pub relations: Vec<MemeRelationItem>,
    pub reused_memes: usize,
    pub minted_memes: usize,
    pub persisted_arrows: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chronology_audit: Option<ChronologyAuditReport>,
}

/// Essay summary inside a multi-essay [`MemeArgumentWeb`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebEssaySummary {
    pub doc_id: String,
    pub title: String,
    #[serde(default)]
    pub authored_at: i64,
    #[serde(default)]
    pub date_iso: String,
    #[serde(default)]
    pub date_source: String,
    #[serde(default)]
    pub author_role: String,
    #[serde(default)]
    pub author_label: String,
    #[serde(default)]
    pub traced: bool,
    #[serde(default)]
    pub provenance_source: String,
    pub thesis_meme_ids: Vec<String>,
    pub meme_count: usize,
}

/// Raw `#meme` node inside a multi-essay [`MemeArgumentWeb`] carrying merged verbatim quotes + AI
/// translations across every essay that voices it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebMemeNode {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formula: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_seen_at: Option<i64>,
    #[serde(default)]
    pub grounding: String,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub human_quote_count: usize,
    #[serde(default)]
    pub model_quote_count: usize,
    pub essays: Vec<String>,
    pub thesis_of_essays: Vec<String>,
    pub quotes: Vec<MemeQuoteGloss>,
}

/// Directed `#meme -> #meme` argumentative or equivalence relation inside a [`MemeArgumentWeb`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebMemeEdge {
    pub id: String,
    pub source_id: String,
    pub source_label: String,
    pub target_id: String,
    pub target_label: String,
    pub relation: String,
    pub rationale: String,
    #[serde(default)]
    pub valid_from: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chronology_kind: Option<String>,
    pub essays: Vec<String>,
}

/// Unified overlapping pure-`#meme` argument web across multiple essays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemeArgumentWeb {
    pub essays: Vec<WebEssaySummary>,
    pub memes: Vec<WebMemeNode>,
    pub edges: Vec<WebMemeEdge>,
    pub overlapping_meme_count: usize,
    #[serde(default)]
    pub chronology_findings: Vec<ChronologyFinding>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedChronologyFinding {
    pub kind: String,
    pub newer_meme_id: String,
    pub older_meme_id: String,
    pub rationale: String,
}

/// Strictly parse `CHRONOLOGY_AUDIT` JSON output from the compiler LLM.
pub fn parse_chronology_audit_json(
    raw: &str,
    newer_alias_map: &BTreeMap<String, String>,
    older_alias_map: &BTreeMap<String, String>,
) -> Option<Vec<ParsedChronologyFinding>> {
    let cleaned = strip_json_fence(raw);
    if cleaned.is_empty() {
        return None;
    }
    let parsed: Value = serde_json::from_str(cleaned)
        .or_else(|_| {
            let start = cleaned.find('{').ok_or(())?;
            let end = cleaned.rfind('}').ok_or(())?;
            if end <= start {
                return Err(());
            }
            serde_json::from_str(&cleaned[start..=end]).map_err(|_| ())
        })
        .ok()?;
    let obj = parsed.as_object()?;
    let action = obj
        .get("action")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_default();
    if action != "CHRONOLOGY_AUDIT" {
        return None;
    }
    let arr = obj.get("findings").and_then(Value::as_array)?;

    let resolve_ref = |raw_ref: &str, map: &BTreeMap<String, String>| -> Option<String> {
        let trimmed = raw_ref
            .trim()
            .trim_matches(|c: char| matches!(c, '[' | ']' | '#'))
            .trim();
        if let Some(id) = map.get(trimmed) {
            return Some(id.clone());
        }
        let low = trimmed.to_lowercase();
        if let Some(id) = map.get(&low) {
            return Some(id.clone());
        }
        if let Some(tok) = trimmed.split_whitespace().next() {
            let clean_tok = tok.trim_matches(|c: char| matches!(c, '[' | ']' | ':' | ','));
            if let Some(id) = map
                .get(clean_tok)
                .or_else(|| map.get(&clean_tok.to_lowercase()))
            {
                return Some(id.clone());
            }
        }
        None
    };

    let mut out = Vec::new();
    let mut seen: BTreeSet<(String, String, String)> = BTreeSet::new();
    for entry in arr {
        let Some(map) = entry.as_object() else {
            continue;
        };
        let kind = match map
            .get("kind")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("contradiction" | "contradicts" | "tension") => "contradiction",
            Some("supersession" | "supersedes" | "pivot" | "mind_change") => "supersession",
            Some("refinement" | "concession" | "stet:concession_on" | "qualification") => {
                "refinement"
            }
            _ => continue,
        };
        let Some(newer_raw) = map.get("newer_meme").and_then(Value::as_str) else {
            continue;
        };
        let Some(older_raw) = map.get("older_meme").and_then(Value::as_str) else {
            continue;
        };
        let Some(newer_id) = resolve_ref(newer_raw, newer_alias_map) else {
            continue;
        };
        let Some(older_id) = resolve_ref(older_raw, older_alias_map) else {
            continue;
        };
        if newer_id == older_id {
            continue;
        }
        let Some(rationale) = map
            .get("rationale")
            .and_then(Value::as_str)
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| s.chars().count() >= 12)
        else {
            continue;
        };
        if !seen.insert((newer_id.clone(), older_id.clone(), kind.to_owned())) {
            continue;
        }
        out.push(ParsedChronologyFinding {
            kind: kind.to_owned(),
            newer_meme_id: newer_id,
            older_meme_id: older_id,
            rationale: rationale.chars().take(380).collect(),
        });
        if out.len() >= 10 {
            break;
        }
    }

    Some(out)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Convert Gregorian `(year, month, day)` to days since `1970-01-01` (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    if !(1970..=2200).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let dim = days_in_month(year, month);
    if day < 1 || day > dim {
        return None;
    }
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + (doe as i64) - 719_468)
}

/// Convert days since `1970-01-01` to Gregorian `(year, month, day)`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

/// Format a Unix epoch millisecond timestamp as a UTC `YYYY-MM-DD` ISO date string.
pub fn format_epoch_ms_iso_date(epoch_ms: i64) -> String {
    if epoch_ms <= 0 {
        return "undated".to_owned();
    }
    let days = epoch_ms.div_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn parse_month_name(tok: &str) -> Option<u32> {
    let clean = tok
        .trim()
        .trim_matches(|c: char| !c.is_ascii_alphabetic())
        .to_ascii_lowercase();
    match clean.as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn find_iso_ymd_in_str(raw: &str) -> Option<(i64, u32, u32)> {
    let bytes = raw.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    for i in 0..=(bytes.len() - 10) {
        if bytes[i..i + 4].iter().all(u8::is_ascii_digit)
            && (bytes[i + 4] == b'-' || bytes[i + 4] == b'/')
            && bytes[i + 5..i + 7].iter().all(u8::is_ascii_digit)
            && bytes[i + 7] == bytes[i + 4]
            && bytes[i + 8..i + 10].iter().all(u8::is_ascii_digit)
        {
            let before_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let after_ok = i + 10 == bytes.len() || !bytes[i + 10].is_ascii_digit();
            if before_ok && after_ok {
                let y: i64 = raw[i..i + 4].parse().ok()?;
                let m: u32 = raw[i + 5..i + 7].parse().ok()?;
                let d: u32 = raw[i + 8..i + 10].parse().ok()?;
                if days_from_civil(y, m, d).is_some() {
                    return Some((y, m, d));
                }
            }
        }
    }
    None
}

fn parse_date_string_ms(raw: &str, mtime_hint_ms: Option<i64>) -> Option<i64> {
    let cleaned = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '*' | '_'))
        .trim();
    if cleaned.is_empty() {
        return None;
    }
    // 1. Exact `YYYY-MM-DD` (or `YYYY/MM/DD`) anywhere inside the value.
    if let Some((y, m, d)) = find_iso_ymd_in_str(cleaned) {
        return days_from_civil(y, m, d).map(|days| days * 86_400_000);
    }

    let resolve_year_month = |y: i64, m: u32| -> Option<i64> {
        if let Some(mt) = mtime_hint_ms.filter(|&v| v > 0) {
            let (my, mm, md) = civil_from_days(mt.div_euclid(86_400_000));
            if my == y && mm == m {
                return days_from_civil(my, mm, md).map(|days| days * 86_400_000);
            }
        }
        days_from_civil(y, m, 1).map(|days| days * 86_400_000)
    };

    // 2. `YYYY-MM`
    let b = cleaned.as_bytes();
    if b.len() >= 7
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
    {
        if let (Ok(y), Ok(m)) = (cleaned[0..4].parse::<i64>(), cleaned[5..7].parse::<u32>()) {
            if let Some(ms) = resolve_year_month(y, m) {
                return Some(ms);
            }
        }
    }

    // 3. Natural English month forms: `"April 13, 2026"`, `"13 April 2026"`, `"April 2026"`.
    let tokens: Vec<&str> = cleaned
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .filter(|s| !s.is_empty())
        .collect();
    for (idx, tok) in tokens.iter().enumerate() {
        let Some(month) = parse_month_name(tok) else {
            continue;
        };
        // `Month Day Year`
        if idx + 2 < tokens.len() {
            let d_str = tokens[idx + 1].trim_end_matches(|c: char| !c.is_ascii_digit());
            if let (Ok(d), Ok(y)) = (d_str.parse::<u32>(), tokens[idx + 2].parse::<i64>()) {
                if let Some(days) = days_from_civil(y, month, d) {
                    return Some(days * 86_400_000);
                }
            }
        }
        // `Day Month Year`
        if idx >= 1 && idx + 1 < tokens.len() {
            let d_str = tokens[idx - 1].trim_end_matches(|c: char| !c.is_ascii_digit());
            if let (Ok(d), Ok(y)) = (d_str.parse::<u32>(), tokens[idx + 1].parse::<i64>()) {
                if let Some(days) = days_from_civil(y, month, d) {
                    return Some(days * 86_400_000);
                }
            }
        }
        // `Month Year`
        if idx + 1 < tokens.len() {
            if let Ok(y) = tokens[idx + 1].parse::<i64>() {
                if let Some(ms) = resolve_year_month(y, month) {
                    return Some(ms);
                }
            }
        }
    }
    None
}

fn strip_ascii_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.as_bytes().get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix.as_bytes()) {
        // Safe: `prefix` is pure ASCII and matched byte-for-byte, so `prefix.len()` is a UTF-8 char boundary.
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// Extract an essay's true authoring timestamp (UTC epoch ms) and provenance tag from a Markdown
/// document, its `source_ref` path/filename, and an optional filesystem `mtime` fallback.
///
/// Priority:
/// 1. YAML frontmatter (`date:`, `authored:`, `created:`, `published:`, `updated:`)
/// 2. Inline metadata lines near the top of the document (`**Date:** YYYY-MM-DD`, `Published: ...`)
/// 3. ISO `YYYY-MM-DD` date in the filename / `source_ref`
/// 4. Filesystem `mtime` (`file_mtime_ms`)
pub fn extract_markdown_authored_at_ms(
    markdown: &str,
    source_ref: &str,
    file_mtime_ms: Option<i64>,
) -> Option<(i64, &'static str)> {
    // 1. YAML frontmatter (`---` ... `---` within the first 30 lines)
    let trimmed = markdown.trim_start();
    if let Some(after_open) = trimmed.strip_prefix("---") {
        let mut yaml_lines: Vec<&str> = Vec::new();
        let mut closed = false;
        for line in after_open.lines().skip(1).take(30) {
            if line.trim() == "---" {
                closed = true;
                break;
            }
            yaml_lines.push(line);
        }
        if closed {
            let primary_keys = ["date:", "authored:", "created:", "published:"];
            for key in primary_keys {
                for line in &yaml_lines {
                    if let Some(rest) = strip_ascii_prefix_ignore_case(line.trim(), key) {
                        if let Some(ms) = parse_date_string_ms(rest, file_mtime_ms) {
                            return Some((ms, "yaml_frontmatter"));
                        }
                    }
                }
            }
            for line in &yaml_lines {
                if let Some(rest) = strip_ascii_prefix_ignore_case(line.trim(), "updated:") {
                    if let Some(ms) = parse_date_string_ms(rest, file_mtime_ms) {
                        return Some((ms, "yaml_frontmatter"));
                    }
                }
            }
        }
    }

    // 2. Inline metadata lines in the opening ~24 non-empty lines (`**Date:** 2026-06-30 ...`)
    for line in markdown
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(24)
    {
        let stripped = line.replace("**", "").replace("__", "");
        let st = stripped.trim().trim_start_matches(['*', '-', '>']).trim();
        for key in ["date:", "authored:", "published:", "written:", "created:"] {
            if let Some(rest) = strip_ascii_prefix_ignore_case(st, key) {
                if let Some(ms) = parse_date_string_ms(rest, file_mtime_ms) {
                    return Some((ms, "inline_header"));
                }
            }
        }
    }

    // 3. Date inside filename / `source_ref`
    if let Some((y, m, d)) = find_iso_ymd_in_str(source_ref) {
        if let Some(days) = days_from_civil(y, m, d) {
            return Some((days * 86_400_000, "filename"));
        }
    }

    // 4. Filesystem `mtime` fallback
    if let Some(mt) = file_mtime_ms.filter(|&v| v > 0) {
        return Some((mt, "file_mtime"));
    }

    None
}

/// Resolve an essay's true authoring date from `local_meta_json.authored_at`, its opening content
/// blocks (YAML frontmatter / inline `**Date:**`), or its `source_ref` path/mtime on disk,
/// falling back to `root.created_at`. Works for both newly ingested and legacy vaults.
pub(crate) fn resolve_essay_authored_at_in_conn(conn: &Connection, root: &Node) -> (i64, String) {
    if let Ok(Value::Object(lm)) = serde_json::from_str::<Value>(&root.local_meta_json) {
        if let Some(ts) = lm
            .get("authored_at")
            .and_then(Value::as_i64)
            .filter(|&v| v > 0)
        {
            let src = lm
                .get("date_source")
                .and_then(Value::as_str)
                .unwrap_or("local_meta");
            if src != "default" {
                return (ts, src.to_owned());
            }
        }
    }

    let source_ref = serde_json::from_str::<Value>(&root.meta_json)
        .ok()
        .and_then(|v| {
            v.get("source_ref")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();

    let path_candidate = source_ref
        .rsplit_once(':')
        .map(|(_, p)| p)
        .unwrap_or(source_ref.as_str());
    let disk_mtime_ms = if !path_candidate.is_empty() && path_candidate != "stdin" {
        fs::metadata(Path::new(path_candidate))
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|st| st.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
    } else {
        None
    };

    let mut sample = root.content.clone();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT content FROM nodes \
         WHERE parent_id = ?1 AND kind = 'block' \
         ORDER BY created_at ASC, id ASC LIMIT 6",
    ) {
        if let Ok(rows) = stmt.query_map(params![root.id], |r| r.get::<_, String>(0)) {
            for c in rows.flatten() {
                sample.push_str("\n\n");
                sample.push_str(&c);
            }
        }
    }

    if let Some((ms, src)) = extract_markdown_authored_at_ms(&sample, &source_ref, disk_mtime_ms) {
        return (ms, src.to_owned());
    }

    (root.created_at, "created_at".to_owned())
}

fn contains_known_model_token(lower: &str) -> bool {
    const MODEL_TOKENS: &[&str] = &[
        "claude",
        "gemini",
        "gpt",
        "openai",
        "deepseek",
        "anthropic",
        "llama",
        "mistral",
        "grok",
        "notebooklm",
        "chatgpt",
        "aji",
    ];
    MODEL_TOKENS.iter().any(|tok| {
        lower.split(|c: char| !c.is_alphanumeric()).any(|w| {
            w == *tok || w.starts_with("gpt-") || w.starts_with("o1") || w.starts_with("o3")
        })
    })
}

fn clean_yaml_scalar(raw: &str) -> String {
    raw.trim()
        .trim_matches(|c: char| matches!(c, '"' | '\''))
        .trim()
        .to_owned()
}

/// Extract honest essay-level speaker/model provenance from Markdown YAML frontmatter and explicit
/// opening attribution headers. Never fabricates a specific model name when unstated.
pub fn extract_markdown_provenance(markdown: &str, _source_ref: &str) -> QuoteProvenance {
    let mut yaml_prov: Option<String> = None;
    let mut yaml_author: Option<String> = None;
    let mut yaml_model: Option<String> = None;
    let mut yaml_source: Option<String> = None;
    let mut yaml_original: Option<String> = None;

    let trimmed = markdown.trim_start();
    if let Some(after_open) = trimmed.strip_prefix("---") {
        let mut yaml_lines: Vec<&str> = Vec::new();
        let mut closed = false;
        for line in after_open.lines().skip(1).take(35) {
            if line.trim() == "---" {
                closed = true;
                break;
            }
            yaml_lines.push(line);
        }
        if closed {
            for line in &yaml_lines {
                let lt = line.trim();
                if let Some(rest) = strip_ascii_prefix_ignore_case(lt, "provenance:")
                    .or_else(|| strip_ascii_prefix_ignore_case(lt, "author_role:"))
                {
                    let v = clean_yaml_scalar(rest);
                    if !v.is_empty() {
                        yaml_prov = Some(v);
                    }
                } else if let Some(rest) = strip_ascii_prefix_ignore_case(lt, "author:")
                    .or_else(|| strip_ascii_prefix_ignore_case(lt, "written_by:"))
                {
                    let v = clean_yaml_scalar(rest);
                    if !v.is_empty() {
                        yaml_author = Some(v);
                    }
                } else if let Some(rest) = strip_ascii_prefix_ignore_case(lt, "model:")
                    .or_else(|| strip_ascii_prefix_ignore_case(lt, "coauthor:"))
                {
                    let v = clean_yaml_scalar(rest);
                    if !v.is_empty() {
                        yaml_model = Some(v);
                    }
                } else if let Some(rest) = strip_ascii_prefix_ignore_case(lt, "source:") {
                    let v = clean_yaml_scalar(rest);
                    if !v.is_empty() {
                        yaml_source = Some(v);
                    }
                } else if let Some(rest) = strip_ascii_prefix_ignore_case(lt, "original:") {
                    let v = clean_yaml_scalar(rest);
                    if !v.is_empty() {
                        yaml_original = Some(v);
                    }
                }
            }
        }
    }

    // 1. Explicit `provenance:` / `author_role:` in YAML frontmatter takes top priority.
    if let Some(ref p) = yaml_prov {
        let low = p.to_ascii_lowercase();
        let (role, fallback_lbl) = match low.as_str() {
            "human" | "self" | "original_human" => ("human", "human"),
            "human_accepted_ai" | "coauthored" | "co-authored" | "ai_assisted" | "assisted" => {
                ("human_accepted_ai", "coauthored (model unspecified)")
            }
            "bot" | "ai" | "model" | "ai_generated" | "ai_draft" => {
                ("bot", "AI model (unspecified)")
            }
            "external" | "citation" => ("external", "external source"),
            _ => ("unverified", "unverified import"),
        };
        let label = match (&yaml_author, &yaml_model) {
            (Some(a), Some(m)) if !a.to_lowercase().contains(&m.to_lowercase()) => {
                format!("{a} + {m}")
            }
            (_, Some(m)) => m.clone(),
            (Some(a), None) => a.clone(),
            (None, None) => fallback_lbl.to_owned(),
        };
        return QuoteProvenance {
            author_role: role.to_owned(),
            author_label: label,
            traced: false,
            provenance_source: "yaml_frontmatter".to_owned(),
        };
    }

    // 2. Explicit `model:` key in YAML frontmatter.
    if let Some(ref m) = yaml_model {
        let (role, label) = if let Some(ref a) = yaml_author {
            ("human_accepted_ai", format!("{a} + {m}"))
        } else {
            ("bot", m.clone())
        };
        return QuoteProvenance {
            author_role: role.to_owned(),
            author_label: label,
            traced: false,
            provenance_source: "yaml_frontmatter".to_owned(),
        };
    }

    // 3. Explicit `author:` key in YAML frontmatter (e.g. `geo`, `Peter Wei`, `Peter Wei + Aji`).
    if let Some(ref a) = yaml_author {
        let low = a.to_ascii_lowercase();
        let has_model = contains_known_model_token(&low);
        let role = if has_model && (a.contains('+') || a.contains('&') || low.contains("peter")) {
            "human_accepted_ai"
        } else if has_model {
            "bot"
        } else {
            "human"
        };
        return QuoteProvenance {
            author_role: role.to_owned(),
            author_label: a.clone(),
            traced: false,
            provenance_source: "yaml_frontmatter".to_owned(),
        };
    }

    // 4. Explicit opening AI-compilation/synthesis banners in the first 24 non-empty lines.
    for line in markdown
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(24)
    {
        let low = line.to_ascii_lowercase();
        if low.contains("past gemini conversation")
            || low.contains("synthesized from your google drive")
            || low.contains("compiled from gemini")
            || low.contains("source: past gemini")
        {
            return QuoteProvenance {
                author_role: "human_accepted_ai".to_owned(),
                author_label: "Gemini (synthesis)".to_owned(),
                traced: false,
                provenance_source: "inline_attribution".to_owned(),
            };
        }
        if low.contains("notebooklm") {
            return QuoteProvenance {
                author_role: "human_accepted_ai".to_owned(),
                author_label: "NotebookLM (export)".to_owned(),
                traced: false,
                provenance_source: "inline_attribution".to_owned(),
            };
        }
    }

    // 5. Fail-closed honestly when authorship is not explicitly declared in the file!
    let label = match (&yaml_source, &yaml_original) {
        (Some(s), _) if s.eq_ignore_ascii_case("google-docs") => {
            "unverified import (google-docs)".to_owned()
        }
        (_, Some(o)) if o.to_ascii_lowercase().starts_with("pasted") => {
            "unverified import (pasted)".to_owned()
        }
        (Some(s), _) => format!("unverified import ({s})"),
        _ => "unverified import".to_owned(),
    };
    QuoteProvenance {
        author_role: "unverified".to_owned(),
        author_label: label,
        traced: false,
        provenance_source: "unverified_import".to_owned(),
    }
}

/// Detect per-quote/per-block inline speaker or source attribution inside mixed-speaker Markdown
/// blocks (e.g., `— Peter Wei, 21:59, 2026-12-20 · P-029`, `— Laozi, Daode Jing 38.5–6`,
/// `Source: past Gemini conversations`, `— Claude Opus`).
pub fn extract_inline_quote_attribution(block_content: &str) -> Option<(String, String)> {
    for raw_line in block_content.lines() {
        let stripped = raw_line
            .trim()
            .trim_start_matches('>')
            .trim()
            .replace("**", "")
            .replace("__", "");
        let line = stripped.trim().trim_matches('*').trim();
        if line.is_empty() {
            continue;
        }

        // Explicit `Speaker:` / `Author:` / `Source:` inline tag inside a block.
        for key in ["speaker:", "attributed to:", "source:"] {
            if let Some(rest) = strip_ascii_prefix_ignore_case(line, key) {
                let val = rest.trim();
                if val.len() >= 3 && val.chars().count() <= 110 {
                    let low = val.to_ascii_lowercase();
                    if low.contains("gemini") {
                        return Some(("human_accepted_ai".to_owned(), "Gemini".to_owned()));
                    }
                    if contains_known_model_token(&low) {
                        return Some(("bot".to_owned(), val.to_owned()));
                    }
                    if low.starts_with("peter") || low == "geo" {
                        return Some(("human".to_owned(), "Peter Wei".to_owned()));
                    }
                }
            }
        }

        // Attribution signature line starting with em-dash / en-dash / double-hyphen:
        // e.g. `— Peter Wei, 21:59, 2026-12-20 · P-029` or `— Laozi, Daode Jing 38.5–6, tr. Legge`
        let dash_rest = line
            .strip_prefix('—')
            .or_else(|| line.strip_prefix('–'))
            .or_else(|| line.strip_prefix("--"))
            .map(str::trim);
        if let Some(attr) = dash_rest {
            if attr.chars().count() >= 3
                && attr.chars().count() <= 110
                && !attr.starts_with('-')
                && attr.chars().next().is_some_and(char::is_alphabetic)
            {
                let low = attr.to_ascii_lowercase();
                if low.starts_with("peter wei")
                    || low.starts_with("peter,")
                    || low == "peter"
                    || low == "geo"
                {
                    return Some(("human".to_owned(), "Peter Wei".to_owned()));
                }
                if contains_known_model_token(&low) {
                    let clean_lbl = attr.split(',').next().unwrap_or(attr).trim().to_owned();
                    return Some(("bot".to_owned(), clean_lbl));
                }
                // External classical/scholarly author attribution (must look like a citation, not a prose clause).
                if !attr.ends_with('.') && attr.split_whitespace().count() <= 12 {
                    return Some(("external".to_owned(), attr.to_owned()));
                }
            }
        }
    }
    None
}

fn actor_display_label_in_conn(conn: &Connection, pubkey: &str) -> Option<String> {
    conn.query_row(
        "SELECT display_name FROM actors WHERE pubkey = ?1",
        params![pubkey],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()
    .ok()
    .flatten()
    .flatten()
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty())
}

fn node_has_verified_trace(meta_val: Option<&Value>) -> bool {
    let Some(v) = meta_val else {
        return false;
    };
    if v.get("trace_root_hash")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    v.get("trace")
        .and_then(|t| t.get("trace_root_hash"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

/// Resolve honest essay-level provenance for a document root node.
pub(crate) fn resolve_essay_provenance_in_conn(conn: &Connection, root: &Node) -> QuoteProvenance {
    let meta_val = serde_json::from_str::<Value>(&root.meta_json).ok();
    let local_val = serde_json::from_str::<Value>(&root.local_meta_json).ok();
    let traced = node_has_verified_trace(meta_val.as_ref());

    // 1. Explicit provenance stamped in `local_meta_json` (unless `unverified_import`, which we re-check).
    if let Some(lm) = local_val.as_ref().and_then(Value::as_object) {
        if let (Some(role), Some(label)) = (
            lm.get("provenance_role")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            lm.get("provenance_label")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            let src = lm
                .get("provenance_source")
                .and_then(Value::as_str)
                .unwrap_or("yaml_frontmatter");
            if src != "unverified_import" {
                return QuoteProvenance {
                    author_role: role.to_owned(),
                    author_label: label.to_owned(),
                    traced,
                    provenance_source: src.to_owned(),
                };
            }
        }
    }

    // 2. Cryptographic non-human actor signature (`bot`, `human_accepted_ai`, `proxy_sim`).
    // Unverified historical imports are signed with derived `proxy_sim` (`import:unverified`)
    // so they never pollute human Taste Profile / `live_canon`, while still reporting honest
    // `"unverified"` provenance (re-checking Markdown headers/content below if unverified).
    if root.author_role != AuthorRole::Human {
        let lbl = actor_display_label_in_conn(conn, &root.author_pubkey)
            .unwrap_or_else(|| root.author_role.as_str().to_owned());
        let is_unverified_actor = root.author_role == AuthorRole::ProxySim
            && (lbl == "import:unverified"
                || meta_val
                    .as_ref()
                    .and_then(|v| v.get("provenance_role"))
                    .and_then(Value::as_str)
                    == Some("unverified"));
        if !is_unverified_actor {
            return QuoteProvenance {
                author_role: root.author_role.as_str().to_owned(),
                author_label: lbl,
                traced: false,
                provenance_source: "actor_signature".to_owned(),
            };
        }
    }

    // 3. Verified biometric keystroke trace on human root block.
    if traced {
        let lbl = actor_display_label_in_conn(conn, &root.author_pubkey)
            .unwrap_or_else(|| "human".to_owned());
        return QuoteProvenance {
            author_role: "human".to_owned(),
            author_label: lbl,
            traced: true,
            provenance_source: "keystroke_trace".to_owned(),
        };
    }

    // 4. Reconstruct opening blocks and parse YAML/inline provenance.
    let source_ref = meta_val
        .as_ref()
        .and_then(|v| v.get("source_ref").and_then(Value::as_str))
        .unwrap_or("");
    let is_ingested_file = meta_val
        .as_ref()
        .and_then(|v| v.get("ingest_format").and_then(Value::as_str))
        .is_some();

    let mut sample = root.content.clone();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT content FROM nodes \
         WHERE parent_id = ?1 AND kind = 'block' \
         ORDER BY created_at ASC, id ASC LIMIT 6",
    ) {
        if let Ok(rows) = stmt.query_map(params![root.id], |r| r.get::<_, String>(0)) {
            for c in rows.flatten() {
                sample.push_str("\n\n");
                sample.push_str(&c);
            }
        }
    }

    let parsed = extract_markdown_provenance(&sample, source_ref);
    if parsed.provenance_source != "unverified_import" {
        return parsed;
    }

    // 5. Native vault documents (not bulk-imported from disk) signed by the human root actor.
    if !is_ingested_file && root.author_role == AuthorRole::Human {
        let lbl = actor_display_label_in_conn(conn, &root.author_pubkey)
            .unwrap_or_else(|| "human".to_owned());
        return QuoteProvenance {
            author_role: "human".to_owned(),
            author_label: lbl,
            traced: false,
            provenance_source: "actor_signature".to_owned(),
        };
    }

    parsed
}

/// Resolve exact speaker/model provenance for a single quote-bearing block node.
pub(crate) fn resolve_block_provenance_in_conn(
    conn: &Connection,
    block: &Node,
    essay_root: Option<&Node>,
) -> QuoteProvenance {
    let meta_val = serde_json::from_str::<Value>(&block.meta_json).ok();
    let local_val = serde_json::from_str::<Value>(&block.local_meta_json).ok();
    let traced = node_has_verified_trace(meta_val.as_ref());

    // 1. External citation block minted by `cite_external_source` or quoted block settled via `settle_edition`.
    if let Some(meta) = meta_val.as_ref() {
        if let Some(ext) = ["cited_author", "external_author"].iter().find_map(|k| {
            meta.get(*k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        }) {
            return QuoteProvenance {
                author_role: "external".to_owned(),
                author_label: ext.to_owned(),
                traced: false,
                provenance_source: "actor_signature".to_owned(),
            };
        }
        if let Some(ext_src) = meta.get("external_source") {
            let ext_label = match ext_src {
                Value::String(s) => {
                    let t = s.trim();
                    if t.is_empty() {
                        None
                    } else {
                        Some(t.to_owned())
                    }
                }
                Value::Object(obj) => {
                    let pick = ["author", "title", "url"].iter().find_map(|k| {
                        obj.get(*k)
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    });
                    Some(pick.unwrap_or("external source").to_owned())
                }
                Value::Bool(true) => Some("external source".to_owned()),
                _ => None,
            };
            if let Some(label) = ext_label {
                return QuoteProvenance {
                    author_role: "external".to_owned(),
                    author_label: label,
                    traced: false,
                    provenance_source: "actor_signature".to_owned(),
                };
            }
        }
        if meta
            .get("settled_from")
            .and_then(|sf| sf.get("quoted"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            let label = extract_inline_quote_attribution(&block.content)
                .map(|(_, l)| l)
                .unwrap_or_else(|| "external source".to_owned());
            return QuoteProvenance {
                author_role: "external".to_owned(),
                author_label: label,
                traced: false,
                provenance_source: "inline_attribution".to_owned(),
            };
        }
    }

    // 2. Biometric keystroke-traced human block (`stet.trace.v1`).
    if traced && block.author_role == AuthorRole::Human {
        let lbl = actor_display_label_in_conn(conn, &block.author_pubkey)
            .unwrap_or_else(|| "human".to_owned());
        return QuoteProvenance {
            author_role: "human".to_owned(),
            author_label: lbl,
            traced: true,
            provenance_source: "keystroke_trace".to_owned(),
        };
    }

    // 3. Explicit block-level provenance recorded in `meta_json` or `local_meta_json` (e.g. CLI override or per-block ingest).
    for container in [meta_val.as_ref(), local_val.as_ref()]
        .into_iter()
        .flatten()
    {
        if let Some(obj) = container.as_object() {
            if let (Some(role), Some(label)) = (
                obj.get("provenance_role")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                obj.get("provenance_label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                let src = obj
                    .get("provenance_source")
                    .and_then(Value::as_str)
                    .unwrap_or("actor_signature");
                if src != "unverified_import" {
                    return QuoteProvenance {
                        author_role: role.to_owned(),
                        author_label: label.to_owned(),
                        traced,
                        provenance_source: src.to_owned(),
                    };
                }
            }
        }
    }

    // 4. Cryptographic non-human actor signature directly on this block (`bot`, `human_accepted_ai`, `proxy_sim`).
    if block.author_role != AuthorRole::Human {
        let lbl = actor_display_label_in_conn(conn, &block.author_pubkey)
            .unwrap_or_else(|| block.author_role.as_str().to_owned());
        let is_unverified_actor = block.author_role == AuthorRole::ProxySim
            && (lbl == "import:unverified"
                || meta_val
                    .as_ref()
                    .and_then(|v| v.get("provenance_role"))
                    .and_then(Value::as_str)
                    == Some("unverified"));
        if !is_unverified_actor {
            return QuoteProvenance {
                author_role: block.author_role.as_str().to_owned(),
                author_label: lbl,
                traced: false,
                provenance_source: "actor_signature".to_owned(),
            };
        }
    }

    // 5. Inline speaker/author attribution right inside this block (mixed-speaker Markdown).
    if let Some((role, label)) = extract_inline_quote_attribution(&block.content) {
        return QuoteProvenance {
            author_role: role,
            author_label: label,
            traced: false,
            provenance_source: "inline_attribution".to_owned(),
        };
    }

    // 6. Inherit resolved provenance from owning essay root.
    if let Some(root) = essay_root {
        return resolve_essay_provenance_in_conn(conn, root);
    }
    if let Some(ref pid) = block.parent_id {
        if let Ok(Some(parent)) = super::node_in_tx(conn, pid) {
            return resolve_essay_provenance_in_conn(conn, &parent);
        }
    }

    // 7. Standalone native vault block: never return `"human"` when cryptographic `block.author_role`
    //    is non-human (including `ProxySim` / `import:unverified`).
    if block.author_role != AuthorRole::Human {
        let lbl = actor_display_label_in_conn(conn, &block.author_pubkey)
            .unwrap_or_else(|| block.author_role.as_str().to_owned());
        let is_unverified_actor = block.author_role == AuthorRole::ProxySim
            && (lbl == "import:unverified"
                || meta_val
                    .as_ref()
                    .and_then(|v| v.get("provenance_role"))
                    .and_then(Value::as_str)
                    == Some("unverified"));
        if is_unverified_actor {
            return QuoteProvenance {
                author_role: "unverified".to_owned(),
                author_label: "unverified import".to_owned(),
                traced: false,
                provenance_source: "unverified_import".to_owned(),
            };
        }
        return QuoteProvenance {
            author_role: block.author_role.as_str().to_owned(),
            author_label: lbl,
            traced: false,
            provenance_source: "actor_signature".to_owned(),
        };
    }

    let lbl = actor_display_label_in_conn(conn, &block.author_pubkey)
        .unwrap_or_else(|| "human".to_owned());
    QuoteProvenance {
        author_role: "human".to_owned(),
        author_label: lbl,
        traced: false,
        provenance_source: "actor_signature".to_owned(),
    }
}

/// Classify a `#meme`'s quote-grounding status (`human_traced`, `human_voiced`, `coauthored`,
/// `model_only`, `external_only`, `unverified`) along with deduplicated speaker/model labels and
/// human vs. model quote counts.
pub fn classify_meme_grounding(quotes: &[MemeQuoteGloss]) -> (String, Vec<String>, usize, usize) {
    let mut has_traced_human = false;
    let mut human_cnt = 0usize;
    let mut coauth_cnt = 0usize;
    let mut bot_cnt = 0usize;
    let mut ext_cnt = 0usize;
    let mut authors: Vec<String> = Vec::new();

    for q in quotes {
        let role = q.author_role.as_deref().unwrap_or("unverified");
        let is_traced = q.traced.unwrap_or(false);
        match role {
            "human" => {
                human_cnt += 1;
                if is_traced {
                    has_traced_human = true;
                }
            }
            "human_accepted_ai" => coauth_cnt += 1,
            "bot" | "proxy_sim" => bot_cnt += 1,
            "external" => ext_cnt += 1,
            _ => {}
        }
        if let Some(lbl) = q
            .author_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !authors
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(lbl))
            {
                authors.push(lbl.to_owned());
            }
        }
    }

    let model_cnt = coauth_cnt + bot_cnt;
    let grounding = if has_traced_human {
        "human_traced"
    } else if human_cnt > 0 {
        "human_voiced"
    } else if coauth_cnt > 0 {
        "coauthored"
    } else if bot_cnt > 0 {
        "model_only"
    } else if ext_cnt > 0 {
        "external_only"
    } else {
        "unverified"
    };
    (grounding.to_owned(), authors, human_cnt, model_cnt)
}

fn short_role_bucket(role: &str) -> &'static str {
    match role {
        "human" => "human",
        "human_accepted_ai" => "coauthored",
        "bot" | "proxy_sim" => "model",
        "external" => "external",
        _ => "unverified",
    }
}

pub(crate) fn format_provenance_pair(newer_role: &str, older_role: &str) -> String {
    format!(
        "{} vs {}",
        short_role_bucket(newer_role),
        short_role_bucket(older_role)
    )
}

fn node_is_vault_only_in_tx(tx: &Transaction<'_>, node_id: &str) -> Result<bool, StoreError> {
    let hidden: Option<String> = tx
        .query_row(
            "SELECT effective_visibility FROM node_effective_visibility \
             WHERE node_id = ?1 AND effective_visibility = 'vault_only'",
            params![node_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(hidden.is_some())
}

fn meme_label_collides_with_vault_only_in_tx(
    tx: &Transaction<'_>,
    raw_label: &str,
) -> Result<bool, StoreError> {
    let collapsed = raw_label
        .trim()
        .trim_start_matches('#')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let normalized = collapsed
        .trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '!' | '?' | '"' | '\''))
        .trim()
        .to_lowercase();
    if normalized.is_empty() {
        return Ok(false);
    }
    let first_vis: Option<String> = tx
        .query_row(
            "SELECT ev.effective_visibility \
             FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.kind = 'meme' AND LOWER(TRIM(n.content)) = ?1 \
               AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
               AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
             ORDER BY n.created_at, n.id LIMIT 1",
            params![normalized],
            |r| r.get(0),
        )
        .optional()?;
    Ok(first_vis.as_deref() == Some("vault_only"))
}

pub(crate) fn is_arrow_pruned_in_conn(
    conn: &Connection,
    arrow_id: &str,
) -> Result<bool, StoreError> {
    let row: Option<(String, Option<i64>)> = conn
        .query_row(
            "SELECT status, valid_until FROM arrows WHERE id = ?1",
            params![arrow_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match row {
        Some((status, valid_until)) => status == "pruned" || valid_until.is_some(),
        None => false,
    })
}

pub(crate) fn is_node_hidden_or_pruned_in_conn(
    conn: &Connection,
    node_id: &str,
) -> Result<bool, StoreError> {
    let sql = format!(
        "SELECT ev.effective_visibility, n.meta_json, n.local_meta_json, {} \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE n.id = ?1",
        super::retrieval::PRUNED_REPLY_TOMBSTONE_EXISTS
    );
    let row: Option<(String, String, String, bool)> = conn
        .query_row(&sql, params![node_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0))
        })
        .optional()?;
    let Some((vis, meta_json, local_meta_json, reply_pruned)) = row else {
        return Ok(false);
    };
    if vis == "vault_only" || reply_pruned {
        return Ok(true);
    }
    let meta_pruned = serde_json::from_str::<Value>(&meta_json)
        .ok()
        .and_then(|v| {
            v.get("ui_state")
                .and_then(Value::as_str)
                .map(|s| s == "pruned")
        })
        .unwrap_or(false);
    let local_val = serde_json::from_str::<Value>(&local_meta_json).ok();
    let local_pruned = local_val
        .as_ref()
        .and_then(|v| {
            v.get("ui_state")
                .and_then(Value::as_str)
                .map(|s| s == "pruned")
        })
        .unwrap_or(false);
    let otr = super::privacy::is_off_the_record_local_meta(&local_meta_json);
    Ok(meta_pruned || local_pruned || otr)
}

fn filter_chronology_audit_in_conn(
    conn: &Connection,
    audit: &mut ChronologyAuditReport,
    readable_titles: &BTreeSet<String>,
) {
    let keep = |f: &ChronologyFinding| -> bool {
        if !readable_titles.contains(&f.older_essay) {
            return false;
        }
        if is_node_hidden_or_pruned_in_conn(conn, &f.newer_meme_id).unwrap_or(false)
            || is_node_hidden_or_pruned_in_conn(conn, &f.older_meme_id).unwrap_or(false)
        {
            return false;
        }
        if let Some(ref aid) = f.arrow_id {
            if is_arrow_pruned_in_conn(conn, aid).unwrap_or(false) {
                return false;
            }
        }
        true
    };
    audit.contradictions.retain(&keep);
    audit.supersessions.retain(&keep);
    audit.refinements.retain(&keep);
}

#[derive(Clone, Debug)]
pub struct ParsedEssayMeme {
    pub label: String,
    pub statement: String,
    pub block_id: String,
    pub excerpt: Option<String>,
    pub translation: String,
    pub formula: Option<String>,
}

/// True for date-prefixed Obsidian filenames (e.g. `2026-06-30-learning-jacobian-gap`) that are
/// opaque file handles rather than standalone human-readable `#meme` concepts.
pub(crate) fn is_opaque_filename_meme(label: &str) -> bool {
    let b = label.trim().as_bytes();
    b.len() >= 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
}

#[derive(Clone, Debug)]
pub struct ParsedMemeRelation {
    pub source: String,
    pub target: String,
    pub relation: String,
    pub rationale: String,
}

fn canonical_meme_label_capped(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim()
        .trim_start_matches('#')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = cleaned
        .trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '!' | '?' | '"' | '\''))
        .trim()
        .to_lowercase();
    if trimmed.chars().count() < 2 {
        return None;
    }
    if trimmed.chars().count() <= 64 {
        return Some(trimmed);
    }
    // Truncate cleanly on a word boundary so `ensure_meme_with_formula_in_tx` (<= 64 chars) never rejects it.
    let mut out = String::new();
    for word in trimmed.split_whitespace() {
        let next_len = if out.is_empty() {
            word.chars().count()
        } else {
            out.chars().count() + 1 + word.chars().count()
        };
        if next_len > 64 {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    if out.chars().count() >= 2 {
        Some(out)
    } else {
        Some(trimmed.chars().take(64).collect())
    }
}

/// Strictly parse and validate the `MEME_ARGUMENT_GRAPH` JSON emitted by the pure-meme analyzer.
pub fn parse_essay_argument_json(
    raw: &str,
    block_aliases: &BTreeMap<String, String>,
    glossary_labels: &BTreeSet<String>,
) -> Option<(Vec<String>, Vec<ParsedEssayMeme>, Vec<ParsedMemeRelation>)> {
    let cleaned = strip_json_fence(raw);
    if cleaned.is_empty() {
        return None;
    }
    let parsed: Value = serde_json::from_str(cleaned)
        .or_else(|_| {
            let start = cleaned.find('{').ok_or(())?;
            let end = cleaned.rfind('}').ok_or(())?;
            if end <= start {
                return Err(());
            }
            serde_json::from_str(&cleaned[start..=end]).map_err(|_| ())
        })
        .ok()?;
    let obj = parsed.as_object()?;
    if let Some(action) = obj
        .get("action")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_uppercase())
    {
        if !action.is_empty() && action != "MEME_ARGUMENT_GRAPH" && action != "ARGUMENT_MAP" {
            return None;
        }
    }

    let raw_memes = obj
        .get("memes")
        .or_else(|| obj.get("nodes"))
        .and_then(Value::as_array)?;
    let mut memes = Vec::new();
    let mut seen_pair = BTreeSet::new();
    let mut local_labels = BTreeSet::new();
    // Optional id -> label fallback in case an LLM emits short local IDs alongside labels.
    let mut id_to_label: BTreeMap<String, String> = BTreeMap::new();

    for entry in raw_memes {
        let Some(m) = entry.as_object() else {
            continue;
        };
        let Some(label) = m
            .get("meme")
            .or_else(|| m.get("label"))
            .and_then(Value::as_str)
            .and_then(canonical_meme_label_capped)
            .filter(|l| !is_opaque_filename_meme(l))
        else {
            continue;
        };
        let raw_bid = m
            .get("block_id")
            .or_else(|| m.get("paragraph"))
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_matches(|c| c == '[' || c == ']'))
            .unwrap_or("");
        let Some(block_id) = block_aliases
            .get(raw_bid)
            .or_else(|| block_aliases.get(&raw_bid.to_lowercase()))
        else {
            continue;
        };
        let translation_opt = m
            .get("translation")
            .and_then(Value::as_str)
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| s.chars().count() >= 10);
        let statement_opt = m
            .get("statement")
            .or_else(|| m.get("definition"))
            .and_then(Value::as_str)
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| s.chars().count() >= 14);
        let (Some(statement), Some(translation)) = (
            statement_opt.clone().or_else(|| translation_opt.clone()),
            translation_opt.or(statement_opt),
        ) else {
            continue;
        };
        if !seen_pair.insert((label.clone(), block_id.clone())) {
            continue;
        }
        if let Some(id_str) = m.get("id").and_then(Value::as_str).map(str::trim) {
            if !id_str.is_empty() {
                id_to_label.insert(id_str.to_owned(), label.clone());
            }
        }
        local_labels.insert(label.clone());
        let excerpt = m
            .get("excerpt")
            .or_else(|| m.get("quote"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let formula = m
            .get("formula")
            .and_then(Value::as_str)
            .and_then(|f| sanitize_meme_formula(f, &label));
        memes.push(ParsedEssayMeme {
            label,
            statement: statement.chars().take(420).collect(),
            block_id: block_id.clone(),
            excerpt,
            translation: translation.chars().take(320).collect(),
            formula,
        });
        if memes.len() >= 36 {
            break;
        }
    }
    if memes.is_empty() {
        return None;
    }

    let resolve_lbl = |raw: &str| -> Option<String> {
        let trimmed = raw.trim();
        if let Some(mapped) = id_to_label.get(trimmed) {
            return Some(mapped.clone());
        }
        canonical_meme_label_capped(trimmed)
    };

    let mut thesis_memes: Vec<String> = Vec::new();
    if let Some(arr) = obj.get("thesis_memes").and_then(Value::as_array) {
        for v in arr {
            if let Some(lbl) = v.as_str().and_then(&resolve_lbl) {
                if local_labels.contains(&lbl) && !thesis_memes.contains(&lbl) {
                    thesis_memes.push(lbl);
                }
            }
        }
    }
    if thesis_memes.is_empty() {
        if let Some(single) = obj
            .get("thesis_meme")
            .or_else(|| obj.get("thesis_id"))
            .and_then(Value::as_str)
            .and_then(&resolve_lbl)
        {
            if local_labels.contains(&single) {
                thesis_memes.push(single);
            }
        }
    }
    if thesis_memes.is_empty() {
        thesis_memes.push(memes[0].label.clone());
    }

    let mut relations = Vec::new();
    let mut seen_edges = BTreeSet::new();
    if let Some(raw_edges) = obj
        .get("relations")
        .or_else(|| obj.get("edges"))
        .and_then(Value::as_array)
    {
        for entry in raw_edges {
            let Some(m) = entry.as_object() else {
                continue;
            };
            let Some(src) = m
                .get("source")
                .and_then(Value::as_str)
                .and_then(&resolve_lbl)
                .filter(|l| local_labels.contains(l))
            else {
                continue;
            };
            let Some(dst) = m
                .get("target")
                .and_then(Value::as_str)
                .and_then(&resolve_lbl)
                .filter(|l| (local_labels.contains(l) || glossary_labels.contains(l)) && *l != src)
            else {
                continue;
            };
            let relation = match m
                .get("relation")
                .or_else(|| m.get("type"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("stet:premise_of")
                | Some("premise_of")
                | Some("premise")
                | Some("supports") => "stet:premise_of",
                Some("stet:evidence_for")
                | Some("evidence_for")
                | Some("evidence")
                | Some("stet:exemplifies")
                | Some("exemplifies") => "stet:evidence_for",
                Some("stet:objection_to")
                | Some("objection_to")
                | Some("objection")
                | Some("objects_to")
                | Some("contradicts") => "stet:objection_to",
                Some("stet:rebuttal_to")
                | Some("rebuttal_to")
                | Some("rebuttal")
                | Some("rebuts")
                | Some("stet:refutes")
                | Some("refutes") => "stet:rebuttal_to",
                Some("stet:concession_on")
                | Some("concession_on")
                | Some("concession")
                | Some("concedes")
                | Some("stet:scopes")
                | Some("scopes") => "stet:concession_on",
                Some("stet:falsifier_of")
                | Some("falsifier_of")
                | Some("falsifier")
                | Some("falsifies") => "stet:falsifier_of",
                Some("supersedes") => "supersedes",
                Some("synthesizes") => "synthesizes",
                Some("abstracts") => "abstracts",
                Some("aliases") | Some("equivalent") | Some("equivalent_to") => "aliases",
                _ => continue,
            };
            let Some(rationale) = m
                .get("rationale")
                .and_then(Value::as_str)
                .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|s| s.chars().count() >= 6)
            else {
                continue;
            };
            if !seen_edges.insert((src.clone(), dst.clone(), relation.to_owned())) {
                continue;
            }
            relations.push(ParsedMemeRelation {
                source: src,
                target: dst,
                relation: relation.to_owned(),
                rationale: rationale.chars().take(260).collect(),
            });
            if relations.len() >= 56 {
                break;
            }
        }
    }

    Some((thesis_memes, memes, relations))
}

#[derive(Default)]
pub(crate) struct MemeSynthesisSummary {
    pub synthesized_memes: usize,
    pub equivalence_arrows: usize,
    pub batches: usize,
    pub model: Option<String>,
    pub skipped_reason: Option<String>,
}

/// One parsed quote-translation link returned by `SYNTHESIZE_MEMES`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedMemeQuoteTranslation {
    pub block_id: String,
    pub excerpt: Option<String>,
    pub translation: String,
}

/// One parsed equivalent-formulation link returned by `SYNTHESIZE_MEMES`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedMemeEquivalent {
    pub target_label: String,
    pub kind: String,
    pub rationale: String,
}

/// One parsed `#meme` synthesis item returned by `SYNTHESIZE_MEMES`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedMemeSynthesis {
    pub meme_id: String,
    pub definition: Option<String>,
    pub formula: Option<String>,
    pub quote_translations: Vec<ParsedMemeQuoteTranslation>,
    pub equivalents: Vec<ParsedMemeEquivalent>,
}

/// True when `text` is substantive body prose suitable for direct quoting and concept compilation
/// (excluding YAML frontmatter, Markdown tables, bare headings, and editorial provenance banners).
pub(crate) fn is_substantive_prose_block(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.chars().count() < 80 {
        return false;
    }
    if trimmed.starts_with("---")
        && (trimmed.ends_with("---")
            || trimmed.contains("\ntitle:")
            || trimmed.contains("title:")
                && (trimmed.contains("author:") || trimmed.contains("status:")))
    {
        return false;
    }
    if trimmed.starts_with('|') {
        return false;
    }
    let pipe_lines = trimmed
        .lines()
        .filter(|l| l.trim_start().starts_with('|'))
        .count();
    if pipe_lines >= 2 {
        return false;
    }
    if trimmed.starts_with('#') && !trimmed.contains('\n') {
        return false;
    }
    let low = trimmed.to_lowercase();
    const PROVENANCE_PREFIXES: &[&str] = &[
        "*a fourth rendering",
        "*revised after",
        "*the current statement",
        "*draft ",
        "*a companion to",
        "**date:**",
        "**provenance:**",
        "> *referee-corrected",
        "> **current statement",
        "[replaces the current",
        "sources reconstructed from",
    ];
    if PROVENANCE_PREFIXES.iter().any(|p| low.starts_with(p)) {
        return false;
    }
    true
}

fn meaningful_stems(text: &str) -> BTreeSet<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "that", "this", "with", "from", "into", "not", "but", "are", "was",
        "were", "been", "being", "have", "has", "had", "what", "which", "when", "where", "who",
        "why", "how", "can", "will", "would", "could", "should", "than", "then", "them", "they",
        "their", "there", "these", "those", "its", "our", "your", "you", "one", "two", "all",
        "any", "each", "more", "most", "only", "same", "such", "does", "did", "about", "between",
        "through", "over", "under", "after", "before", "without", "within", "against", "part",
    ];
    text.chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .map(stem_word)
        .filter(|s| s.len() >= 3 && !STOP.contains(&s.as_str()))
        .collect()
}

struct IndexedBodyBlock {
    id: String,
    root_id: String,
    essay_title: String,
    content: String,
    lower: String,
    stems: BTreeSet<String>,
}

fn score_block_for_meme(
    block: &IndexedBodyBlock,
    meme_lower: &str,
    meme_stems: &BTreeSet<String>,
    meme_essays: Option<&BTreeSet<String>>,
) -> usize {
    let mut score = 0usize;
    if meme_lower.len() >= 4 && block.lower.contains(meme_lower) {
        score += 12;
    }
    let stem_hits = meme_stems
        .iter()
        .filter(|s| block.stems.contains(*s))
        .count();
    score += stem_hits * 4;
    if meme_essays.is_some_and(|es| es.contains(&block.root_id)) {
        score += 5;
    }
    let len = block.content.chars().count();
    if (140..=900).contains(&len) {
        score += 2;
    }
    score
}

/// Clip `text` cleanly at a sentence or word boundary without fabricating text.
fn clip_sentence_verbatim(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let prefix: String = collapsed.chars().take(max_chars).collect();
    for pat in [". ", "! ", "? "] {
        if let Some(pos) = prefix.rfind(pat) {
            if pos >= max_chars / 3 {
                return prefix[..=pos].trim().to_owned();
            }
        }
    }
    if let Some(sp) = prefix.rfind(' ') {
        if sp >= max_chars / 2 {
            return format!("{}…", prefix[..sp].trim_end());
        }
    }
    format!("{}…", prefix.trim_end())
}

/// Guarantee that a quote excerpt is 100% verbatim text from `source_text`. If the model's
/// `candidate` matches a contiguous substring of `source_text` (case/whitespace-normalized),
/// returns the exact verbatim characters from `source_text`; otherwise clips `source_text` cleanly.
pub(crate) fn verify_verbatim_quote_excerpt(
    source_text: &str,
    candidate: Option<&str>,
    max_chars: usize,
) -> String {
    let collapsed = source_text.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(raw) = candidate {
        let cleaned = raw
            .trim()
            .trim_matches(|c: char| matches!(c, '"' | '\'' | '“' | '”' | '‘' | '’'))
            .trim_end_matches("...")
            .trim_end_matches('…')
            .trim();
        let needle = cleaned
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if needle.chars().count() >= 28 {
            // Map lowercased collapsed text back to exact char indices in `collapsed` when char counts align.
            let haystack_chars: Vec<char> = collapsed.chars().collect();
            let hay_lower_chars: Vec<char> = haystack_chars
                .iter()
                .map(|c| c.to_lowercase().next().unwrap_or(*c))
                .collect();
            let needle_chars: Vec<char> = needle.chars().collect();
            if needle_chars.len() <= hay_lower_chars.len() {
                for start in 0..=(hay_lower_chars.len() - needle_chars.len()) {
                    if hay_lower_chars[start..start + needle_chars.len()] == needle_chars[..] {
                        let matched: String = haystack_chars[start..start + needle_chars.len()]
                            .iter()
                            .collect();
                        return clip_sentence_verbatim(&matched, max_chars);
                    }
                }
            }
        }
    }
    clip_sentence_verbatim(&collapsed, max_chars)
}

/// Strictly parse and validate the `SYNTHESIZE_MEMES` JSON output from the compiler LLM.
pub fn parse_meme_synthesis_json(
    raw: &str,
    allowed_meme_ids: &BTreeSet<String>,
    allowed_block_ids: &BTreeSet<String>,
) -> Option<Vec<ParsedMemeSynthesis>> {
    let cleaned = strip_json_fence(raw);
    if cleaned.is_empty() {
        return None;
    }
    let parsed: Value = serde_json::from_str(cleaned)
        .or_else(|_| {
            let start = cleaned.find('{').ok_or(())?;
            let end = cleaned.rfind('}').ok_or(())?;
            if end <= start {
                return Err(());
            }
            serde_json::from_str(&cleaned[start..=end]).map_err(|_| ())
        })
        .ok()?;
    let obj = parsed.as_object()?;
    let action = obj
        .get("action")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_default();
    if action != "SYNTHESIZE_MEMES" {
        return None;
    }
    let arr = obj.get("memes").and_then(Value::as_array)?;
    let mut out = Vec::new();
    let mut seen_memes = BTreeSet::new();

    for entry in arr {
        let Some(map) = entry.as_object() else {
            continue;
        };
        let Some(meme_id) = map
            .get("meme_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| allowed_meme_ids.contains(*id))
        else {
            continue;
        };
        if !seen_memes.insert(meme_id.to_owned()) {
            continue;
        }
        let definition = map
            .get("definition")
            .and_then(Value::as_str)
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| s.chars().count() >= 16)
            .map(|s| s.chars().take(420).collect::<String>());
        let formula = map
            .get("formula")
            .and_then(Value::as_str)
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| s.chars().count() >= 6)
            .map(|s| s.chars().take(200).collect::<String>());

        let mut quote_translations = Vec::new();
        if let Some(q_arr) = map.get("quote_translations").and_then(Value::as_array) {
            let mut seen_b = BTreeSet::new();
            for q in q_arr {
                let Some(qm) = q.as_object() else {
                    continue;
                };
                let Some(block_id) = qm
                    .get("block_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|bid| allowed_block_ids.contains(*bid))
                else {
                    continue;
                };
                let Some(translation) = qm
                    .get("translation")
                    .and_then(Value::as_str)
                    .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|s| s.chars().count() >= 10)
                else {
                    continue;
                };
                if !seen_b.insert(block_id.to_owned()) {
                    continue;
                }
                let excerpt = qm
                    .get("excerpt")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                quote_translations.push(ParsedMemeQuoteTranslation {
                    block_id: block_id.to_owned(),
                    excerpt,
                    translation: translation.chars().take(300).collect(),
                });
                if quote_translations.len() >= MAX_QUOTES_PER_MEME_SYNTHESIS {
                    break;
                }
            }
        }

        let mut equivalents = Vec::new();
        if let Some(eq_arr) = map.get("equivalents").and_then(Value::as_array) {
            let mut seen_eq = BTreeSet::new();
            for eq in eq_arr {
                let Some(em) = eq.as_object() else {
                    continue;
                };
                let Some(raw_target) = em.get("target_label").and_then(Value::as_str) else {
                    continue;
                };
                let Some(target_label) = normalize_meme_label(raw_target) else {
                    continue;
                };
                let kind = match em
                    .get("kind")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .as_deref()
                {
                    Some("register_variant") => "register_variant".to_owned(),
                    _ => "equivalent".to_owned(),
                };
                let Some(rationale) = em
                    .get("rationale")
                    .and_then(Value::as_str)
                    .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|s| s.chars().count() >= 8)
                else {
                    continue;
                };
                if !seen_eq.insert(target_label.clone()) {
                    continue;
                }
                equivalents.push(ParsedMemeEquivalent {
                    target_label,
                    kind,
                    rationale: rationale.chars().take(260).collect(),
                });
                if equivalents.len() >= MAX_EQUIVALENTS_PER_MEME {
                    break;
                }
            }
        }

        if definition.is_some()
            || formula.is_some()
            || !quote_translations.is_empty()
            || !equivalents.is_empty()
        {
            out.push(ParsedMemeSynthesis {
                meme_id: meme_id.to_owned(),
                definition,
                formula,
                quote_translations,
                equivalents,
            });
        }
    }

    Some(out)
}
