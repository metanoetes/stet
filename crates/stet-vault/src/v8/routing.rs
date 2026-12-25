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
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::StoreError;

use super::autowire::normalize_meme_label;
use super::embedding::{decode_http_response, is_loopback_host, parse_host_port};
use super::model::{ArrowRole, ArrowStatus, ArrowType, AuthorRole, NewArrow, Node};
use super::posture::{derived_bot_label, normalize_optional_model_id};
use super::protocol::{
    ensure_meme_with_formula_in_tx, extract_meme_formula, sanitize_meme_formula,
    upsert_witness_if_source_node_in_tx,
};
use super::schema::sha256_hex;
use super::{
    ensure_derived_actor_in_tx, insert_arrow_returning_id_in_tx, now_ms, row_to_node, Vault,
    NODE_COLUMNS,
};

/// `vault_meta` key storing the serialized [`ModelRoutingConfig`].
pub const MODEL_ROUTING_META_KEY: &str = "model_routing";

const DEFAULT_COMPILER_TIMEOUT_MS: u64 = 45_000;
const DEFAULT_COMPILER_MAX_TOKENS: u32 = 1_800;
const COMPILER_BATCH_SIZE: usize = 6;
const MAX_MEMES_PER_BLOCK: usize = 3;
const MAX_RELATIONS_PER_BLOCK: usize = 3;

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
    /// Mid/strong Active Mode margin-card drafter (post-gate) & topic distillation writer.
    Draft,
    /// Semantic vector backfill & query embedding model.
    Embed,
}

impl ModelRole {
    pub const ALL: [Self; 4] = [Self::Gate, Self::Compile, Self::Draft, Self::Embed];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gate => "gate",
            Self::Compile => "compile",
            Self::Draft => "draft",
            Self::Embed => "embed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "gate" => Some(Self::Gate),
            "compile" | "ontology" => Some(Self::Compile),
            "draft" => Some(Self::Draft),
            "embed" | "embedding" => Some(Self::Embed),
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

fn validate_env_var_name(name: &str, role: ModelRole) -> Result<(), StoreError> {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("sk-") || lower.starts_with("bearer ") {
        return Err(StoreError::InvalidInput(format!(
            "{}.api_key_env must be an environment variable name (e.g. OPENROUTER_API_KEY), never a raw API key",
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
    let valid_first = first.is_ascii_alphabetic() || first == '_';
    let valid_rest = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid_first || !valid_rest || name.len() > 128 {
        return Err(StoreError::InvalidInput(format!(
            "{}.api_key_env `{name}` must be a valid environment variable identifier (A-Z, 0-9, _) and never a raw secret",
            role.as_str()
        )));
    }
    Ok(())
}

/// Vault-persisted 4-slot model routing configuration (`vault_meta['model_routing']`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRoutingConfig {
    #[serde(default)]
    pub gate: ModelRoleSlot,
    #[serde(default)]
    pub compile: ModelRoleSlot,
    #[serde(default)]
    pub draft: ModelRoleSlot,
    #[serde(default)]
    pub embed: ModelRoleSlot,
    /// Allow `draft` (low-frequency Active Mode card writer) to fall back to the host's active chat
    /// model when `draft.route` is unset. `gate` and `compile` NEVER fall back to the chat model.
    #[serde(default = "default_true")]
    pub allow_chat_fallback_for_draft: bool,
}

impl Default for ModelRoutingConfig {
    fn default() -> Self {
        Self {
            gate: ModelRoleSlot::default(),
            compile: ModelRoleSlot::default(),
            draft: ModelRoleSlot::default(),
            embed: ModelRoleSlot::default(),
            allow_chat_fallback_for_draft: true,
        }
    }
}

impl ModelRoutingConfig {
    pub fn slot(&self, role: ModelRole) -> &ModelRoleSlot {
        match role {
            ModelRole::Gate => &self.gate,
            ModelRole::Compile => &self.compile,
            ModelRole::Draft => &self.draft,
            ModelRole::Embed => &self.embed,
        }
    }

    pub fn slot_mut(&mut self, role: ModelRole) -> &mut ModelRoleSlot {
        match role {
            ModelRole::Gate => &mut self.gate,
            ModelRole::Compile => &mut self.compile,
            ModelRole::Draft => &mut self.draft,
            ModelRole::Embed => &mut self.embed,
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
    pub draft: Option<ModelRoleSlot>,
    #[serde(default)]
    pub embed: Option<ModelRoleSlot>,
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

/// Full effective routing status across all four role slots.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveRoutingTable {
    pub gate: EffectiveRoleRoute,
    pub compile: EffectiveRoleRoute,
    pub draft: EffectiveRoleRoute,
    pub embed: EffectiveRoleRoute,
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

    EffectiveRoutingTable {
        gate,
        compile,
        draft,
        embed,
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

pub fn call_chat_completion(
    client: &HttpChatEndpoint,
    system_prompt: &str,
    user_prompt: &str,
    max_tokens: u32,
) -> Result<String, String> {
    let raw = client.endpoint.trim();
    let is_ollama = is_ollama_chat_path(raw);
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
            "max_tokens": max_tokens,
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
        let addr_str = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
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
            "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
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
/// in `argv` / process listings.
fn post_https_via_curl_stdin(
    url: &str,
    api_key: Option<&str>,
    payload: &[u8],
    timeout: Duration,
) -> Result<(u16, String), String> {
    let max_secs = timeout.as_secs().max(5);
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
        .map_err(|e| format!("failed spawning curl for HTTPS chat request: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(curl_cfg.as_bytes())
            .map_err(|e| format!("failed piping config to curl stdin: {e}"))?;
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
pub struct CompiledBlockSpec {
    pub node_id: String,
    pub memes: Vec<CompiledMemeSpec>,
    pub relations: Vec<CompiledRelationSpec>,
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
            if !memes.is_empty() || !relations.is_empty() {
                out.push(CompiledBlockSpec {
                    node_id: nid.to_owned(),
                    memes,
                    relations,
                });
            }
        }
        return Some(out);
    }

    if valid_block_ids.len() == 1 {
        let only_id = valid_block_ids.iter().next()?.clone();
        let memes = parse_meme_array(obj.get("memes"));
        let relations = parse_relations_array(obj.get("relations"), allowed_targets);
        if memes.is_empty() && relations.is_empty() {
            return Some(Vec::new());
        }
        return Some(vec![CompiledBlockSpec {
            node_id: only_id,
            memes,
            relations,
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
            if let Some(slot) = next_draft {
                cfg.draft = slot;
            }
            if let Some(slot) = next_embed {
                cfg.embed = slot;
            }
            if let Some(flag) = allow_fallback {
                cfg.allow_chat_fallback_for_draft = flag;
            }
            save_model_routing_in_tx(tx, &cfg)?;
            Ok(cfg)
        })?;

        let effective = resolve_effective_routing(&config);
        Ok(ModelRoutingOverview { config, effective })
    }

    pub(crate) fn run_llm_ontology_pass(
        &self,
        limit: usize,
        dry_run: bool,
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
                // Fail-closed `vault_only` boundary: never transmit `vault_only` nodes over any HTTP
                // compiler socket (even loopback proxies), matching `list_unembedded_nodes`.
                let vis_clause = "ev.effective_visibility <> 'vault_only'";
                let sql = format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     LEFT JOIN v8_compile_meta cm ON cm.node_id = n.id \
                     WHERE {vis_clause} \
                       AND n.kind IN ('block','turn_user','turn_assistant') \
                       AND length(trim(n.content)) >= 32 \
                       AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
                       AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                     ORDER BY n.created_at ASC, n.id ASC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], row_to_node)?;
                let mut pending = Vec::new();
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
                    let already: Option<(String, String)> = conn
                        .query_row(
                            "SELECT model, content_hash FROM v8_compile_meta WHERE node_id = ?1",
                            params![node.id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    let up_to_date = already
                        .as_ref()
                        .is_some_and(|(m, h)| m == &model_for_scan && h == &chash);
                    priors.push(node.clone());
                    if !up_to_date && pending.len() < max_items {
                        pending.push((node, chash));
                    }
                }

                let meme_sql = format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'meme' AND {vis_clause} \
                       AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
                       AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                     ORDER BY n.created_at ASC, n.id ASC LIMIT 48"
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
        let mut live_memes: BTreeMap<String, Option<String>> = existing_memes.into_iter().collect();

        for chunk in pending_nodes.chunks(COMPILER_BATCH_SIZE) {
            let batch_ids: BTreeSet<String> = chunk.iter().map(|(n, _)| n.id.clone()).collect();
            let candidate_priors: Vec<&Node> =
                select_relevant_priors(chunk, &prior_pool, &batch_ids, 16);
            let mut allowed_targets: BTreeSet<String> =
                candidate_priors.iter().map(|n| n.id.clone()).collect();
            allowed_targets.extend(batch_ids.iter().cloned());

            let memes_prompt = if live_memes.is_empty() {
                "(none yet)".to_owned()
            } else {
                live_memes
                    .iter()
                    .take(40)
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
                            compact_snippet(&n.content, 200)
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

            let system = [
                "You are the Stet v8 Ontological Graph & Formula Compiler.",
                "For each substantive block/turn, extract 1 to 3 concise lowercase domain meme concepts (reusing existing meme labels verbatim whenever applicable), an optional 1-line structural `formula` capturing the repeatable relational invariant across domains (omit if merely a plain topic noun), and directed epistemic/ontological relations (`source -> target_id`) to candidate prior nodes or sibling target nodes:",
                "- `supersedes`: this node replaces, updates, or retires an earlier draft/formulation in `target_id`",
                "- `contradicts`: this node falsifies, challenges, or stands in tension with `target_id`",
                "- `synthesizes`: this node reconciles or unifies `target_id` with another framework",
                "- `abstracts`: this node extracts a higher-level invariant or law generalizing `target_id`",
                "- `supports`: this node supplies formalization, evidence, or grounding for `target_id`",
                "- `aliases`: exact same thesis stated in a different register",
                "Skip purely operational/mechanical text.",
                "Return raw JSON only (no markdown fences) in one of these exact shapes:",
                "{\"action\":\"NO_OP\",\"reason\":\"...\"}",
                "{\"action\":\"COMPILE\",\"blocks\":[{\"node_id\":\"<exact node_id>\",\"memes\":[{\"label\":\"<concept>\",\"formula\":\"<optional 1-line invariant template>\"}],\"relations\":[{\"target_id\":\"<exact candidate or target node_id>\",\"type\":\"supersedes\"|\"contradicts\"|\"synthesizes\"|\"abstracts\"|\"supports\"|\"aliases\",\"rationale\":\"<one concise sentence>\"}]}]}",
            ]
            .join("\n");

            let user = format!(
                "Existing meme hubs: {memes_prompt}\n\n{priors_prompt}\n\nTarget nodes:\n{blocks_prompt}\n\nReturn raw JSON only."
            );

            summary.batches += 1;
            let raw_reply =
                call_chat_completion(&client, &system, &user, DEFAULT_COMPILER_MAX_TOKENS)
                    .map_err(|e| {
                        StoreError::InvalidInput(format!("compile LLM call failed: {e}"))
                    })?;

            let Some(compiled_blocks) =
                parse_compiler_json(&raw_reply, &batch_ids, &allowed_targets)
            else {
                continue;
            };

            for b in &compiled_blocks {
                for m in &b.memes {
                    let entry = live_memes.entry(m.label.clone()).or_insert(None);
                    if entry.is_none() && m.formula.is_some() {
                        *entry = m.formula.clone();
                    }
                }
            }

            let chunk_meta: Vec<(String, String)> = chunk
                .iter()
                .map(|(n, chash)| (n.id.clone(), chash.clone()))
                .collect();
            let bot_lbl = bot_label.clone();
            let model_tag = clean_model.clone();

            let (minted, arrows_created) = self.writer.write_value(move |tx| {
                ensure_compile_meta_table(tx)?;
                let now = now_ms();
                let bot = ensure_derived_actor_in_tx(tx, AuthorRole::Bot, &bot_lbl)?;
                let mut minted_count = 0usize;
                let mut arrow_count = 0usize;
                let mut compiled_set = BTreeSet::new();

                for block in &compiled_blocks {
                    compiled_set.insert(block.node_id.clone());
                    for meme_spec in &block.memes {
                        let outcome = ensure_meme_with_formula_in_tx(
                            tx,
                            &meme_spec.label,
                            false,
                            meme_spec.formula.as_deref(),
                            now,
                        )?;
                        if !outcome.reused {
                            minted_count += 1;
                        }
                        let existing_tag: Option<String> = tx
                            .query_row(
                                "SELECT id FROM arrows \
                                 WHERE source_id = ?1 AND target_id = ?2 \
                                   AND role = 'associative' AND type = 'tagged_with' \
                                   AND status <> 'pruned' AND valid_until IS NULL \
                                 LIMIT 1",
                                params![block.node_id, outcome.node.id],
                                |r| r.get(0),
                            )
                            .optional()?;
                        let aid = match existing_tag {
                            Some(id) => id,
                            None => {
                                arrow_count += 1;
                                insert_arrow_returning_id_in_tx(
                                    tx,
                                    &NewArrow {
                                        id: String::new(),
                                        source_id: block.node_id.clone(),
                                        target_id: outcome.node.id.clone(),
                                        role: ArrowRole::Associative,
                                        arrow_type: ArrowType::TaggedWith,
                                        author_pubkey: bot.pubkey.clone(),
                                        status: ArrowStatus::Proposed,
                                        rationale: Some(format!(
                                            "Compiled concept #{}",
                                            outcome.node.content
                                        )),
                                        meta_json: None,
                                        valid_from: now,
                                        valid_until: None,
                                        created_at: now,
                                    },
                                )?
                            }
                        };
                        upsert_witness_if_source_node_in_tx(tx, &block.node_id, &aid, true, now)?;
                    }

                    for rel in &block.relations {
                        if rel.target_id == block.node_id {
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
                                arrow_count += 1;
                                insert_arrow_returning_id_in_tx(
                                    tx,
                                    &NewArrow {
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
                                    },
                                )?
                            }
                        };
                        upsert_witness_if_source_node_in_tx(tx, &block.node_id, &aid, true, now)?;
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

            summary.compiled_nodes += chunk.len();
            summary.minted_memes += minted;
            summary.created_arrows += arrows_created;
        }

        Ok(summary)
    }
}
