// Included into `net` by `include!`. `FakeTransport` answers from a script; nothing here opens a socket, and under
// `cargo test` the real client is not even compiled (it is an optional dependency behind `desktop`).

use std::path::Path;
use std::sync::Mutex;

use crate::core::models::{ConfigId, Method, TransportFailure};

const KEY: &str = "sk-tes...-FAKE-0123456789";
const T: Duration = Duration::from_millis(7_500);

fn fixture(name: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../contract/fixtures/models").join(name)).unwrap()
}

fn anthropic() -> ModelConfig {
    ModelConfig { config_id: ConfigId::Agent, kind: ProviderKind::Anthropic, base_url: None, model_id: "claude-3-5-haiku-latest".into(), enabled: true }
}

fn ollama() -> ModelConfig {
    ModelConfig { config_id: ConfigId::Background, kind: ProviderKind::Ollama, base_url: None, model_id: "llama3.2:latest".into(), enabled: false }
}

fn connect_failure() -> Result<HttpResponse, ModelError> {
    Err(ModelError::Transport { failure: TransportFailure::Connect, message: "connection refused".into() })
}

fn timeout_failure() -> Result<HttpResponse, ModelError> {
    Err(ModelError::Timeout { ms: T.as_millis() as u64 })
}

fn ok(status: u16, body: &str) -> Result<HttpResponse, ModelError> {
    Ok(HttpResponse { status, body: body.to_string() })
}

/// Answers with the scripted results in order and records every request it was asked to send.
struct FakeTransport {
    script: Mutex<std::collections::VecDeque<Result<HttpResponse, ModelError>>>,
    sent: Mutex<Vec<(HttpRequest, Duration)>>,
}

impl FakeTransport {
    fn new(steps: impl IntoIterator<Item = Result<HttpResponse, ModelError>>) -> Self {
        FakeTransport { script: Mutex::new(steps.into_iter().collect()), sent: Mutex::new(Vec::new()) }
    }

    fn sends(&self) -> usize {
        self.sent.lock().unwrap().len()
    }

    fn request(&self, i: usize) -> HttpRequest {
        self.sent.lock().unwrap()[i].0.clone()
    }
}

impl Transport for FakeTransport {
    fn send(&self, req: &HttpRequest, timeout: Duration) -> Result<HttpResponse, ModelError> {
        self.sent.lock().unwrap().push((req.clone(), timeout));
        self.script.lock().unwrap().pop_front().expect("FakeTransport ran out of scripted answers")
    }
}

fn complete_with(cfg: &ModelConfig, key: Option<&str>, t: &FakeTransport) -> Result<Reply, ModelError> {
    complete(cfg, key, &Prompt::system_user("sys", "user"), &GenOptions::default(), t, T)
}

#[test]
fn complete_builds_sends_and_parses_through_the_port() {
    let t = FakeTransport::new([ok(200, &fixture("anthropic_messages_reply.json"))]);
    let reply = complete_with(&anthropic(), Some(KEY), &t).unwrap();
    assert_eq!(reply.text, "Refinement: the explicit emotion went; the verb sharpened.");
    assert_eq!(reply.finish_reason.as_deref(), Some("end_turn"));
    assert_eq!(t.sends(), 1);
    let (req, timeout) = &t.sent.lock().unwrap()[0];
    assert_eq!(req.method, Method::Post);
    assert_eq!(req.url, "https://api.anthropic.com/v1/messages");
    assert_eq!(req.header("x-api-key"), Some(KEY));
    assert_eq!(*timeout, T, "the caller's hard timeout reaches the transport unchanged");
    assert!(!reply.text.contains(KEY));
}

#[test]
fn complete_retries_a_connection_failure_exactly_once() {
    let t = FakeTransport::new([connect_failure(), ok(200, &fixture("anthropic_messages_reply.json"))]);
    assert!(complete_with(&anthropic(), Some(KEY), &t).is_ok());
    assert_eq!(t.sends(), 2, "one retry, no more");

    let t = FakeTransport::new([connect_failure(), connect_failure()]);
    let err = complete_with(&anthropic(), Some(KEY), &t).unwrap_err();
    assert!(matches!(err, ModelError::Transport { failure: TransportFailure::Connect, .. }));
    assert_eq!(t.sends(), 2, "a second failure is final");
}

#[test]
fn complete_retries_a_retryable_status_exactly_once() {
    for status in [429u16, 500, 502, 503, 504, 529] {
        let t = FakeTransport::new([ok(status, r#"{"error":{"message":"busy"}}"#), ok(200, &fixture("anthropic_messages_reply.json"))]);
        assert!(complete_with(&anthropic(), Some(KEY), &t).is_ok(), "{status}");
        assert_eq!(t.sends(), 2, "{status}");

        let t = FakeTransport::new([ok(status, r#"{"error":{"message":"busy"}}"#), ok(status, r#"{"error":{"message":"busy"}}"#)]);
        let err = complete_with(&anthropic(), Some(KEY), &t).unwrap_err();
        assert!(matches!(err, ModelError::Http { status: s, .. } if s == status), "{status}: {err}");
        assert_eq!(t.sends(), 2, "{status}");
    }
}

#[test]
fn complete_never_retries_a_timeout_or_a_client_error() {
    let t = FakeTransport::new([timeout_failure()]);
    let err = complete_with(&anthropic(), Some(KEY), &t).unwrap_err();
    assert_eq!(err, ModelError::Timeout { ms: 7_500 });
    assert_eq!(t.sends(), 1, "a timeout spends the whole budget; it is never retried");

    for (status, body) in [(401u16, fixture("anthropic_error_401.json")), (403, fixture("gemini_error_403.json")), (404, fixture("ollama_error_404.json"))] {
        let t = FakeTransport::new([ok(status, &body)]);
        let err = complete_with(&anthropic(), Some(KEY), &t).unwrap_err();
        assert!(matches!(err, ModelError::Http { status: s, .. } if s == status), "{status}: {err}");
        assert_eq!(t.sends(), 1, "{status}");
    }

    // TLS and I/O failures are final too.
    for failure in [TransportFailure::Tls, TransportFailure::Io] {
        let t = FakeTransport::new([Err(ModelError::Transport { failure, message: "x".into() })]);
        assert!(complete_with(&anthropic(), Some(KEY), &t).is_err());
        assert_eq!(t.sends(), 1, "{failure:?}");
    }
}

#[test]
fn complete_refuses_before_sending_when_the_config_or_key_is_wrong() {
    // Cloud without a key: nothing is sent, and the error names the kind, not a key.
    let t = FakeTransport::new([]);
    let err = complete_with(&anthropic(), None, &t).unwrap_err();
    assert_eq!(err, ModelError::MissingKey { kind: ProviderKind::Anthropic });
    // No model id, ever invented.
    let mut cfg = ollama();
    cfg.model_id.clear();
    let err = complete_with(&cfg, None, &t).unwrap_err();
    assert!(matches!(err, ModelError::Config(m) if m.contains("model id")));
    assert_eq!(t.sends(), 0);
}

#[test]
fn complete_names_a_redirect_and_does_not_follow_it() {
    for status in [301u16, 302, 307, 308] {
        let t = FakeTransport::new([ok(status, "")]);
        let err = complete_with(&anthropic(), Some(KEY), &t).unwrap_err();
        let ModelError::Http { status: s, message, .. } = err else { panic!("{status}") };
        assert_eq!(s, status);
        assert!(message.contains("redirected"), "{message}");
        assert_eq!(t.sends(), 1, "a redirect is not retried either");
    }
}

#[test]
fn complete_scrubs_the_key_from_everything_a_server_or_a_transport_says() {
    // 1. A server that echoes the key inside its own error message (400 with the adversarial fixture).
    let t = FakeTransport::new([ok(400, &fixture("adversarial_error_echo.json"))]);
    let err = complete_with(&anthropic(), Some(KEY), &t).unwrap_err();
    let display = err.to_string();
    let debug = format!("{err:?}");
    assert!(display.contains("[redacted]"), "{display}");
    assert!(!display.contains(KEY) && !debug.contains(KEY), "key leaked: {display} / {debug}");
    // The URL the server quoted is not ours to strip at this layer (the transport strips its own); the key in it is.
    assert!(display.contains("https://proxy.example/v1/messages?key=[redacted]"), "{display}");

    // 2. A transport that quotes the address it was fetching (Gemini-style `?key=` is why the builder uses a header,
    //    but a transport may still echo a key) and the key itself. A connection failure is retried once, so both
    //    answers carry the noise; the second one is what the caller sees.
    let noisy = format!("tcp connect error for https://api.anthropic.com/v1/messages?key={KEY}: {KEY}");
    let t = FakeTransport::new([
        Err(ModelError::Transport { failure: TransportFailure::Connect, message: noisy.clone() }),
        Err(ModelError::Transport { failure: TransportFailure::Connect, message: noisy.clone() }),
    ]);
    let err = complete_with(&anthropic(), Some(KEY), &t).unwrap_err();
    assert_eq!(t.sends(), 2);
    assert!(!err.to_string().contains(KEY), "{}", err.to_string());
    assert!(!format!("{err:?}").contains(KEY));
    assert!(err.to_string().contains("[redacted]"));

    // 3. Every other error shape: nothing carries the key.
    let t = FakeTransport::new([timeout_failure()]);
    assert!(!complete_with(&anthropic(), Some(KEY), &t).unwrap_err().to_string().contains(KEY));
    let t = FakeTransport::new([ok(200, r#"{"content":[{"type":"tool_use","id":"x"}]}"#)]);
    let err = complete_with(&anthropic(), Some(KEY), &t).unwrap_err();
    assert!(matches!(err, ModelError::Protocol { .. }));
    assert!(!err.to_string().contains(KEY));

    // 4. Without a key there is nothing to scrub, and the error is unchanged.
    let t = FakeTransport::new([ok(404, &fixture("ollama_error_404.json"))]);
    let err = complete_with(&ollama(), None, &t).unwrap_err();
    assert!(err.to_string().contains("model 'nope' not found"));
}

#[test]
fn catalog_lists_installed_ollama_models_through_the_port() {
    let t = FakeTransport::new([ok(200, &fixture("ollama_tags_reply.json"))]);
    let names = catalog(None, &t, T).unwrap();
    assert_eq!(names.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["gemma3:1b", "llama3.2:latest", "qwen2.5-coder:7b"]);
    let (req, timeout) = &t.sent.lock().unwrap()[0];
    assert_eq!(req.method, Method::Get);
    assert_eq!(req.url, "http://127.0.0.1:11434/api/tags");
    assert!(req.headers.iter().all(|(k, _)| k != "authorization" && k != "x-api-key" && k != "x-goog-api-key"));
    assert_eq!(*timeout, T);

    // Retries once on a connection failure (Ollama may still be starting), gives up after.
    let t = FakeTransport::new([connect_failure(), ok(200, &fixture("ollama_tags_reply.json"))]);
    assert_eq!(catalog(Some("http://localhost:11434"), &t, T).unwrap().len(), 3);
    assert_eq!(t.sends(), 2);
    assert_eq!(t.request(0).url, "http://localhost:11434/api/tags");
    let t = FakeTransport::new([connect_failure(), connect_failure()]);
    assert!(catalog(None, &t, T).is_err());
    assert_eq!(t.sends(), 2);
}

#[test]
fn test_connection_reports_honestly_in_both_directions() {
    // Success: the reply's first line is the preview, never more than the cap.
    let t = FakeTransport::new([ok(200, &fixture("ollama_chat_reply.json"))]);
    let out = test_connection(&ollama(), None, &t, T);
    assert_eq!(out, TestConnectionOut { ok: true, message: "ollama answered.".into(), reply_preview: Some("Refinement: tightened the verb.".into()) });
    let (req, _) = &t.sent.lock().unwrap()[0];
    let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
    assert_eq!(body["options"]["temperature"], 0.0, "the probe is deterministic");
    assert_eq!(body["options"]["num_predict"], 16, "the probe is bounded");

    // A long reply is cut to the preview cap.
    let long = format!(r#"{{"message":{{"role":"assistant","content":"{}"}},"done":true}}"#, "x".repeat(500));
    let t = FakeTransport::new([ok(200, &long)]);
    assert_eq!(test_connection(&ollama(), None, &t, T).reply_preview.unwrap().chars().count(), 120);

    // Failure: `ok: false` with the provider's words, and no key in them.
    let t = FakeTransport::new([ok(401, &fixture("anthropic_error_401.json"))]);
    let out = test_connection(&anthropic(), Some(KEY), &t, T);
    assert!(!out.ok);
    assert!(out.reply_preview.is_none());
    assert!(out.message.contains("invalid x-api-key") && !out.message.contains(KEY), "{}", out.message);

    // A slot with no model yet (the first-launch state) cannot be probed, and says so.
    let mut cfg = ollama();
    cfg.model_id.clear();
    let t = FakeTransport::new([]);
    let out = test_connection(&cfg, None, &t, T);
    assert!(!out.ok && out.message.contains("model id") && t.sends() == 0);
}

#[test]
fn the_fake_transport_only_ever_returns_what_was_scripted() {
    // Guards the guard: the fake has no network path and no way to invent an answer.
    let t = FakeTransport::new([ok(200, "{}")]);
    assert!(t.send(&HttpRequest { method: Method::Get, url: "http://unused.test".into(), headers: vec![], body: String::new() }, T).is_ok());
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = t.send(&HttpRequest { method: Method::Get, url: "http://unused.test".into(), headers: vec![], body: String::new() }, T);
    }))
    .is_err());
}
