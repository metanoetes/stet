//! Provider layer, pure half (Phase 3 slice A; `SPEC.md` §4 Layer 3).
//!
//! Four provider shapes — `ollama`, `openai-compatible`, `anthropic`, `gemini` — each split into a pure request
//! builder and reply parser (`build_request` / `parse_reply`), plus the Ollama model catalog
//! (`build_catalog_request` / `parse_catalog`). The code that actually sends an `HttpRequest` lives in `net/`;
//! nothing here opens a socket, reads a clock, or touches a `KeyStore`. Every function is unit-tested against the
//! recorded bodies in `contract/fixtures/models/` and no test performs a network call.
//!
//! Secrets. `ModelConfig` has no key field and never will: API keys live in the OS keychain under
//! `keychain::model_key_ref`. `build_request` takes the key by reference and puts it exactly where the provider's
//! documentation says (a header, never a URL, so it cannot leak through a logged or proxied URL). `HttpRequest`'s
//! `Debug` redacts it, and every `ModelError` is built from a status code and the provider's own `error.message`,
//! never from the request. `net::complete` additionally scrubs the key from anything a server might echo back.
//!
//! No model id is invented anywhere: the config's `model_id` is required, and for Ollama it comes from
//! `/api/tags` (`parse_catalog`), for cloud providers the author types it.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Loopback, per the Phase 3 ruling: Ollama-on-loopback is the recommended default.
pub const OLLAMA_DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434";
pub const ANTHROPIC_DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
pub const GEMINI_DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com";
/// The only `anthropic-version` this code speaks.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
/// Anthropic requires `max_tokens`; used when the caller leaves it unset.
pub const ANTHROPIC_DEFAULT_MAX_TOKENS: u32 = 1024;

const MAX_MODEL_ID_CHARS: usize = 200;
const MAX_BASE_URL_CHARS: usize = 2_048;
/// Longest API key accepted (also enforced by `keychain::set_model_key`; the two are cross-checked by test).
pub const MAX_KEY_CHARS: usize = 4_096;
/// How much of a provider's error message is kept. Enough to act on, too little to carry a document.
const MAX_ERROR_MESSAGE_CHARS: usize = 300;
/// Header names whose values are secrets in `HttpRequest`'s `Debug`.
const SECRET_HEADERS: [&str; 3] = ["authorization", "x-api-key", "x-goog-api-key"];
const NO_PROVIDER_MESSAGE: &str = "(the provider gave no error message)";

// ------------------------------------------------------------------------------------------------
// configuration shapes

/// The two slots. They are different jobs and never share a default (Phase 3 ruling).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigId {
    Background,
    Agent,
}

impl ConfigId {
    pub const ALL: [ConfigId; 2] = [ConfigId::Background, ConfigId::Agent];

    pub fn as_str(self) -> &'static str {
        match self {
            ConfigId::Background => "background",
            ConfigId::Agent => "agent",
        }
    }

    pub fn from_sql(s: &str) -> Option<Self> {
        match s {
            "background" => Some(ConfigId::Background),
            "agent" => Some(ConfigId::Agent),
            _ => None,
        }
    }
}

impl std::fmt::Display for ConfigId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The four request/response shapes. The SQL spelling is the kebab-case name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    Ollama,
    OpenaiCompatible,
    Anthropic,
    Gemini,
}

impl ProviderKind {
    pub const ALL: [ProviderKind; 4] =
        [ProviderKind::Ollama, ProviderKind::OpenaiCompatible, ProviderKind::Anthropic, ProviderKind::Gemini];

    pub fn as_str(self) -> &'static str {
        match self {
            ProviderKind::Ollama => "ollama",
            ProviderKind::OpenaiCompatible => "openai-compatible",
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::Gemini => "gemini",
        }
    }

    pub fn from_sql(s: &str) -> Option<Self> {
        match s {
            "ollama" => Some(ProviderKind::Ollama),
            "openai-compatible" => Some(ProviderKind::OpenaiCompatible),
            "anthropic" => Some(ProviderKind::Anthropic),
            "gemini" => Some(ProviderKind::Gemini),
            _ => None,
        }
    }

    /// The documented endpoint root used when the config leaves `base_url` empty. There is no single default for
    /// an "openai-compatible" endpoint (OpenRouter, LM Studio, llama.cpp, vLLM, ...): the author must type one.
    pub fn default_base_url(self) -> Option<&'static str> {
        match self {
            ProviderKind::Ollama => Some(OLLAMA_DEFAULT_BASE_URL),
            ProviderKind::OpenaiCompatible => None,
            ProviderKind::Anthropic => Some(ANTHROPIC_DEFAULT_BASE_URL),
            ProviderKind::Gemini => Some(GEMINI_DEFAULT_BASE_URL),
        }
    }

    /// Ollama on loopback needs no key; every cloud provider does.
    pub fn needs_key(self) -> bool {
        !matches!(self, ProviderKind::Ollama)
    }

    /// The header the provider's documentation names for the key, if any.
    pub fn key_header(self) -> Option<&'static str> {
        match self {
            ProviderKind::Ollama => None,
            ProviderKind::OpenaiCompatible => Some("authorization"),
            ProviderKind::Anthropic => Some("x-api-key"),
            ProviderKind::Gemini => Some("x-goog-api-key"),
        }
    }
}

impl std::fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One persisted configuration (the `model_configs` row). No key field, ever: the key's existence is asked of the
/// keychain, not stored here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelConfig {
    pub config_id: ConfigId,
    pub kind: ProviderKind,
    /// `None` = the provider's documented default endpoint.
    pub base_url: Option<String>,
    /// Never invented: picked from `/api/tags` (Ollama) or typed by the author. Empty only on a disabled slot.
    pub model_id: String,
    /// 0 on first launch. Nothing is contacted while this is false.
    pub enabled: bool,
}

impl ModelConfig {
    /// What must hold for the row to be stored: an endpoint that parses, a model id that is safe for the
    /// provider's request, and no enabled slot without a model. An empty `model_id` is allowed only while disabled
    /// (that is the first-launch state of both slots).
    pub fn validate(&self) -> Result<(), ModelError> {
        if let Some(base) = &self.base_url {
            validate_base_url(base)?;
        }
        if self.model_id.is_empty() {
            if self.enabled {
                return Err(ModelError::Config("an enabled config needs a model id".into()));
            }
        } else {
            validate_model_id(self.kind, &self.model_id)?;
        }
        Ok(())
    }

    /// The endpoint root: the config's own, or the provider default.
    pub fn resolve_base_url(&self) -> Result<String, ModelError> {
        resolve_base_url(self.kind, self.base_url.as_deref())
    }
}

// ------------------------------------------------------------------------------------------------
// prompts and generation options

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

/// A chat-shaped prompt. System messages come first; the rest are alternating turns. Each provider builder maps
/// this onto its own body (Anthropic and Gemini take the system text as a top-level field).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Prompt {
    pub messages: Vec<Message>,
}

impl Prompt {
    pub fn system_user(system: impl Into<String>, user: impl Into<String>) -> Self {
        Prompt {
            messages: vec![
                Message { role: Role::System, content: system.into() },
                Message { role: Role::User, content: user.into() },
            ],
        }
    }

    pub fn validate(&self) -> Result<(), ModelError> {
        if self.messages.is_empty() {
            return Err(ModelError::Prompt("a prompt needs at least one message".into()));
        }
        let mut seen_turn = false;
        for m in &self.messages {
            if m.content.is_empty() {
                return Err(ModelError::Prompt("a message has empty content".into()));
            }
            if m.role == Role::System {
                if seen_turn {
                    return Err(ModelError::Prompt("system messages must come before the turns".into()));
                }
            } else {
                seen_turn = true;
            }
        }
        if !seen_turn {
            return Err(ModelError::Prompt("a prompt needs at least one user or assistant message".into()));
        }
        Ok(())
    }

    /// Leading system messages joined by a blank line.
    fn system_text(&self) -> Option<String> {
        let parts: Vec<&str> = self
            .messages
            .iter()
            .take_while(|m| m.role == Role::System)
            .map(|m| m.content.as_str())
            .collect();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    /// Everything after the system messages.
    fn turns(&self) -> &[Message] {
        let n = self.messages.iter().take_while(|m| m.role == Role::System).count();
        &self.messages[n..]
    }
}

/// Generation options; `None` leaves the provider default. Anthropic always needs `max_tokens`, so an unset value
/// there becomes `ANTHROPIC_DEFAULT_MAX_TOKENS`. `temperature` is `f64` so `0.2` serialises as `0.2`, not the
/// `f32` widening `0.20000000298023224`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GenOptions {
    pub temperature: Option<f64>,
    pub max_tokens: Option<u32>,
}

impl GenOptions {
    pub fn validate(&self) -> Result<(), ModelError> {
        if let Some(t) = self.temperature {
            if !t.is_finite() || !(0.0..=2.0).contains(&t) {
                return Err(ModelError::Config(format!("temperature {t} is not between 0 and 2")));
            }
        }
        if let Some(m) = self.max_tokens {
            if m == 0 || m > 1_000_000 {
                return Err(ModelError::Config(format!("max_tokens {m} is not between 1 and 1_000_000")));
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------------------------------------------
// the HTTP shapes (data only; `net/` sends them)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
        }
    }
}

/// What `build_request` / `build_catalog_request` produce. Carries the key in a header; `Debug` redacts it.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// JSON text. Never contains the key.
    pub body: String,
}

impl HttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// The URL with any `key=` query parameter masked (defence in depth: the builders never put it there).
    pub fn redacted_url(&self) -> String {
        redact_query_param(&self.url, "key")
    }
}

impl std::fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let headers: Vec<(&str, String)> = self
            .headers
            .iter()
            .map(|(k, v)| {
                let redacted = if SECRET_HEADERS.iter().any(|s| k.eq_ignore_ascii_case(s)) { "[redacted]".into() } else { v.clone() };
                (k.as_str(), redacted)
            })
            .collect();
        f.debug_struct("HttpRequest")
            .field("method", &self.method.as_str())
            .field("url", &self.redacted_url())
            .field("headers", &headers)
            .field("body", &self.body)
            .finish()
    }
}

/// Why a transport failed, so the retry policy can be exact without parsing messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportFailure {
    /// The endpoint could not be reached at all (refused, reset, DNS). The one failure retried once.
    Connect,
    /// The hard timeout expired. Never retried.
    Timeout,
    /// Certificate or handshake failure.
    Tls,
    /// Everything else on the wire (I/O, malformed response, body too large).
    Io,
}

// ------------------------------------------------------------------------------------------------
// replies

/// The model's answer, extracted. Nothing else from the provider's envelope is kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    pub model: Option<String>,
    pub finish_reason: Option<String>,
}

/// One installed Ollama model, from `GET /api/tags`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntry {
    pub name: String,
    pub size_bytes: Option<u64>,
    pub family: Option<String>,
    pub parameter_size: Option<String>,
}

// ------------------------------------------------------------------------------------------------
// errors
//
// By construction no variant can hold the key: the request (which has it) is never a field, `Http`/`Provider`
// carry a status and the provider's own `error.message`, and `Transport` messages come through `strip_urls`.
// `net::complete` scrubs the key from every error before returning it as a last line of defence.

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    #[error("model config: {0}")]
    Config(String),
    #[error("prompt: {0}")]
    Prompt(String),
    #[error("{kind} needs an API key, and none is stored for this config")]
    MissingKey { kind: ProviderKind },
    #[error("the stored API key is not usable (empty, too long, or contains control characters)")]
    InvalidKey,
    #[error("{kind} answered HTTP {status}: {message}")]
    Http { kind: ProviderKind, status: u16, message: String },
    #[error("{kind} returned an error object in a successful response: {message}")]
    Provider { kind: ProviderKind, message: String },
    #[error("{kind} answered with a body that is not the expected shape: {reason}")]
    Protocol { kind: ProviderKind, reason: String },
    #[error("the model call did not finish within {ms} ms")]
    Timeout { ms: u64 },
    #[error("could not reach the endpoint ({failure:?}): {message}")]
    Transport { failure: TransportFailure, message: String },
}

/// The statuses a provider asks you to retry (429 + 5xx), plus Anthropic's `529 overloaded`.
pub fn is_retryable_status(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504 | 529)
}

impl ModelError {
    /// The failures `net::complete` retries once: the endpoint could not be reached, or it asked for a retry.
    pub fn is_retryable(&self) -> bool {
        match self {
            ModelError::Transport { failure: TransportFailure::Connect, .. } => true,
            ModelError::Http { status, .. } => is_retryable_status(*status),
            _ => false,
        }
    }
}

/// Ollama reports some failures inside a 200: `{"error": "..."}`.
fn provider_error_object(kind: ProviderKind, raw: &str) -> ModelError {
    ModelError::Provider { kind, message: tidy_message(Some(raw)).unwrap_or_else(|| NO_PROVIDER_MESSAGE.to_string()) }
}

// ------------------------------------------------------------------------------------------------
// request building

/// Build the provider's chat request. Pure: same config, key, prompt and options always produce the same
/// `HttpRequest`. The key lands in the header the provider documents and nowhere else.
pub fn build_request(
    cfg: &ModelConfig,
    api_key: Option<&str>,
    prompt: &Prompt,
    opts: &GenOptions,
) -> Result<HttpRequest, ModelError> {
    prompt.validate()?;
    opts.validate()?;
    let model_id = validate_model_id(cfg.kind, &cfg.model_id)?;
    let base = cfg.resolve_base_url()?;
    let key = match (cfg.kind.needs_key(), api_key) {
        (false, _) => None,
        (true, Some(k)) => {
            validate_key(k)?;
            Some(k)
        }
        (true, None) => return Err(ModelError::MissingKey { kind: cfg.kind }),
    };

    let (path, extra_headers, body): (String, Vec<(&'static str, String)>, Value) = match cfg.kind {
        ProviderKind::Ollama => {
            let mut body = json!({ "model": model_id, "messages": chat_messages(prompt), "stream": false });
            if let Some(o) = ollama_options(opts) {
                body["options"] = o;
            }
            ("/api/chat".to_string(), Vec::new(), body)
        }
        ProviderKind::OpenaiCompatible => {
            let mut body = json!({ "model": model_id, "messages": chat_messages(prompt), "stream": false });
            put(&mut body, "temperature", opts.temperature);
            put(&mut body, "max_tokens", opts.max_tokens);
            ("/v1/chat/completions".to_string(), vec![("authorization", format!("Bearer {}", key.unwrap_or_default()))], body)
        }
        ProviderKind::Anthropic => {
            if prompt.turns().first().is_some_and(|m| m.role != Role::User) {
                return Err(ModelError::Prompt("anthropic needs the first non-system message to be a user message".into()));
            }
            let mut body = json!({
                "model": model_id,
                "max_tokens": opts.max_tokens.unwrap_or(ANTHROPIC_DEFAULT_MAX_TOKENS),
                "messages": anthropic_turns(prompt),
            });
            if let Some(system) = prompt.system_text() {
                body["system"] = Value::String(system);
            }
            put(&mut body, "temperature", opts.temperature);
            (
                "/v1/messages".to_string(),
                vec![("x-api-key", key.unwrap_or_default().to_string()), ("anthropic-version", ANTHROPIC_VERSION.to_string())],
                body,
            )
        }
        ProviderKind::Gemini => {
            let mut body = json!({ "contents": gemini_turns(prompt) });
            if let Some(system) = prompt.system_text() {
                body["systemInstruction"] = json!({ "parts": [{ "text": system }] });
            }
            if let Some(g) = gemini_generation_config(opts) {
                body["generationConfig"] = g;
            }
            // The key goes in the header, not the `?key=` query, so it never appears in a URL.
            (
                format!("/v1beta/models/{model_id}:generateContent"),
                vec![("x-goog-api-key", key.unwrap_or_default().to_string())],
                body,
            )
        }
    };

    let mut headers: Vec<(String, String)> = vec![("content-type".to_string(), "application/json".to_string())];
    headers.extend(extra_headers.into_iter().map(|(k, v)| (k.to_string(), v)));

    Ok(HttpRequest {
        method: Method::Post,
        url: join_url(&base, &path),
        headers,
        body: serde_json::to_string(&body).expect("serialising a serde_json::Value cannot fail"),
    })
}

/// `GET {base}/api/tags`: Ollama's list of installed models. The only source of model ids for an Ollama config.
pub fn build_catalog_request(base_url: Option<&str>) -> Result<HttpRequest, ModelError> {
    let base = resolve_base_url(ProviderKind::Ollama, base_url)?;
    Ok(HttpRequest {
        method: Method::Get,
        url: join_url(&base, "/api/tags"),
        headers: vec![("accept".to_string(), "application/json".to_string())],
        body: String::new(),
    })
}

fn chat_messages(prompt: &Prompt) -> Value {
    Value::Array(prompt.messages.iter().map(|m| json!({ "role": m.role, "content": m.content })).collect())
}

fn anthropic_turns(prompt: &Prompt) -> Value {
    Value::Array(prompt.turns().iter().map(|m| json!({ "role": m.role, "content": m.content })).collect())
}

fn gemini_turns(prompt: &Prompt) -> Value {
    prompt
        .turns()
        .iter()
        .map(|m| {
            // Gemini calls the assistant `model`.
            let role = if m.role == Role::Assistant { "model" } else { "user" };
            json!({ "role": role, "parts": [{ "text": m.content }] })
        })
        .collect()
}

fn ollama_options(opts: &GenOptions) -> Option<Value> {
    let mut o = serde_json::Map::new();
    if let Some(t) = opts.temperature {
        o.insert("temperature".into(), json!(t));
    }
    if let Some(m) = opts.max_tokens {
        o.insert("num_predict".into(), json!(m));
    }
    (!o.is_empty()).then(|| Value::Object(o))
}

fn gemini_generation_config(opts: &GenOptions) -> Option<Value> {
    let mut g = serde_json::Map::new();
    if let Some(t) = opts.temperature {
        g.insert("temperature".into(), json!(t));
    }
    if let Some(m) = opts.max_tokens {
        g.insert("maxOutputTokens".into(), json!(m));
    }
    (!g.is_empty()).then(|| Value::Object(g))
}

fn put(body: &mut Value, key: &str, value: impl Into<Value>) {
    let v = value.into();
    if !v.is_null() {
        body[key] = v;
    }
}

// ------------------------------------------------------------------------------------------------
// reply parsing

/// Parse a chat response body. `2xx` must match the provider's documented envelope or the call fails as
/// `Protocol`; anything else becomes `Http` with the provider's own `error.message` (trimmed, flattened).
pub fn parse_reply(kind: ProviderKind, status: u16, body: &str) -> Result<Reply, ModelError> {
    let v: Value = serde_json::from_str(body).map_err(|e| {
        if is_success(status) {
            ModelError::Protocol { kind, reason: format!("body is not JSON ({e})") }
        } else {
            ModelError::Http { kind, status, message: "(the body is not JSON)".into() }
        }
    })?;
    if !is_success(status) {
        return Err(ModelError::Http { kind, status, message: provider_error_message(kind, &v) });
    }
    // Ollama reports some failures inside a 200.
    if let Some(err) = v.get("error").and_then(Value::as_str) {
        return Err(provider_error_object(kind, err));
    }
    let (text, model, finish_reason) = match kind {
        ProviderKind::Ollama => {
            let text = v.pointer("/message/content").and_then(Value::as_str).ok_or_else(|| ModelError::Protocol {
                kind,
                reason: "message.content is missing or not a string".into(),
            })?;
            (text.to_string(), v.pointer("/model"), v.pointer("/done_reason"))
        }
        ProviderKind::OpenaiCompatible => {
            let text = v.pointer("/choices/0/message/content").and_then(Value::as_str).ok_or_else(|| {
                ModelError::Protocol { kind, reason: "choices[0].message.content is missing or null".into() }
            })?;
            (text.to_string(), v.pointer("/model"), v.pointer("/choices/0/finish_reason"))
        }
        ProviderKind::Anthropic => {
            let parts = v
                .get("content")
                .and_then(Value::as_array)
                .ok_or_else(|| ModelError::Protocol { kind, reason: "content is not an array".into() })?;
            let text: String = parts
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("");
            if text.is_empty() {
                return Err(ModelError::Protocol { kind, reason: "content carries no text block".into() });
            }
            (text, v.pointer("/model"), v.pointer("/stop_reason"))
        }
        ProviderKind::Gemini => {
            let Some(candidate) = v.pointer("/candidates/0") else {
                let block = v.pointer("/promptFeedback/blockReason").and_then(Value::as_str).unwrap_or("no candidate");
                return Err(ModelError::Protocol { kind, reason: format!("the prompt was blocked ({block})") });
            };
            let parts = candidate.pointer("/content/parts").and_then(Value::as_array).ok_or_else(|| {
                ModelError::Protocol { kind, reason: "candidates[0].content.parts is missing".into() }
            })?;
            let text: String = parts
                .iter()
                .filter(|p| p.get("thought").and_then(Value::as_bool) != Some(true))
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("");
            if text.is_empty() {
                return Err(ModelError::Protocol { kind, reason: "candidates[0] carries no text part".into() });
            }
            (text, v.pointer("/modelVersion"), candidate.pointer("/finishReason"))
        }
    };
    Ok(Reply {
        text,
        model: model.and_then(Value::as_str).map(str::to_string),
        finish_reason: finish_reason.and_then(Value::as_str).map(str::to_string),
    })
}

/// Parse `GET /api/tags`.
pub fn parse_catalog(status: u16, body: &str) -> Result<Vec<CatalogEntry>, ModelError> {
    let kind = ProviderKind::Ollama;
    let v: Value = serde_json::from_str(body).map_err(|e| ModelError::Protocol { kind, reason: format!("body is not JSON ({e})") })?;
    if !is_success(status) {
        return Err(ModelError::Http { kind, status, message: provider_error_message(kind, &v) });
    }
    let models = v
        .get("models")
        .and_then(Value::as_array)
        .ok_or_else(|| ModelError::Protocol { kind, reason: "models is not an array".into() })?;
    let mut out = Vec::with_capacity(models.len());
    for m in models {
        let name = m
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| ModelError::Protocol { kind, reason: "a model entry has no name".into() })?;
        let size_bytes = m.get("size").and_then(Value::as_u64);
        let family = m.pointer("/details/family").and_then(Value::as_str).map(str::to_string);
        let parameter_size = m.pointer("/details/parameter_size").and_then(Value::as_str).map(str::to_string);
        out.push(CatalogEntry { name: name.to_string(), size_bytes, family, parameter_size });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

fn is_success(status: u16) -> bool {
    (200..300).contains(&status)
}

/// The provider's own error text, in each documented shape, else a fixed placeholder. Never the raw body.
fn provider_error_message(kind: ProviderKind, v: &Value) -> String {
    let msg = match kind {
        ProviderKind::Ollama => v.get("error").and_then(Value::as_str),
        ProviderKind::OpenaiCompatible => v.pointer("/error/message").and_then(Value::as_str),
        ProviderKind::Anthropic => v.pointer("/error/message").and_then(Value::as_str),
        ProviderKind::Gemini => v.pointer("/error/message").and_then(Value::as_str),
    };
    tidy_message(msg).unwrap_or_else(|| NO_PROVIDER_MESSAGE.to_string())
}

/// First `MAX_ERROR_MESSAGE_CHARS` characters, whitespace flattened, trimmed; `None` when there is nothing.
fn tidy_message(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(raw.len().min(MAX_ERROR_MESSAGE_CHARS));
    let mut last_space = false;
    for ch in raw.chars() {
        if out.chars().count() >= MAX_ERROR_MESSAGE_CHARS {
            break;
        }
        if ch.is_control() || ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    let trimmed = out.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

// ------------------------------------------------------------------------------------------------
// validation helpers (pure)

/// A base URL is `http(s)://host[:port][/prefix]` and nothing else: no userinfo (a key pasted into a URL would
/// be stored in SQLite), no query, no fragment, no whitespace. Returned without trailing slashes.
pub fn validate_base_url(raw: &str) -> Result<String, ModelError> {
    let bad = |why: &str| ModelError::Config(format!("base url {why}"));
    let s = raw.trim();
    if s.is_empty() {
        return Err(bad("is empty"));
    }
    if s.len() > MAX_BASE_URL_CHARS {
        return Err(bad("is too long"));
    }
    let (scheme, rest) = s.split_once("://").ok_or_else(|| bad("must start with http:// or https://"))?;
    if scheme != "http" && scheme != "https" {
        return Err(bad("must start with http:// or https://"));
    }
    if rest.is_empty() {
        return Err(bad("has no host"));
    }
    if rest.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(bad("contains whitespace or control characters"));
    }
    for forbidden in ['@', '?', '#', '\\'] {
        if rest.contains(forbidden) {
            return Err(bad("must not contain a user:password, a query or a fragment"));
        }
    }
    let host = rest.split('/').next().unwrap_or_default();
    // `host[:port]`; an empty name in front of a port is not a host.
    let hostname = host.rsplit_once(':').map_or(host, |(h, _)| h);
    if hostname.is_empty() {
        return Err(bad("has no host"));
    }
    Ok(s.trim_end_matches('/').to_string())
}

/// Model ids go into a JSON body for three shapes and into the URL path for Gemini, so the rule is the strict one.
/// Returns the id as the request should carry it: for Gemini a `models/` prefix the author pasted is dropped
/// (the builder supplies it).
pub fn validate_model_id<'a>(kind: ProviderKind, model_id: &'a str) -> Result<&'a str, ModelError> {
    let bad = |why: &str| ModelError::Config(format!("model id {why}"));
    if model_id.trim().is_empty() {
        return Err(bad("is empty (no model id is ever invented: pick one from the Ollama catalog or type it)"));
    }
    if model_id.len() > MAX_MODEL_ID_CHARS || model_id.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(bad("has whitespace, control characters or is too long"));
    }
    if kind == ProviderKind::Gemini {
        let id = model_id.strip_prefix("models/").unwrap_or(model_id);
        if !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
            return Err(bad("for gemini may only contain letters, digits, '.', '_' and '-'"));
        }
        Ok(id)
    } else {
        Ok(model_id)
    }
}

/// A key is an opaque string: non-empty, bounded, and free of control characters (a newline in a header value is
/// an injection vector). Never trimmed — the stored key is exactly what was given.
pub fn validate_key(key: &str) -> Result<(), ModelError> {
    if key.is_empty() || key.len() > MAX_KEY_CHARS || key.chars().any(char::is_control) {
        return Err(ModelError::InvalidKey);
    }
    Ok(())
}

fn resolve_base_url(kind: ProviderKind, base_url: Option<&str>) -> Result<String, ModelError> {
    match base_url.map(str::trim).filter(|b| !b.is_empty()) {
        Some(b) => validate_base_url(b),
        None => kind.default_base_url().map(str::to_string).ok_or_else(|| {
            ModelError::Config("openai-compatible endpoints have no default: set the base url (for example https://api.openai.com)".into())
        }),
    }
}

fn join_url(base: &str, path: &str) -> String {
    format!("{}{}", base.trim_end_matches('/'), path)
}

/// Replace every occurrence of `secret` with `[redacted]`. Used by `net::complete` on anything a server said.
pub fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() || !text.contains(secret) {
        return text.to_string();
    }
    text.replace(secret, "[redacted]")
}

/// Replace every `<scheme>://…` URL with `<url>`, so a transport error (which likes to quote the address it was
/// fetching) cannot carry a query string or a path. Sentence punctuation right after a URL is kept.
pub fn strip_urls(text: &str) -> String {
    /// A URL ends at whitespace, a quote, or a closing bracket.
    const END: &[char] = &[' ', '\t', '\n', '\r', '"', '\'', ')', ']', '>', '<'];
    /// Trailing characters that belong to the sentence, not the URL.
    const TRAILING: &[char] = &['.', ',', ';', ':', '!', '?'];
    fn is_scheme_char(c: char) -> bool {
        c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(slash) = rest.find("://") {
        // The scheme is the run of scheme characters immediately before "://".
        let scheme_start = match rest[..slash].rfind(|c: char| !is_scheme_char(c)) {
            Some(i) => i + 1,
            None => 0,
        };
        if scheme_start == slash {
            // "://" with no scheme in front is not a URL; keep it and move on.
            out.push_str(&rest[..=slash + 2]);
            rest = &rest[slash + 3..];
            continue;
        }
        let after = &rest[slash + 3..];
        let url_end = after.find(|c: char| END.contains(&c)).unwrap_or(after.len());
        let url = &rest[scheme_start..slash + 3 + url_end];
        let url_core = url.trim_end_matches(|c: char| TRAILING.contains(&c));
        out.push_str(&rest[..scheme_start]);
        out.push_str("<url>");
        out.push_str(&url[url_core.len()..]);
        rest = &after[url_end..];
    }
    out.push_str(rest);
    out
}

/// Mask `name=<value>` in a query string (defence in depth for `HttpRequest`'s `Debug`).
fn redact_query_param(url: &str, name: &str) -> String {
    let Some((before, query)) = url.split_once('?') else { return url.to_string() };
    let masked: Vec<String> = query
        .split('&')
        .map(|pair| {
            let (k, _) = pair.split_once('=').unwrap_or((pair, ""));
            if k.eq_ignore_ascii_case(name) {
                format!("{k}=[redacted]")
            } else {
                pair.to_string()
            }
        })
        .collect();
    format!("{before}?{}", masked.join("&"))
}

#[cfg(test)]
include!("models_tests.rs");
