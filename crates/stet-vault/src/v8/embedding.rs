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
use std::io::{Read, Write};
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
    /// Embed one or more non-empty texts into unit-normalized 384-d vectors.
    fn embed_texts(&self, texts: &[String]) -> Result<Vec<[f32; EMBEDDING_DIM]>, String>;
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
        let enabled = std::env::var("STET_EMBEDDING_ENABLED")
            .ok()
            .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"))
            .unwrap_or(true);
        if !enabled {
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
        let query_timeout_ms = std::env::var("STET_EMBEDDING_TIMEOUT_MS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|&ms| ms > 0);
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
            query_timeout_ms: None,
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

    fn post_once(&self, texts: &[String], send_dimensions: bool) -> Result<(u16, String), String> {
        let body_json = if self.is_ollama_path() {
            json!({ "model": self.model, "input": texts })
        } else if send_dimensions {
            json!({ "model": self.model, "input": texts, "dimensions": EMBEDDING_DIM })
        } else {
            json!({ "model": self.model, "input": texts })
        };
        let payload = serde_json::to_vec(&body_json).map_err(|e| e.to_string())?;
        // Single-query interactive search stays tightly bounded by `self.timeout` (default 1500ms);
        // multi-node batch backfill gets at least 30s so local Ollama/Metal batches never time out.
        let io_timeout = if texts.len() > 1 {
            self.timeout.max(Duration::from_secs(30))
        } else {
            self.timeout
        };

        if self.scheme == "unix" {
            let mut stream = UnixStream::connect(&self.host)
                .map_err(|e| format!("connect unix `{}` failed: {e}", self.host))?;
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
                .map_err(|e| format!("write unix embedding HTTP request failed: {e}"))?;
            let mut raw_resp = Vec::new();
            stream
                .read_to_end(&mut raw_resp)
                .map_err(|e| format!("read unix embedding HTTP response failed: {e}"))?;
            return decode_http_response(&raw_resp);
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
            );
        }

        if self.scheme != "http" {
            return Err(format!(
                "unsupported embedding endpoint scheme `{}`",
                self.scheme
            ));
        }
        let host_header = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let addr_str = format!("{host_header}:{}", self.port);
        let addrs: Vec<SocketAddr> = addr_str
            .to_socket_addrs()
            .map_err(|e| format!("resolve `{addr_str}` failed: {e}"))?
            .collect();
        let addr = addrs
            .first()
            .copied()
            .ok_or_else(|| format!("no socket address resolved for `{addr_str}`"))?;

        let mut stream = TcpStream::connect_timeout(&addr, self.timeout)
            .map_err(|e| format!("connect `{addr}` failed: {e}"))?;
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
            .map_err(|e| format!("write embedding HTTP request failed: {e}"))?;

        let mut raw_resp = Vec::new();
        stream
            .read_to_end(&mut raw_resp)
            .map_err(|e| format!("read embedding HTTP response failed: {e}"))?;
        decode_http_response(&raw_resp)
    }
}

impl QueryEmbedder for HttpQueryEmbedder {
    fn model(&self) -> &str {
        &self.model
    }

    fn is_remote(&self) -> bool {
        self.remote
    }

    fn embed_texts(&self, texts: &[String]) -> Result<Vec<[f32; EMBEDDING_DIM]>, String> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let (mut status, mut body) = self.post_once(texts, true)?;
        if !self.is_ollama_path() && (status == 400 || status == 422) {
            (status, body) = self.post_once(texts, false)?;
        }
        if !(200..300).contains(&status) {
            return Err(format!("embedding HTTP status {status}"));
        }
        parse_embeddings_json(&body, texts.len())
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
        if slice.len() < len + 2 {
            return Err("truncated HTTP chunk payload".into());
        }
        out.extend_from_slice(&slice[..len]);
        slice = &slice[len + 2..];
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
    pub fn configure(&self, cfg: &EmbedderConfig) -> Result<Option<String>, String> {
        let mut guard = self.state.lock().map_err(|_| "embedder gate poisoned")?;
        guard.cache.clear();
        guard.allow_remote_query_embed = cfg.allow_remote_query_embed;
        if cfg.enabled == Some(false) || cfg.endpoint.trim().is_empty() {
            guard.provider = None;
            return Ok(None);
        }
        let http = HttpQueryEmbedder::from_config(cfg)?;
        let model = http.model().to_owned();
        guard.provider = Some(Arc::new(http));
        Ok(Some(model))
    }

    /// Inject a custom or mock [`QueryEmbedder`] (for deterministic headless tests or local ONNX).
    pub fn set_provider(
        &self,
        provider: Option<Arc<dyn QueryEmbedder>>,
        allow_remote_query_embed: bool,
    ) {
        if let Ok(mut guard) = self.state.lock() {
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
        let (provider, cache_key) = {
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
            (provider, key)
        };

        let vecs = provider.embed_texts(&[normalized]).ok()?;
        let vec = *vecs.first()?;
        if is_zero_vector(&vec) {
            return None;
        }
        if let Ok(mut guard) = self.state.lock() {
            if let Some(pos) = guard.cache.iter().position(|(k, _)| k == &cache_key) {
                guard.cache.remove(pos);
            }
            if guard.cache.len() >= MAX_QUERY_EMBED_CACHE {
                guard.cache.pop_front();
            }
            guard.cache.push_back((cache_key, vec));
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
        let vectors = provider.embed_texts(texts)?;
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
}
