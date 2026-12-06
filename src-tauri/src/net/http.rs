//! The real transport: the one file in the crate that names an HTTP client.
//!
//! Behind the `net` feature (on only in `desktop`), so the default `cargo test` build has no HTTP client to
//! link. `workers::l2::l2_has_zero_network_or_llm_dependency_surface` fails if any other file names `ureq`,
//! `std::net`, or this module's types except through `net::{complete, catalog, Transport}`.
//!
//! Hard timeout: `timeout_global` bounds DNS, connect, TLS, send and receive together, per call. Nothing is
//! retried here (`net::complete` owns the one retry). Every error is mapped to `ModelError` with URLs stripped:
//! transport errors like to quote the address they were fetching, and an address must never be where a key
//! shows up. Redirects are not followed, so a key in a header never travels to a second host.

use std::time::Duration;

use ureq::Agent;

use crate::core::models::{strip_urls, HttpRequest, Method, ModelError, TransportFailure};
use super::{HttpResponse, Transport};

/// Response bodies larger than this are a protocol problem, not a reply.
const MAX_BODY_BYTES: u64 = 8 * 1024 * 1024;
const USER_AGENT: &str = "stet/0.1";

pub struct HttpTransport;

impl Default for HttpTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpTransport {
    pub fn new() -> Self {
        HttpTransport
    }
}

impl Transport for HttpTransport {
    fn send(&self, req: &HttpRequest, timeout: Duration) -> Result<HttpResponse, ModelError> {
        // One agent per call: the timeout is per call, and calls are rare (Settings, the Layer 3 worker).
        let agent: Agent = Agent::config_builder()
            .http_status_as_error(false) // a non-2xx answer is a response; `parse_reply` decides what it means
            .max_redirects(0)
            .max_redirects_will_error(false) // a 3xx comes back as a status for `net` to name
            .user_agent(USER_AGENT)
            .timeout_global(Some(timeout))
            .build()
            .into();

        // The GET and POST builders are different types; the two branches differ only in `call` vs `send`.
        let response = match req.method {
            Method::Get => {
                let mut builder = agent.get(req.url.as_str());
                for (name, value) in &req.headers {
                    builder = builder.header(name.as_str(), value.as_str());
                }
                builder.call()
            }
            Method::Post => {
                let mut builder = agent.post(req.url.as_str());
                for (name, value) in &req.headers {
                    builder = builder.header(name.as_str(), value.as_str());
                }
                builder.send(req.body.as_str())
            }
        }
        .map_err(|e| map_error(e, timeout))?;
        let status = response.status().as_u16();
        let body = response
            .into_body()
            .with_config()
            .limit(MAX_BODY_BYTES)
            .read_to_string()
            .map_err(|e| map_error(e, timeout))?;
        Ok(HttpResponse { status, body })
    }
}

fn map_error(e: ureq::Error, timeout: Duration) -> ModelError {
    let message = strip_urls(&e.to_string());
    match e {
        ureq::Error::Timeout(_) => ModelError::Timeout { ms: timeout.as_millis() as u64 },
        ureq::Error::ConnectionFailed | ureq::Error::HostNotFound | ureq::Error::ConnectProxyFailed(_) => {
            ModelError::Transport { failure: TransportFailure::Connect, message }
        }
        ureq::Error::Tls(_) => ModelError::Transport { failure: TransportFailure::Tls, message },
        _ => ModelError::Transport { failure: TransportFailure::Io, message },
    }
}
