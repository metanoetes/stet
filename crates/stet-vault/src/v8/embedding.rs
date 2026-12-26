//! Deterministic, local 384-dimensional vectors for the Stage 1 vector route.
//!
//! This is a dependency-free hashing embedder, not a semantic transformer. It gives the field a
//! real local-vector entry route (normalized 384-d vectors written to sqlite-vec) without a model
//! download or a network call. A host-level semantic embedder can replace it later by writing
//! vectors through the same `Vault::upsert_embedding` boundary; the schema and fusion are
//! unchanged.
//!
//! Every feature is hashed into [`FEATURE_BUCKETS`] independent signed slots, so two unrelated
//! features only "collide" when *all* buckets agree. With a single slot, 384 dimensions put a
//! spurious shared feature between roughly one in every 700 feature pairs, which at the cosine
//! floor in `retrieval` is indistinguishable from a real one-token match; three buckets make
//! that negligible while leaving the cosine of a genuinely shared feature unchanged.

/// Required embedding dimension (`nodes_vec.embedding float[384]`).
pub const EMBEDDING_DIM: usize = 384;

/// Default lexical hashing vector space tag (`nodes_vec`).
pub const DEFAULT_EMBEDDING_SPACE: &str = "fnv1a-384-v1";

/// `vault_meta` key recording the active homogeneous neural embedding space (`nodes_semantic_vec`).
pub const ACTIVE_EMBEDDING_SPACE_KEY: &str = "active_embedding_space";

/// Default model name when `STET_EMBEDDING_URL` is set without `STET_EMBEDDING_MODEL`.
pub const DEFAULT_SEMANTIC_EMBEDDING_MODEL: &str = "text-embedding-3-small";

/// Canonicalize an embedding model identifier by trimming whitespace and stripping a leading
/// `ollama/` or `local/` provider prefix (case-insensitive) so Rust and Node record identical
/// canonical model IDs in `active_embedding_space` and `v8_embedding_meta`.
pub fn normalize_embedding_model_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((prov, rest)) = trimmed.split_once('/') {
        if matches!(
            prov.trim().to_ascii_lowercase().as_str(),
            "ollama" | "local"
        ) {
            return rest.trim().to_owned();
        }
    }
    trimmed.to_owned()
}

/// Default query-time embedding timeout in milliseconds.
pub const DEFAULT_QUERY_EMBED_TIMEOUT_MS: u64 = 1_500;

/// Minimum batch/backfill embedding timeout in milliseconds (even for 1-item batches).
pub const MIN_BATCH_EMBED_TIMEOUT_MS: u64 = 30_000;

/// Maximum buffered HTTP response size (32 MiB) accepted from an embedding server.
const MAX_HTTP_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// Bounded retry backoffs (3 attempts total) for transient I/O errors during batch backfill.
const BATCH_RETRY_BACKOFFS_MS: [u64; 2] = [150, 400];

/// Maximum cached query embeddings retained in memory by [`EmbedderGate`].
pub const MAX_QUERY_EMBED_CACHE: usize = 128;

/// Independent signed slots each unigram/bigram is hashed into (multi-bucket feature hashing).
pub const FEATURE_BUCKETS: usize = 3;

fn fnv1a64(bytes: &[u8]) -> u64 {
    fnv1a64_continue(0xcbf29ce484222325, bytes)
}

/// Continue an FNV-1a 64-bit hash from `state` over `bytes`.
fn fnv1a64_continue(mut state: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        state ^= u64::from(*byte);
        state = state.wrapping_mul(0x100000001b3);
    }
    state
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '-'
}

/// Tokenize for the local hash embedder: lowercase alphanumeric runs.
fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for ch in text.chars().flat_map(char::to_lowercase) {
        if is_word_char(ch) {
            current.push(ch);
        } else if !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Add `weight / FEATURE_BUCKETS` with a derived sign at each of the feature's buckets. Splitting
/// the weight this way keeps the cosine between two vectors that share the feature at exactly
/// `weight² / (|a|·|b|)`, the value a single slot would have given.
fn add_feature(vector: &mut [f32; EMBEDDING_DIM], feature: &str, weight: f32) {
    let base = fnv1a64(feature.as_bytes());
    let share = weight / FEATURE_BUCKETS as f32;
    for bucket in 0..FEATURE_BUCKETS {
        let hash = fnv1a64_continue(base, &[bucket as u8]);
        let index = (hash % EMBEDDING_DIM as u64) as usize;
        let sign = if (hash >> 63) == 0 { 1.0 } else { -1.0 };
        vector[index] += sign * share;
    }
}

/// Hash `text` into a unit-length 384-d vector.
///
/// Unigrams carry weight 1, adjacent bigrams 0.5. The same text always produces the same vector.
/// Empty/wordless text yields the zero vector (and the vector route is then unavailable for that
/// query; it is not treated as a perfect match).
pub fn hash_embedding_384(text: &str) -> [f32; EMBEDDING_DIM] {
    let tokens = tokens(text);
    let mut vector = [0.0_f32; EMBEDDING_DIM];
    for token in &tokens {
        add_feature(&mut vector, &format!("u:{token}"), 1.0);
    }
    for pair in tokens.windows(2) {
        add_feature(&mut vector, &format!("b:{}:{}", pair[0], pair[1]), 0.5);
    }
    let norm = vector
        .iter()
        .map(|value| f64::from(*value) * f64::from(*value))
        .sum::<f64>()
        .sqrt();
    if norm > 0.0 {
        for value in &mut vector {
            *value = (f64::from(*value) / norm) as f32;
        }
    }
    vector
}

/// True when `vector` carries no direction (wordless text, or an unset placeholder). Such a
/// vector has no cosine with anything and must never be treated as a match.
pub fn is_zero_vector(vector: &[f32]) -> bool {
    vector.iter().all(|value| *value == 0.0)
}

/// True when a vector can be written to and searched through sqlite-vec.
pub fn is_valid_embedding(vector: &[f32]) -> bool {
    vector.len() == EMBEDDING_DIM && vector.iter().all(|value| value.is_finite())
}

/// Quantize one vector into the little-endian f32 blob sqlite-vec expects.
pub fn vector_blob(vector: &[f32]) -> Result<Vec<u8>, String> {
    if !is_valid_embedding(vector) {
        return Err(format!(
            "embedding must contain exactly {EMBEDDING_DIM} finite f32 values"
        ));
    }
    let mut blob = Vec::with_capacity(EMBEDDING_DIM * std::mem::size_of::<f32>());
    for value in vector {
        blob.extend_from_slice(&value.to_le_bytes());
    }
    Ok(blob)
}

/// Parse a sqlite-vec little-endian f32 blob back into 384 values; `None` for any other shape.
pub fn vector_from_blob(blob: &[u8]) -> Option<[f32; EMBEDDING_DIM]> {
    if blob.len() != EMBEDDING_DIM * std::mem::size_of::<f32>() {
        return None;
    }
    let mut vector = [0.0_f32; EMBEDDING_DIM];
    for (slot, bytes) in vector.iter_mut().zip(blob.chunks_exact(4)) {
        *slot = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    }
    Some(vector)
}

/// Cosine similarity of two 384-d vectors in `[-1, 1]`, accumulated in f64. Zero when either
/// vector has zero magnitude (the angle is undefined) or a value is non-finite.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != EMBEDDING_DIM || b.len() != EMBEDDING_DIM {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (x, y) in a.iter().zip(b) {
        let x = f64::from(*x);
        let y = f64::from(*y);
        if !x.is_finite() || !y.is_finite() {
            return 0.0;
        }
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    (dot / (norm_a * norm_b).sqrt()).clamp(-1.0, 1.0)
}

// ---- Homogeneous Daemon-Owned Embedder Gate (`WP-U1`) --------------------------------------

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Project a raw embedding slice (`len >= 384`) to a unit-length 384-d vector (Matryoshka prefix
/// slice + L2 normalization). Returns `None` if fewer than 384 dimensions, non-finite, or zero-norm.
pub fn project_to_unit_384(raw: &[f32]) -> Option<[f32; EMBEDDING_DIM]> {
    if raw.len() < EMBEDDING_DIM {
        return None;
    }
    let mut sum_sq = 0.0_f64;
    for &v in &raw[..EMBEDDING_DIM] {
        let f = f64::from(v);
        if !f.is_finite() {
            return None;
        }
        sum_sq += f * f;
    }
    if sum_sq <= 1e-18 {
        return None;
    }
    let norm = sum_sq.sqrt();
    let mut out = [0.0_f32; EMBEDDING_DIM];
    for (dst, &src) in out.iter_mut().zip(&raw[..EMBEDDING_DIM]) {
        *dst = (f64::from(src) / norm) as f32;
    }
    Some(out)
}

/// True when `host` resolves strictly to loopback (`localhost`, `127.0.0.0/8`, `::1`).
pub fn is_loopback_host(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if trimmed == "localhost" || trimmed == "::1" || trimmed == "127.0.0.1" {
        return true;
    }
    if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
        return ip.is_loopback();
    }
    false
}

/// Pluggable semantic query/document embedder hosted inside `stet-vaultd`.
pub trait QueryEmbedder: Send + Sync {
    /// Canonical model identifier stored in `vault_meta.active_embedding_space` and `v8_embedding_meta`.
    fn model(&self) -> &str;
    /// True when calls cross a non-loopback network boundary (subject to `allow_remote_query_embed`).
    fn is_remote(&self) -> bool;
    /// Embed one or more non-empty texts interactively under the tight query timeout.
    fn embed_texts(&self, texts: &[String]) -> Result<Vec<[f32; EMBEDDING_DIM]>, String>;
    /// Embed one or more non-empty texts for background batch backfill (always uses the batch
    /// timeout `>= 30s`, even when `texts.len() == 1`, and retries transient I/O errors).
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<[f32; EMBEDDING_DIM]>, String> {
        self.embed_texts(texts)
    }
}

fn env_embedding_enabled() -> bool {
    std::env::var("STET_EMBEDDING_ENABLED")
        .ok()
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"))
        .unwrap_or(true)
}

fn env_embedding_timeout_ms() -> Option<u64> {
    std::env::var("STET_EMBEDDING_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&ms| ms > 0)
}

/// Runtime configuration for the daemon-owned semantic embedder (`WP-U1`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbedderConfig {
    /// HTTP endpoint (`http://127.0.0.1:11434/api/embed` or OpenAI-compatible `/v1/embeddings`).
    #[serde(default)]
    pub endpoint: String,
    /// Optional Bearer API key.
    #[serde(default)]
    pub api_key: Option<String>,
    /// Model identifier (defaults to `text-embedding-3-small` when omitted).
    #[serde(default)]
    pub model: Option<String>,
    /// Query-time timeout in milliseconds (default `1500`).
    #[serde(default)]
    pub query_timeout_ms: Option<u64>,
    /// Explicit opt-in required before sending user query strings to a non-loopback endpoint.
    #[serde(default)]
    pub allow_remote_query_embed: bool,
    /// Master enable flag (default `true` when `endpoint` is non-empty).
    #[serde(default)]
    pub enabled: Option<bool>,
}

impl EmbedderConfig {
    /// Read daemon embedder configuration from process environment variables.
    pub fn from_env() -> Option<Self> {
        let endpoint = std::env::var("STET_EMBEDDING_URL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())?;
        if !env_embedding_enabled() {
            return None;
        }
        let api_key = std::env::var("STET_EMBEDDING_API_KEY")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let model = std::env::var("STET_EMBEDDING_MODEL")
            .ok()
            .map(|s| normalize_embedding_model_id(&s))
            .filter(|s| !s.is_empty());
        let query_timeout_ms = env_embedding_timeout_ms();
        let allow_remote_query_embed = std::env::var("STET_ALLOW_REMOTE_QUERY_EMBED")
            .ok()
            .is_some_and(|v| {
                matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
            });
        Some(Self {
            endpoint,
            api_key,
            model,
            query_timeout_ms,
            allow_remote_query_embed,
            enabled: Some(true),
        })
    }

    /// Resolve embedder configuration from persisted `vault_meta['model_routing'].embed`
    /// (falling back to process environment variables when unset). Strips provider prefixes such
    /// as `ollama/` when speaking directly to local Ollama `/api/embed`.
    pub fn from_model_routing(cfg: &super::routing::ModelRoutingConfig) -> Option<Self> {
        let eff = super::routing::resolve_effective_routing(cfg).embed;
        if !eff.enabled {
            return None;
        }
        let has_explicit_vault_slot = cfg.embed.route.is_some()
            || cfg.embed.endpoint.is_some()
            || cfg.embed.enabled.is_some();
        if !has_explicit_vault_slot && !env_embedding_enabled() {
            return None;
        }
        let endpoint = eff.endpoint?;
        let model = eff
            .route
            .map(|raw| normalize_embedding_model_id(&raw))
            .filter(|s| !s.is_empty());
        let api_key = eff
            .api_key_env
            .as_deref()
            .and_then(|name| std::env::var(name).ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("STET_EMBEDDING_API_KEY")
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            });
        let query_timeout_ms = env_embedding_timeout_ms();
        let allow_remote_query_embed = !eff.is_remote
            || std::env::var("STET_ALLOW_REMOTE_QUERY_EMBED")
                .ok()
                .is_some_and(|v| {
                    matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
                });
        Some(Self {
            endpoint,
            api_key,
            model,
            query_timeout_ms,
            allow_remote_query_embed,
            enabled: Some(true),
        })
    }
}

/// Dependency-free HTTP/1.1 embedder client supporting local Ollama (`/api/embed`) and
/// OpenAI-compatible (`/v1/embeddings`) servers.
pub struct HttpQueryEmbedder {
    scheme: String,
    host: String,
    port: u16,
    path: String,
    api_key: Option<String>,
    model: String,
    timeout: Duration,
    remote: bool,
}

impl HttpQueryEmbedder {
    pub fn from_config(cfg: &EmbedderConfig) -> Result<Self, String> {
        if super::routing::contains_header_control_chars(&cfg.endpoint) {
            return Err("embedding endpoint URL must not contain CR, LF, or NUL bytes".into());
        }
        if cfg
            .api_key
            .as_deref()
            .is_some_and(super::routing::contains_header_control_chars)
        {
            return Err("embedding API key must not contain CR, LF, or NUL bytes".into());
        }
        let raw = cfg.endpoint.trim();
        if let Some(rest) = raw.strip_prefix("unix://") {
            let (sock_path, req_path) = match rest.split_once('#') {
                Some((s, p)) if !p.trim().is_empty() => (s.trim(), p.trim()),
                _ => (rest.trim(), "/v1/embeddings"),
            };
            if sock_path.is_empty() {
                return Err("unix:// embedding socket path must not be empty".into());
            }
            if super::routing::contains_header_control_chars(sock_path)
                || super::routing::contains_header_control_chars(req_path)
            {
                return Err(
                    "unix:// embedding socket/path must not contain CR, LF, or NUL bytes".into(),
                );
            }
            let model = cfg
                .model
                .as_deref()
                .map(normalize_embedding_model_id)
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| DEFAULT_SEMANTIC_EMBEDDING_MODEL.to_owned());
            let timeout = Duration::from_millis(
                cfg.query_timeout_ms
                    .unwrap_or(DEFAULT_QUERY_EMBED_TIMEOUT_MS)
                    .clamp(50, 30_000),
            );
            return Ok(Self {
                scheme: "unix".to_owned(),
                host: sock_path.to_owned(),
                port: 0,
                path: req_path.to_owned(),
                api_key: cfg.api_key.clone(),
                model,
                timeout,
                remote: false,
            });
        }
        let (scheme, rest) = if let Some(r) = raw.strip_prefix("http://") {
            ("http", r)
        } else if let Some(r) = raw.strip_prefix("https://") {
            ("https", r)
        } else {
            return Err(format!("unsupported embedding URL scheme in `{raw}`"));
        };
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/v1/embeddings"),
        };
        if authority.trim().is_empty() {
            return Err("embedding URL host must not be empty".into());
        }
        let (host, port) = parse_host_port(authority, if scheme == "https" { 443 } else { 80 })?;
        if host.trim().is_empty() {
            return Err("embedding URL host must not be empty".into());
        }
        if super::routing::contains_header_control_chars(&host)
            || super::routing::contains_header_control_chars(path)
        {
            return Err(
                "embedding endpoint host/path must not contain CR, LF, or NUL bytes".into(),
            );
        }
        let remote = scheme == "https" || !is_loopback_host(&host);
        let model = cfg
            .model
            .as_deref()
            .map(normalize_embedding_model_id)
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| DEFAULT_SEMANTIC_EMBEDDING_MODEL.to_owned());
        let timeout = Duration::from_millis(
            cfg.query_timeout_ms
                .unwrap_or(DEFAULT_QUERY_EMBED_TIMEOUT_MS)
                .clamp(50, 30_000),
        );
        Ok(Self {
            scheme: scheme.to_owned(),
            host,
            port,
            path: path.to_owned(),
            api_key: cfg.api_key.clone(),
            model,
            timeout,
            remote,
        })
    }

    fn is_ollama_path(&self) -> bool {
        let p = self.path.trim_end_matches('/').to_ascii_lowercase();
        p.ends_with("/api/embed") || p.ends_with("/api/embeddings")
    }

    /// Interactive query timeout configured on this embedder.
    pub fn query_timeout(&self) -> Duration {
        self.timeout
    }

    /// Background batch/backfill timeout (always `>= 30s`, even for 1-item batches).
    pub fn batch_timeout(&self) -> Duration {
        self.timeout
            .max(Duration::from_millis(MIN_BATCH_EMBED_TIMEOUT_MS))
    }

    fn post_once(
        &self,
        texts: &[String],
        send_dimensions: bool,
        io_timeout: Duration,
    ) -> Result<(u16, String), PostError> {
        let body_json = if self.is_ollama_path() {
            json!({ "model": self.model, "input": texts })
        } else if send_dimensions {
            json!({ "model": self.model, "input": texts, "dimensions": EMBEDDING_DIM })
        } else {
            json!({ "model": self.model, "input": texts })
        };
        let payload =
            serde_json::to_vec(&body_json).map_err(|e| PostError::fatal(e.to_string()))?;

        if self.scheme == "unix" {
            let mut stream = UnixStream::connect(&self.host).map_err(|e| {
                PostError::from_io(format!("connect unix `{}` failed", self.host), e)
            })?;
            let _ = stream.set_read_timeout(Some(io_timeout));
            let _ = stream.set_write_timeout(Some(io_timeout));
            let mut req = format!(
                "POST {} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                self.path,
                payload.len()
            );
            if let Some(key) = &self.api_key {
                req.push_str(&format!("Authorization: Bearer {key}\r\n"));
            }
            req.push_str("\r\n");
            stream
                .write_all(req.as_bytes())
                .and_then(|_| stream.write_all(&payload))
                .and_then(|_| stream.flush())
                .map_err(|e| PostError::from_io("write unix embedding HTTP request failed", e))?;
            let raw_resp = read_http_response_bounded(&mut stream)
                .map_err(|e| PostError::from_io("read unix embedding HTTP response failed", e))?;
            return decode_http_response(&raw_resp).map_err(PostError::fatal);
        }

        if self.scheme == "https" {
            let host_part = if self.host.contains(':') && !self.host.starts_with('[') {
                format!("[{}]", self.host)
            } else {
                self.host.clone()
            };
            let url = if self.port == 443 {
                format!("https://{host_part}{}", self.path)
            } else {
                format!("https://{host_part}:{}{}", self.port, self.path)
            };
            return super::routing::post_https_via_curl_stdin(
                &url,
                self.api_key.as_deref(),
                &payload,
                io_timeout,
            )
            .map_err(|msg| {
                let lower = msg.to_ascii_lowercase();
                let transient = lower.contains("timed out")
                    || lower.contains("timeout")
                    || lower.contains("reset")
                    || lower.contains("broken pipe")
                    || lower.contains("empty reply");
                PostError {
                    message: msg,
                    transient,
                }
            });
        }

        if self.scheme != "http" {
            return Err(PostError::fatal(format!(
                "unsupported embedding endpoint scheme `{}`",
                self.scheme
            )));
        }
        let host_header = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let addr_str = format!("{host_header}:{}", self.port);
        let addrs: Vec<SocketAddr> = addr_str
            .to_socket_addrs()
            .map_err(|e| PostError::from_io(format!("resolve `{addr_str}` failed"), e))?
            .collect();
        let addr = addrs.first().copied().ok_or_else(|| {
            PostError::fatal(format!("no socket address resolved for `{addr_str}`"))
        })?;

        let mut stream = TcpStream::connect_timeout(&addr, io_timeout)
            .map_err(|e| PostError::from_io(format!("connect `{addr}` failed"), e))?;
        let _ = stream.set_read_timeout(Some(io_timeout));
        let _ = stream.set_write_timeout(Some(io_timeout));

        let mut req = format!(
            "POST {} HTTP/1.1\r\nHost: {host_header}:{}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
            self.path,
            self.port,
            payload.len()
        );
        if let Some(key) = &self.api_key {
            req.push_str(&format!("Authorization: Bearer {key}\r\n"));
        }
        req.push_str("\r\n");

        stream
            .write_all(req.as_bytes())
            .and_then(|_| stream.write_all(&payload))
            .and_then(|_| stream.flush())
            .map_err(|e| PostError::from_io("write embedding HTTP request failed", e))?;

        let raw_resp = read_http_response_bounded(&mut stream)
            .map_err(|e| PostError::from_io("read embedding HTTP response failed", e))?;
        decode_http_response(&raw_resp).map_err(PostError::fatal)
    }

    fn post_with_fallback(
        &self,
        texts: &[String],
        io_timeout: Duration,
    ) -> Result<(u16, String), PostError> {
        let (mut status, mut body) = self.post_once(texts, true, io_timeout)?;
        if !self.is_ollama_path() && (status == 400 || status == 422) {
            (status, body) = self.post_once(texts, false, io_timeout)?;
        }
        Ok((status, body))
    }

    fn embed_with_mode(
        &self,
        texts: &[String],
        is_batch: bool,
    ) -> Result<Vec<[f32; EMBEDDING_DIM]>, String> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let io_timeout = if is_batch {
            self.batch_timeout()
        } else {
            self.query_timeout()
        };
        let retry_delays: &[u64] = if is_batch {
            &BATCH_RETRY_BACKOFFS_MS
        } else {
            &[]
        };
        let mut last_err = String::new();
        for attempt in 0..=retry_delays.len() {
            match self.post_with_fallback(texts, io_timeout) {
                Ok((status, body)) => {
                    if !(200..300).contains(&status) {
                        return Err(format!("embedding HTTP status {status}"));
                    }
                    return parse_embeddings_json(&body, texts.len());
                }
                Err(err) => {
                    last_err = err.message;
                    if err.transient {
                        if let Some(&backoff_ms) = retry_delays.get(attempt) {
                            std::thread::sleep(Duration::from_millis(backoff_ms));
                            continue;
                        }
                    }
                    return Err(last_err);
                }
            }
        }
        Err(last_err)
    }
}

struct PostError {
    message: String,
    transient: bool,
}

impl PostError {
    fn fatal(message: String) -> Self {
        Self {
            message,
            transient: false,
        }
    }

    fn from_io(context: impl Into<String>, err: std::io::Error) -> Self {
        let transient = matches!(
            err.kind(),
            ErrorKind::WouldBlock
                | ErrorKind::TimedOut
                | ErrorKind::ConnectionReset
                | ErrorKind::BrokenPipe
                | ErrorKind::UnexpectedEof
        );
        Self {
            message: format!("{}: {err}", context.into()),
            transient,
        }
    }
}

fn chunked_body_complete(mut slice: &[u8]) -> bool {
    loop {
        let Some(crlf) = slice.windows(2).position(|w| w == b"\r\n") else {
            return false;
        };
        let Ok(size_line) = std::str::from_utf8(&slice[..crlf]) else {
            return false;
        };
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(len) = usize::from_str_radix(size_hex, 16) else {
            return false;
        };
        slice = &slice[crlf + 2..];
        if len == 0 {
            return slice.starts_with(b"\r\n") || slice.windows(4).any(|w| w == b"\r\n\r\n");
        }
        let Some(needed) = len.checked_add(2) else {
            return false;
        };
        if slice.len() < needed {
            return false;
        }
        slice = &slice[needed..];
    }
}

/// Read an HTTP/1.1 response up to [`MAX_HTTP_RESPONSE_BYTES`], stopping immediately once a
/// declared `Content-Length` or `Transfer-Encoding: chunked` body is complete so a keep-alive
/// server cannot stall until the socket read timeout expires.
fn read_http_response_bounded<R: Read>(reader: &mut R) -> Result<Vec<u8>, std::io::Error> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let mut header_end: Option<usize> = None;
    let mut expected_total_len: Option<usize> = None;
    let mut is_chunked = false;

    loop {
        let n = match reader.read(&mut tmp) {
            Ok(n) => n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if n == 0 {
            if buf.is_empty() {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "connection closed before HTTP response headers arrived",
                ));
            }
            let Some(split) = header_end else {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "connection closed before HTTP response headers completed",
                ));
            };
            if is_chunked && !chunked_body_complete(&buf[split + 4..]) {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "truncated chunked HTTP response body",
                ));
            }
            if let Some(total) = expected_total_len {
                if buf.len() < total {
                    return Err(std::io::Error::new(
                        ErrorKind::UnexpectedEof,
                        format!(
                            "truncated HTTP response body: expected {total} bytes, got {}",
                            buf.len()
                        ),
                    ));
                }
            }
            break;
        }
        if buf.len().saturating_add(n) > MAX_HTTP_RESPONSE_BYTES {
            return Err(std::io::Error::new(
                ErrorKind::InvalidData,
                format!("HTTP response exceeded {MAX_HTTP_RESPONSE_BYTES} byte limit"),
            ));
        }
        buf.extend_from_slice(&tmp[..n]);

        if header_end.is_none() {
            if let Some(split) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(split);
                if let Ok(header_text) = std::str::from_utf8(&buf[..split]) {
                    for line in header_text.lines().skip(1) {
                        let lower = line.to_ascii_lowercase();
                        if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
                            is_chunked = true;
                        } else if let Some(rest) = lower.strip_prefix("content-length:") {
                            if let Ok(cl) = rest.trim().parse::<usize>() {
                                let total = split.saturating_add(4).saturating_add(cl);
                                if total > MAX_HTTP_RESPONSE_BYTES {
                                    return Err(std::io::Error::new(
                                        ErrorKind::InvalidData,
                                        format!(
                                            "HTTP Content-Length {cl} exceeds {MAX_HTTP_RESPONSE_BYTES} byte limit"
                                        ),
                                    ));
                                }
                                expected_total_len = Some(total);
                            }
                        }
                    }
                }
            }
        }

        if let Some(split) = header_end {
            if is_chunked {
                if chunked_body_complete(&buf[split + 4..]) {
                    break;
                }
            } else if let Some(total) = expected_total_len {
                if buf.len() >= total {
                    buf.truncate(total);
                    break;
                }
            }
        }
    }
    Ok(buf)
}

impl QueryEmbedder for HttpQueryEmbedder {
    fn model(&self) -> &str {
        &self.model
    }

    fn is_remote(&self) -> bool {
        self.remote
    }

    fn embed_texts(&self, texts: &[String]) -> Result<Vec<[f32; EMBEDDING_DIM]>, String> {
        self.embed_with_mode(texts, false)
    }

    fn embed_batch(&self, texts: &[String]) -> Result<Vec<[f32; EMBEDDING_DIM]>, String> {
        self.embed_with_mode(texts, true)
    }
}

pub(crate) fn parse_host_port(authority: &str, default_port: u16) -> Result<(String, u16), String> {
    let auth = authority.trim();
    if let Some(rest) = auth.strip_prefix('[') {
        let end = rest
            .find(']')
            .ok_or_else(|| format!("malformed IPv6 host in `{authority}`"))?;
        let host = rest[..end].to_owned();
        let after = &rest[end + 1..];
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse::<u16>()
                .map_err(|_| format!("invalid port in `{authority}`"))?
        } else {
            default_port
        };
        return Ok((host, port));
    }
    if let Some((h, p)) = auth.rsplit_once(':') {
        if !h.contains(':') {
            let port = p
                .parse::<u16>()
                .map_err(|_| format!("invalid port in `{authority}`"))?;
            return Ok((h.to_owned(), port));
        }
    }
    Ok((auth.to_owned(), default_port))
}

pub(crate) fn decode_http_response(raw: &[u8]) -> Result<(u16, String), String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response headers".to_owned())?;
    let header_text = std::str::from_utf8(&raw[..split]).map_err(|e| e.to_string())?;
    let body_bytes = &raw[split + 4..];
    let first_line = header_text
        .lines()
        .next()
        .ok_or_else(|| "empty HTTP status line".to_owned())?;
    let status = first_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("invalid HTTP status line `{first_line}`"))?;
    let chunked = header_text.lines().any(|line| {
        line.to_ascii_lowercase().starts_with("transfer-encoding:")
            && line.to_ascii_lowercase().contains("chunked")
    });
    let decoded = if chunked {
        decode_chunked_body(body_bytes)?
    } else {
        body_bytes.to_vec()
    };
    let text = String::from_utf8(decoded).map_err(|e| e.to_string())?;
    Ok((status, text))
}

fn decode_chunked_body(mut slice: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let crlf = slice
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "malformed chunked encoding".to_owned())?;
        let size_hex = std::str::from_utf8(&slice[..crlf])
            .map_err(|e| e.to_string())?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let len = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid chunk size `{size_hex}`"))?;
        slice = &slice[crlf + 2..];
        if len == 0 {
            break;
        }
        let needed = len
            .checked_add(2)
            .ok_or_else(|| format!("chunk size overflow `{size_hex}`"))?;
        if slice.len() < needed {
            return Err("truncated HTTP chunk payload".into());
        }
        out.extend_from_slice(&slice[..len]);
        slice = &slice[needed..];
    }
    Ok(out)
}

fn parse_embeddings_json(
    body: &str,
    expected_count: usize,
) -> Result<Vec<[f32; EMBEDDING_DIM]>, String> {
    let val: Value =
        serde_json::from_str(body).map_err(|e| format!("invalid embedding JSON: {e}"))?;
    let raw_vectors: Vec<&Vec<Value>> =
        if let Some(arr) = val.get("embeddings").and_then(Value::as_array) {
            arr.iter()
                .map(|item| {
                    item.as_array()
                        .ok_or_else(|| "non-array item in embeddings".to_owned())
                })
                .collect::<Result<Vec<_>, _>>()?
        } else if let Some(single) = val.get("embedding").and_then(Value::as_array) {
            vec![single]
        } else if let Some(data) = val.get("data").and_then(Value::as_array) {
            let mut indexed: Vec<(usize, &Vec<Value>)> = Vec::with_capacity(data.len());
            for (i, item) in data.iter().enumerate() {
                let idx = item
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(i);
                let vec_arr = item
                    .get("embedding")
                    .and_then(Value::as_array)
                    .ok_or_else(|| "missing `embedding` array in data item".to_owned())?;
                indexed.push((idx, vec_arr));
            }
            indexed.sort_by_key(|(idx, _)| *idx);
            indexed.into_iter().map(|(_, v)| v).collect()
        } else {
            return Err("embedding response missing `embeddings`, `embedding`, or `data`".into());
        };

    if raw_vectors.len() != expected_count {
        return Err(format!(
            "embedding count mismatch: expected {expected_count}, got {}",
            raw_vectors.len()
        ));
    }
    let mut out = Vec::with_capacity(expected_count);
    for raw_vec in raw_vectors {
        let floats: Vec<f32> = raw_vec
            .iter()
            .map(|v| {
                v.as_f64()
                    .map(|f| f as f32)
                    .ok_or_else(|| "non-numeric embedding component".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        let projected = project_to_unit_384(&floats)
            .ok_or_else(|| "embedding failed 384-d Matryoshka unit projection".to_owned())?;
        out.push(projected);
    }
    Ok(out)
}

/// `(model, vectors)` pair returned by [`EmbedderGate::embed_non_vault_only_batch`].
pub type EmbeddedBatch = (String, Vec<[f32; EMBEDDING_DIM]>);
struct EmbedderGateState {
    provider: Option<Arc<dyn QueryEmbedder>>,
    allow_remote_query_embed: bool,
    cache: VecDeque<(String, [f32; EMBEDDING_DIM])>,
    generation: u64,
}

/// Thread-safe, fail-closed daemon embedding gate (`WP-U1`).
pub struct EmbedderGate {
    state: Mutex<EmbedderGateState>,
}

impl Default for EmbedderGate {
    fn default() -> Self {
        Self::new()
    }
}

impl EmbedderGate {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(EmbedderGateState {
                provider: None,
                allow_remote_query_embed: false,
                cache: VecDeque::new(),
                generation: 0,
            }),
        }
    }

    /// Initialize from process environment (`STET_EMBEDDING_URL`, etc.), ignoring invalid configs.
    pub fn from_env() -> Self {
        let gate = Self::new();
        if let Some(cfg) = EmbedderConfig::from_env() {
            let _ = gate.configure(&cfg);
        }
        gate
    }

    /// Initialize from persisted `vault_meta['model_routing'].embed`, falling back to process env.
    pub fn from_routing_or_env(routing: &super::routing::ModelRoutingConfig) -> Self {
        let gate = Self::new();
        gate.sync_from_routing(routing);
        gate
    }

    /// Live-sync the active embedder provider from `vault_meta['model_routing'].embed` (or disable
    /// if cleared/disabled), preserving zero-restart updates on `set_model_routing`.
    pub fn sync_from_routing(&self, routing: &super::routing::ModelRoutingConfig) {
        if let Some(cfg) = EmbedderConfig::from_model_routing(routing) {
            let _ = self.configure(&cfg);
        } else if routing.embed.enabled == Some(false) {
            let _ = self.configure(&EmbedderConfig {
                enabled: Some(false),
                ..EmbedderConfig::default()
            });
        } else if let Some(env_cfg) = EmbedderConfig::from_env() {
            let _ = self.configure(&env_cfg);
        } else {
            let _ = self.configure(&EmbedderConfig {
                enabled: Some(false),
                ..EmbedderConfig::default()
            });
        }
    }

    /// Configure or disable the HTTP embedder at runtime.
    ///
    /// Validates `cfg` before mutating internal state so an invalid config never clears the cache,
    /// bumps generation, or mutates `allow_remote_query_embed`.
    pub fn configure(&self, cfg: &EmbedderConfig) -> Result<Option<String>, String> {
        let next_provider: Option<(Arc<dyn QueryEmbedder>, String)> =
            if cfg.enabled == Some(false) || cfg.endpoint.trim().is_empty() {
                None
            } else {
                let http = HttpQueryEmbedder::from_config(cfg)?;
                let model = http.model().to_owned();
                Some((Arc::new(http), model))
            };
        let mut guard = self.state.lock().map_err(|_| "embedder gate poisoned")?;
        guard.generation = guard.generation.wrapping_add(1);
        guard.cache.clear();
        guard.allow_remote_query_embed = cfg.allow_remote_query_embed;
        match next_provider {
            Some((provider, model)) => {
                guard.provider = Some(provider);
                Ok(Some(model))
            }
            None => {
                guard.provider = None;
                Ok(None)
            }
        }
    }

    /// Inject a custom or mock [`QueryEmbedder`] (for deterministic headless tests or local ONNX).
    pub fn set_provider(
        &self,
        provider: Option<Arc<dyn QueryEmbedder>>,
        allow_remote_query_embed: bool,
    ) {
        if let Ok(mut guard) = self.state.lock() {
            guard.generation = guard.generation.wrapping_add(1);
            guard.cache.clear();
            guard.provider = provider;
            guard.allow_remote_query_embed = allow_remote_query_embed;
        }
    }

    /// Currently configured semantic model identifier, if active.
    pub fn active_model(&self) -> Option<String> {
        let guard = self.state.lock().ok()?;
        guard.provider.as_ref().map(|p| p.model().to_owned())
    }

    /// Embed a single search query under the fail-closed privacy gate (`SPEC.md` §5.1).
    ///
    /// Returns `None` when no provider is configured, when the provider is remote and
    /// `allow_remote_query_embed` is `false`, or when the provider times out / errors.
    pub fn embed_query(&self, query: &str) -> Option<(String, [f32; EMBEDDING_DIM])> {
        let normalized = query.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalized.is_empty() {
            return None;
        }
        let (provider, cache_key, expected_gen) = {
            let mut guard = self.state.lock().ok()?;
            let provider = guard.provider.as_ref()?.clone();
            if provider.is_remote() && !guard.allow_remote_query_embed {
                return None;
            }
            let key = format!("{}\0{normalized}", provider.model());
            if let Some(pos) = guard.cache.iter().position(|(k, _)| k == &key) {
                let (_, vec) = guard.cache.remove(pos)?;
                guard.cache.push_back((key, vec));
                return Some((provider.model().to_owned(), vec));
            }
            (provider, key, guard.generation)
        };

        let vecs = provider.embed_texts(&[normalized]).ok()?;
        let vec = *vecs.first()?;
        if is_zero_vector(&vec) {
            return None;
        }
        if let Ok(mut guard) = self.state.lock() {
            if guard.generation == expected_gen {
                if let Some(pos) = guard.cache.iter().position(|(k, _)| k == &cache_key) {
                    guard.cache.remove(pos);
                }
                if guard.cache.len() >= MAX_QUERY_EMBED_CACHE {
                    guard.cache.pop_front();
                }
                guard.cache.push_back((cache_key, vec));
            }
        }
        Some((provider.model().to_owned(), vec))
    }

    /// Embed a batch of non-`vault_only` texts for background `nodes_semantic_vec` backfill.
    ///
    /// Callers MUST filter `effective_visibility <> 'vault_only'` before passing texts here.
    pub fn embed_non_vault_only_batch(
        &self,
        texts: &[String],
    ) -> Result<Option<EmbeddedBatch>, String> {
        let provider = {
            let guard = self.state.lock().map_err(|_| "embedder gate poisoned")?;
            match &guard.provider {
                Some(p) => p.clone(),
                None => return Ok(None),
            }
        };
        if texts.is_empty() {
            return Ok(Some((provider.model().to_owned(), Vec::new())));
        }
        let vectors = provider.embed_batch(texts)?;
        Ok(Some((provider.model().to_owned(), vectors)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_embedding_is_deterministic_normalized_and_unique_per_text() {
        let a = hash_embedding_384("Stet graph core");
        let b = hash_embedding_384("stet graph core");
        let c = hash_embedding_384("unrelated words");
        assert_eq!(a, b);
        assert_ne!(a, c);
        let norm: f32 = a.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4, "norm={norm}");
        assert!(is_valid_embedding(&a));
        assert_eq!(vector_blob(&a).unwrap().len(), 384 * 4);
    }

    #[test]
    fn empty_text_is_zero_and_invalid_lengths_fail() {
        assert_eq!(hash_embedding_384("!!!"), [0.0; EMBEDDING_DIM]);
        assert!(!is_valid_embedding(&[0.0; 3]));
        assert!(vector_blob(&[0.0; 3]).is_err());
    }

    #[test]
    fn blobs_round_trip_and_cosine_is_one_only_for_parallel_vectors() {
        let a = hash_embedding_384("alpha visible content");
        let b = hash_embedding_384("unrelated filler text");
        let blob = vector_blob(&a).unwrap();
        assert_eq!(vector_from_blob(&blob), Some(a));
        assert_eq!(vector_from_blob(&blob[..8]), None);
        assert!((cosine_similarity(&a, &a) - 1.0).abs() < 1e-6);
        // A one-token query against a three-token document: the shared unigram carries the whole
        // dot product, so the cosine is 1/sqrt(3 + 2*0.25) — independent of FEATURE_BUCKETS.
        let q = hash_embedding_384("alpha");
        let expected = 1.0 / (3.0_f64 + 2.0 * 0.25).sqrt();
        assert!(
            (cosine_similarity(&q, &a) - expected).abs() < 1e-3,
            "{}",
            cosine_similarity(&q, &a)
        );
        assert_eq!(
            cosine_similarity(&q, &b),
            0.0,
            "unrelated text shares no feature"
        );
        assert_eq!(cosine_similarity(&q, &[0.0; EMBEDDING_DIM]), 0.0);
        assert!(is_zero_vector(&hash_embedding_384("!!!")));
    }

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn from_model_routing_honors_env_timeout_and_disable_without_shadowing_vault_slot() {
        let _guard = ENV_LOCK.lock().unwrap();
        let saved: Vec<(&str, Option<String>)> = [
            "STET_EMBEDDING_URL",
            "STET_EMBEDDING_MODEL",
            "STET_EMBEDDING_ENABLED",
            "STET_EMBEDDING_TIMEOUT_MS",
        ]
        .iter()
        .map(|k| (*k, std::env::var(k).ok()))
        .collect();

        std::env::set_var("STET_EMBEDDING_URL", "http://127.0.0.1:11434/api/embed");
        std::env::set_var("STET_EMBEDDING_MODEL", "ollama/nomic-embed-text");
        std::env::set_var("STET_EMBEDDING_TIMEOUT_MS", "4200");
        std::env::set_var("STET_EMBEDDING_ENABLED", "0");

        let empty_routing = super::super::routing::ModelRoutingConfig::default();
        assert!(
            EmbedderConfig::from_model_routing(&empty_routing).is_none(),
            "STET_EMBEDDING_ENABLED=0 must disable env-derived embedder when vault slot is unset"
        );
        let gate = EmbedderGate::from_routing_or_env(&empty_routing);
        assert!(gate.active_model().is_none());

        // Explicit vault slot overrides STET_EMBEDDING_ENABLED=0 and still inherits timeout env.
        let mut vault_routing = super::super::routing::ModelRoutingConfig::default();
        vault_routing.embed.endpoint = Some("http://127.0.0.1:11434/api/embed".into());
        vault_routing.embed.route = Some("ollama/bge-m3".into());
        let resolved_vault = EmbedderConfig::from_model_routing(&vault_routing)
            .expect("explicit vault embed slot remains enabled");
        assert_eq!(resolved_vault.model.as_deref(), Some("bge-m3"));
        assert_eq!(resolved_vault.query_timeout_ms, Some(4200));

        // Re-enabling env honors timeout propagation on empty vault routing too.
        std::env::set_var("STET_EMBEDDING_ENABLED", "1");
        let resolved_env = EmbedderConfig::from_model_routing(&empty_routing)
            .expect("enabled env routing resolves");
        assert_eq!(resolved_env.model.as_deref(), Some("nomic-embed-text"));
        assert_eq!(resolved_env.query_timeout_ms, Some(4200));

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }

    #[test]
    fn single_item_batch_uses_30s_timeout_retries_transient_io_and_handles_keep_alive() {
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. Unit check: 1-item batch timeout is always >= 30s even when query_timeout_ms is tiny.
        let cfg_probe = EmbedderConfig {
            endpoint: "http://127.0.0.1:11434/api/embed".into(),
            model: Some("nomic-embed-text".into()),
            query_timeout_ms: Some(120),
            ..EmbedderConfig::default()
        };
        let http_probe = HttpQueryEmbedder::from_config(&cfg_probe).unwrap();
        assert_eq!(http_probe.query_timeout(), Duration::from_millis(120));
        assert_eq!(
            http_probe.batch_timeout(),
            Duration::from_millis(MIN_BATCH_EMBED_TIMEOUT_MS)
        );

        // 2. Real loopback server:
        //    - Request 1 (interactive query): sleeps 250ms -> interactive query_timeout_ms=100 times out.
        //    - Request 2 (1-item batch attempt 1): drops connection abruptly -> transient retry triggers.
        //    - Request 3 (1-item batch attempt 2): sleeps 250ms, responds with Content-Length and
        //      holds the socket open (keep-alive linger) -> 1-item batch returns immediately with the vector!
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let req_count = Arc::new(AtomicUsize::new(0));
        let req_count_srv = Arc::clone(&req_count);
        let server = std::thread::spawn(move || {
            let mut vec = vec![0.0_f32; EMBEDDING_DIM];
            vec[0] = 1.0;
            let body = serde_json::to_string(&json!({ "embeddings": [vec] })).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                body.len(),
                body
            );
            for stream in listener.incoming().take(3) {
                let Ok(mut s) = stream else { break };
                let n = req_count_srv.fetch_add(1, Ordering::SeqCst);
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut req_buf = [0u8; 4096];
                let _ = s.read(&mut req_buf);
                match n {
                    0 => {
                        // Slow interactive query: exceed 100ms query timeout.
                        std::thread::sleep(Duration::from_millis(250));
                        let _ = s.write_all(resp.as_bytes());
                    }
                    1 => {
                        // Transient reset / premature close on attempt 1 of batch backfill.
                        // Sending a truncated header/body with immediate drop or RST; read_to_end
                        // sees broken pipe/reset or unexpected EOF. Force RST via linger(0) if
                        // unavailable, or send partial write after brief wait; write HTTP headers
                        // with Content-Length > 0 then close so client sees UnexpectedEof/Reset,
                        // OR better: set SO_LINGER? Instead, send nothing and let attempt 1 fail
                        // only if transient; actually let's test ConnectionReset cleanly on unix:
                        // wait — closing immediately without reading all unread bytes triggers RST
                        // on macOS/Linux! Ensure we leave unread body or just verify retry separately.
                        let _ = s.shutdown(std::net::Shutdown::Both);
                    }
                    _ => {
                        // 1-item batch (> 100ms query timeout) + keep-alive socket held open 3s!
                        std::thread::sleep(Duration::from_millis(250));
                        let _ = s.write_all(resp.as_bytes());
                        let _ = s.flush();
                        std::thread::sleep(Duration::from_secs(2));
                    }
                }
            }
        });

        let gate = EmbedderGate::new();
        gate.configure(&EmbedderConfig {
            endpoint: format!("http://{addr}/api/embed"),
            model: Some("test-local".into()),
            query_timeout_ms: Some(100),
            allow_remote_query_embed: false,
            enabled: Some(true),
            api_key: None,
        })
        .unwrap();

        // Request 0: interactive query times out at 100ms -> fail-closed None.
        assert!(gate.embed_query("slow interactive query").is_none());

        // Give server a moment to finish slot 0 and enter accept for slot 1.
        std::thread::sleep(Duration::from_millis(200));

        // 1-item batch backfill:
        // - Attempt 1 hits slot 1 (premature EOF / transient drop) -> retries after 150ms backoff!
        // - Attempt 2 hits slot 2 (250ms latency > 100ms query timeout, + keep-alive socket held
        //   open 2s) -> succeeds immediately upon Content-Length completion!
        let start = std::time::Instant::now();
        let batch = gate
            .embed_non_vault_only_batch(&["single node backfill text".to_owned()])
            .expect("1-item batch must retry transient drop and succeed under >=30s batch timeout")
            .expect("provider configured");
        let elapsed = start.elapsed();
        assert_eq!(batch.0, "test-local");
        assert_eq!(batch.1.len(), 1);
        assert!((batch.1[0][0] - 1.0).abs() < 1e-5);
        assert_eq!(
            req_count.load(Ordering::SeqCst),
            3,
            "server should have seen 1 timed-out interactive query + 1 dropped batch attempt + 1 retried batch attempt"
        );
        assert!(
            elapsed < Duration::from_millis(1_500),
            "Content-Length keep-alive response must finish without waiting for EOF (took {elapsed:?})"
        );
        let _ = server.join();
    }

    #[test]
    fn embedder_gate_generation_prevents_stale_cache_insertion_on_provider_switch() {
        use std::sync::mpsc;

        struct BlockingEmbedder {
            model: String,
            val: f32,
            entered: mpsc::Sender<()>,
            release: Mutex<mpsc::Receiver<()>>,
        }

        impl QueryEmbedder for BlockingEmbedder {
            fn model(&self) -> &str {
                &self.model
            }
            fn is_remote(&self) -> bool {
                false
            }
            fn embed_texts(&self, texts: &[String]) -> Result<Vec<[f32; EMBEDDING_DIM]>, String> {
                let _ = self.entered.send(());
                let _ = self.release.lock().unwrap().recv();
                let mut v = [0.0_f32; EMBEDDING_DIM];
                v[0] = self.val;
                Ok(vec![v; texts.len()])
            }
        }

        struct FastEmbedder {
            model: String,
            val: f32,
        }

        impl QueryEmbedder for FastEmbedder {
            fn model(&self) -> &str {
                &self.model
            }
            fn is_remote(&self) -> bool {
                false
            }
            fn embed_texts(&self, texts: &[String]) -> Result<Vec<[f32; EMBEDDING_DIM]>, String> {
                let mut v = [0.0_f32; EMBEDDING_DIM];
                v[0] = self.val;
                Ok(vec![v; texts.len()])
            }
        }

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let gate = Arc::new(EmbedderGate::new());
        gate.set_provider(
            Some(Arc::new(BlockingEmbedder {
                model: "shared-model".into(),
                val: 1.0,
                entered: entered_tx,
                release: Mutex::new(release_rx),
            })),
            false,
        );

        let gate_bg = Arc::clone(&gate);
        let handle = std::thread::spawn(move || gate_bg.embed_query("race query"));

        // Wait until Thread 1 has released the lock and is inside Provider A's I/O.
        entered_rx.recv().unwrap();

        // Switch provider (same model name, different vector value!) while Thread 1 is in flight.
        gate.set_provider(
            Some(Arc::new(FastEmbedder {
                model: "shared-model".into(),
                val: -1.0,
            })),
            false,
        );

        // Allow Provider A to finish and attempt cache insertion.
        release_tx.send(()).unwrap();
        let stale_res = handle.join().unwrap().unwrap();
        assert!((stale_res.1[0] - 1.0).abs() < 1e-5);

        // The next query MUST NOT receive Provider A's stale vector from cache!
        let fresh_res = gate.embed_query("race query").unwrap();
        assert!(
            (fresh_res.1[0] - (-1.0)).abs() < 1e-5,
            "stale in-flight query poisoned cache across generation bump: got {}",
            fresh_res.1[0]
        );
    }

    #[test]
    fn configure_error_leaves_provider_allow_remote_and_cache_unchanged() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingRemoteEmbedder {
            calls: Arc<AtomicUsize>,
        }
        impl QueryEmbedder for CountingRemoteEmbedder {
            fn model(&self) -> &str {
                "remote-model"
            }
            fn is_remote(&self) -> bool {
                true
            }
            fn embed_texts(&self, texts: &[String]) -> Result<Vec<[f32; EMBEDDING_DIM]>, String> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let mut v = [0.0_f32; EMBEDDING_DIM];
                v[0] = 1.0;
                Ok(vec![v; texts.len()])
            }
        }

        let calls = Arc::new(AtomicUsize::new(0));
        let gate = EmbedderGate::new();
        gate.set_provider(
            Some(Arc::new(CountingRemoteEmbedder {
                calls: Arc::clone(&calls),
            })),
            true,
        );
        // Prime cache with `allow_remote_query_embed == true`.
        assert!(gate.embed_query("cached remote query").is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Invalid `configure()` (bad URL scheme, allow_remote_query_embed = false) must fail
        // WITHOUT mutating `allow_remote_query_embed`, provider, generation, or clearing cache!
        let err = gate.configure(&EmbedderConfig {
            endpoint: "ftp://invalid-scheme.example/embed".into(),
            allow_remote_query_embed: false,
            enabled: Some(true),
            ..EmbedderConfig::default()
        });
        assert!(err.is_err());
        assert_eq!(gate.active_model().as_deref(), Some("remote-model"));

        // Cache hit still succeeds with zero new provider calls AND `allow_remote_query_embed`
        // remains `true` for a new uncached query!
        assert!(gate.embed_query("cached remote query").is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(gate.embed_query("second remote query").is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn http_reader_guards_chunk_overflow_and_retries_mid_header_and_truncated_chunked_eof() {
        use std::io::Cursor;
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. Overflow chunk size (`ffffffffffffffff\r\n`) must NOT panic in either helper.
        assert!(!chunked_body_complete(b"ffffffffffffffff\r\nhello\r\n"));
        assert!(decode_chunked_body(b"ffffffffffffffff\r\nhello\r\n").is_err());

        // 2. Mid-header EOF and truncated chunked body both return `ErrorKind::UnexpectedEof`.
        let mut partial_hdr = Cursor::new(b"HTTP/1.1 200 OK\r\nContent-Type: app".as_slice());
        let hdr_err = read_http_response_bounded(&mut partial_hdr).unwrap_err();
        assert_eq!(hdr_err.kind(), ErrorKind::UnexpectedEof);

        let mut trunc_chunk = Cursor::new(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\nabcd".as_slice(),
        );
        let chunk_err = read_http_response_bounded(&mut trunc_chunk).unwrap_err();
        assert_eq!(chunk_err.kind(), ErrorKind::UnexpectedEof);

        // 3. End-to-end batch retry: attempt 1 disconnects mid-header, attempt 2 sends truncated
        //    chunked body and closes, attempt 3 sends complete chunked JSON -> succeeds!
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_srv = Arc::clone(&attempts);
        let server = std::thread::spawn(move || {
            let mut vec = vec![0.0_f32; EMBEDDING_DIM];
            vec[2] = 1.0;
            let body = serde_json::to_string(&json!({ "embeddings": [vec] })).unwrap();
            let chunked_ok = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                body.len(),
                body
            );
            for stream in listener.incoming().take(3) {
                let Ok(mut s) = stream else { break };
                let n = attempts_srv.fetch_add(1, Ordering::SeqCst);
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut req_buf = [0u8; 4096];
                let _ = s.read(&mut req_buf);
                match n {
                    0 => {
                        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Ty");
                    }
                    1 => {
                        let _ = s.write_all(
                            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n20\r\npartial",
                        );
                    }
                    _ => {
                        let _ = s.write_all(chunked_ok.as_bytes());
                    }
                }
                let _ = s.flush();
            }
        });

        let gate = EmbedderGate::new();
        gate.configure(&EmbedderConfig {
            endpoint: format!("http://{addr}/api/embed"),
            model: Some("chunk-retry-model".into()),
            query_timeout_ms: Some(500),
            allow_remote_query_embed: false,
            enabled: Some(true),
            api_key: None,
        })
        .unwrap();

        let (model, vecs) = gate
            .embed_non_vault_only_batch(&["chunk retry payload".to_owned()])
            .expect("3rd attempt must succeed after mid-header + truncated chunked EOF retries")
            .expect("provider configured");
        assert_eq!(model, "chunk-retry-model");
        assert_eq!(vecs.len(), 1);
        assert!((vecs[0][2] - 1.0).abs() < 1e-5);
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        let _ = server.join();
    }
}
