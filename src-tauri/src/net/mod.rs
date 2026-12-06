//! The transport half of the provider layer, and the ONLY network code in the crate.
//!
//! `net/http.rs` (behind the `net` feature, pulled in by `desktop`) is the one file that may name an HTTP client
//! or the standard library's socket module. Because the client is an optional dependency, the default `cargo test`
//! build contains no HTTP client at all: no test can reach the network even by accident, the same mechanism that
//! keeps `keyring` out of test binaries (guardrail G2).
//!
//! Split so the policy is testable without a socket:
//! - [`Transport`] is the one-method port: send an [`HttpRequest`] within a hard timeout, answer status + body.
//! - [`complete`] is THE function slice B calls to run a completion: build → send → parse. It retries exactly
//!   once, and only for a connection failure or a 429/5xx/529 answer ("no retries beyond one"); a timeout is never
//!   retried, because the caller's timeout is the whole budget. Every error is scrubbed of the key.
//! - [`catalog`] does the same for Ollama's `GET /api/tags`.
//! - [`HttpTransport`] is the real adapter; `FakeTransport` (tests only) answers from the recorded fixtures.

use std::time::Duration;

use crate::core::models::{
    build_catalog_request, build_request, is_retryable_status, parse_catalog, parse_reply, redact_secret, CatalogEntry,
    GenOptions, HttpRequest, ModelConfig, ModelError, Prompt, ProviderKind, Reply,
};
use crate::store::wire::TestConnectionOut;

#[cfg(feature = "net")]
mod http;
#[cfg(feature = "net")]
pub use http::HttpTransport;

/// The hard timeout `complete` / `catalog` should be given when the caller has no opinion.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// What a transport answers: the status line and the body, nothing else kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// The port between the pure provider layer and the wire. `send` must give up after `timeout`, no matter what.
pub trait Transport: Send + Sync {
    fn send(&self, req: &HttpRequest, timeout: Duration) -> Result<HttpResponse, ModelError>;
}

/// Run one chat completion end to end.
///
/// This is the function the Layer 3 worker and the Settings "Test connection" button call. The key is passed in
/// by the caller, which reads it from the keychain (`keychain::load_model_key`) and drops it after; it never
/// appears in the [`Reply`] or in any [`ModelError`].
pub fn complete(
    cfg: &ModelConfig,
    api_key: Option<&str>,
    prompt: &Prompt,
    opts: &GenOptions,
    transport: &dyn Transport,
    timeout: Duration,
) -> Result<Reply, ModelError> {
    let req = build_request(cfg, api_key, prompt, opts)?;
    let resp = send_with_one_retry(cfg.kind, &req, transport, timeout, api_key)?;
    parse_reply(cfg.kind, resp.status, &resp.body).map_err(|e| redact(e, api_key))
}

/// Ollama's installed models, so the author picks one instead of typing (and the code never invents) an id.
pub fn catalog(base_url: Option<&str>, transport: &dyn Transport, timeout: Duration) -> Result<Vec<CatalogEntry>, ModelError> {
    let req = build_catalog_request(base_url)?;
    let resp = send_with_one_retry(ProviderKind::Ollama, &req, transport, timeout, None)?;
    parse_catalog(resp.status, &resp.body)
}

/// The Settings "Test connection" button: one real round trip with a tiny, zero-temperature prompt, reported
/// honestly. A failure is `ok: false` plus the (redacted) words of the transport or provider, never an `Err`:
/// the button exists to show why an endpoint does not work.
pub fn test_connection(cfg: &ModelConfig, api_key: Option<&str>, transport: &dyn Transport, timeout: Duration) -> TestConnectionOut {
    let prompt = Prompt::system_user(
        "This is a connection check. Reply with exactly the word OK and nothing else.",
        "Reply with exactly the word OK.",
    );
    let opts = GenOptions { temperature: Some(0.0), max_tokens: Some(PROBE_MAX_TOKENS) };
    match complete(cfg, api_key, &prompt, &opts, transport, timeout) {
        Ok(reply) => TestConnectionOut {
            ok: true,
            message: format!("{} answered.", cfg.kind),
            reply_preview: Some(reply.text.chars().take(PROBE_PREVIEW_CHARS).collect()),
        },
        Err(e) => TestConnectionOut { ok: false, message: e.to_string(), reply_preview: None },
    }
}

/// Longest reply we keep for the preview; anything longer is noise.
const PROBE_PREVIEW_CHARS: usize = 120;
/// Enough for "OK" and a little; Anthropic requires a value and 16 works on every shape.
const PROBE_MAX_TOKENS: u32 = 16;

/// Send; on a connection failure or a retryable status, send ONCE more; never otherwise.
fn send_with_one_retry(
    kind: ProviderKind,
    req: &HttpRequest,
    transport: &dyn Transport,
    timeout: Duration,
    key: Option<&str>,
) -> Result<HttpResponse, ModelError> {
    let first = match transport.send(req, timeout) {
        Ok(resp) => resp,
        Err(e) if e.is_retryable() => return transport.send(req, timeout).map_err(|e| redact(e, key)),
        Err(e) => return Err(redact(e, key)),
    };
    if is_retryable_status(first.status) {
        return transport.send(req, timeout).map_err(|e| redact(e, key));
    }
    // A redirect is never followed (a key in a header must not travel to a second host); name it.
    if (300..400).contains(&first.status) {
        return Err(ModelError::Http { kind, status: first.status, message: REDIRECTED.into() });
    }
    Ok(first)
}

const REDIRECTED: &str = "the endpoint redirected; set the base url to the final address (redirects are never followed)";

/// Remove the key from any text a server or a transport contributed to an error.
fn redact(e: ModelError, key: Option<&str>) -> ModelError {
    let Some(key) = key.filter(|k| !k.is_empty()) else { return e };
    match e {
        ModelError::Http { kind, status, message } => ModelError::Http { kind, status, message: redact_secret(&message, key) },
        ModelError::Provider { kind, message } => ModelError::Provider { kind, message: redact_secret(&message, key) },
        ModelError::Protocol { kind, reason } => ModelError::Protocol { kind, reason: redact_secret(&reason, key) },
        ModelError::Transport { failure, message } => ModelError::Transport { failure, message: redact_secret(&message, key) },
        other => other,
    }
}

#[cfg(test)]
include!("tests.rs");
