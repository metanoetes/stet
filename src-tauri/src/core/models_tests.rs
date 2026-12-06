// Included into `core::models` by `include!`. Every body comes from `contract/fixtures/models/`, and no test
// here opens a socket: these functions never see one (the transport is `net::`).

use std::path::{Path, PathBuf};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../contract/fixtures/models")
}

fn read(name: &str) -> String {
    std::fs::read_to_string(fixtures().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cases {
    test_key: String,
    cases: Vec<RequestCase>,
    replies: Vec<ReplyCase>,
    catalog: CatalogCase,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RequestCase {
    name: String,
    config: ModelConfig,
    api_key: Option<String>,
    prompt: Prompt,
    options: GenOptions,
    expect_request: ExpectedRequest,
}

#[derive(Deserialize)]
struct ExpectedRequest {
    method: String,
    url: String,
    headers: Value,
    body: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReplyCase {
    name: String,
    kind: ProviderKind,
    fixture: String,
    status: u16,
    expect: Option<ExpectedReply>,
    #[serde(default)]
    expect_error_contains: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExpectedReply {
    text: String,
    model: Option<String>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogCase {
    request: ExpectedCatalogRequest,
    reply_fixture: String,
    expect_names: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExpectedCatalogRequest {
    base_url: String,
    expect: ExpectedRequest,
}

fn cases() -> Cases {
    let raw = read("cases.json");
    // `<test_key>` stands for the fake key in the expected headers, so the fixture carries no real-looking secret.
    let test_key = serde_json::from_str::<Value>(&raw).unwrap()["testKey"].as_str().unwrap().to_string();
    assert!(test_key.chars().all(|c| c.is_ascii_graphic()), "the fixture key must be JSON-safe verbatim");
    let occurrences = raw.matches("<test_key>").count();
    let c: Cases = serde_json::from_str(&raw.replace("<test_key>", &test_key)).unwrap();
    assert!(occurrences > 0, "cases.json must reference <test_key> at least once");
    c
}

fn headers_as_map(req: &HttpRequest) -> Value {
    let mut m = serde_json::Map::new();
    for (k, v) in &req.headers {
        m.insert(k.clone(), Value::String(v.clone()));
    }
    Value::Object(m)
}

fn cloud_config(kind: ProviderKind) -> ModelConfig {
    ModelConfig {
        config_id: ConfigId::Agent,
        kind,
        base_url: Some("https://example.test".into()),
        model_id: match kind {
            ProviderKind::Gemini => "gemini-2.0-flash".into(),
            _ => "some-model".into(),
        },
        enabled: true,
    }
}

#[test]
fn build_request_matches_every_recorded_case() {
    let c = cases();
    assert!(c.cases.len() >= 6, "expected the four provider shapes plus normalisation cases");
    for case in &c.cases {
        let req = build_request(&case.config, case.api_key.as_deref(), &case.prompt, &case.options)
            .unwrap_or_else(|e| panic!("{}: {e}", case.name));
        assert_eq!(req.method.as_str(), case.expect_request.method, "{}: method", case.name);
        assert_eq!(req.url, case.expect_request.url, "{}: url", case.name);
        assert_eq!(headers_as_map(&req), case.expect_request.headers, "{}: headers", case.name);
        let body: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body, case.expect_request.body, "{}: body", case.name);
    }
    // Every provider shape is covered.
    for kind in ProviderKind::ALL {
        assert!(c.cases.iter().any(|case| case.config.kind == kind), "no request case for {kind}");
    }
}

#[test]
fn parse_reply_extracts_text_model_and_finish_reason_from_recorded_replies() {
    let c = cases();
    for r in &c.replies {
        let body = read(&r.fixture);
        let got = parse_reply(r.kind, r.status, &body);
        match (&r.expect, &r.expect_error_contains) {
            (Some(exp), None) => {
                let got = got.unwrap_or_else(|e| panic!("{}: {e}", r.name));
                assert_eq!(got.text, exp.text, "{}: text", r.name);
                assert_eq!(got.model.as_deref(), exp.model.as_deref(), "{}: model", r.name);
                assert_eq!(got.finish_reason.as_deref(), exp.finish_reason.as_deref(), "{}: finish_reason", r.name);
            }
            (None, Some(needle)) => {
                let err = got.expect_err(&format!("{}: must be an error", r.name));
                let text = err.to_string();
                assert!(text.contains(needle.as_str()), "{}: {text:?} lacks {needle:?}", r.name);
                assert!(matches!(err, ModelError::Http { .. } | ModelError::Provider { .. } | ModelError::Protocol { .. }), "{}", r.name);
            }
            _ => panic!("{}: fixture needs expect or expectErrorContains", r.name),
        }
    }
}

#[test]
fn parse_reply_turns_recorded_provider_errors_into_typed_redacted_errors() {
    let c = cases();
    let openai_401 = parse_reply(ProviderKind::OpenaiCompatible, 401, &read("openai_error_401.json")).unwrap_err();
    match &openai_401 {
        ModelError::Http { kind, status, message } => {
            assert_eq!(*kind, ProviderKind::OpenaiCompatible);
            assert_eq!(*status, 401);
            // The provider's own message, flattened: the raw newlines in the fixture are gone.
            assert!(message.starts_with("Incorrect API key provided: sk-tes"), "{message}");
            assert!(!message.contains('\n'), "{message:?}");
            assert!(message.contains("platform.openai.com"));
        }
        other => panic!("{other:?}"),
    }
    // 529 (overloaded) and 429/5xx are the statuses `complete` may retry once; 401/403/404 are not.
    let overloaded = parse_reply(ProviderKind::Anthropic, 529, &read("anthropic_error_529.json")).unwrap_err();
    assert!(overloaded.is_retryable());
    assert!(!openai_401.is_retryable());
    let forbidden = parse_reply(ProviderKind::Gemini, 403, &read("gemini_error_403.json")).unwrap_err();
    assert!(!forbidden.is_retryable());

    // A non-JSON error body never leaks the body: the message is a fixed placeholder.
    let html = parse_reply(ProviderKind::OpenaiCompatible, 502, "<html><body>Bad gateway sk-tes...-FAKE</body></html>").unwrap_err();
    let ModelError::Http { message, .. } = &html else { panic!("{html:?}") };
    assert!(!message.contains("sk-tes"), "{message}");
    let _ = c;
}

#[test]
fn ollama_200_with_error_object_is_an_error_not_an_empty_reply() {
    let err = parse_reply(ProviderKind::Ollama, 200, &read("ollama_error_in_200.json")).unwrap_err();
    assert!(matches!(err, ModelError::Provider { kind: ProviderKind::Ollama, .. }));
    assert!(err.to_string().contains("not found"));
}

#[test]
fn protocol_errors_name_the_missing_field() {
    let cases = [
        (ProviderKind::Ollama, r#"{"model":"x","done":true}"#, "message.content"),
        (ProviderKind::OpenaiCompatible, r#"{"choices":[{"message":{"content":null,"role":"assistant"}}]}"#, "choices[0].message.content"),
        (ProviderKind::OpenaiCompatible, r#"{"choices":[]}"#, "choices[0].message.content"),
        (ProviderKind::Anthropic, r#"{"content":[{"type":"tool_use","id":"x"}]}"#, "no text block"),
        (ProviderKind::Anthropic, r#"{"content":"text"}"#, "content is not an array"),
        (ProviderKind::Gemini, r#"{"candidates":[{"content":{"role":"model"}}]}"#, "parts is missing"),
        (ProviderKind::Gemini, r#"{"candidates":[]}"#, "no candidate"),
    ];
    for (kind, body, needle) in cases {
        let err = parse_reply(kind, 200, body).unwrap_err();
        match err {
            ModelError::Protocol { kind: k, reason } => {
                assert_eq!(k, kind);
                assert!(reason.contains(needle), "{kind}: {reason:?} lacks {needle:?}");
            }
            other => panic!("{kind}: {other:?}"),
        }
    }
    let not_json = parse_reply(ProviderKind::Anthropic, 200, "not json").unwrap_err();
    assert!(matches!(not_json, ModelError::Protocol { .. }));
}

#[test]
fn ollama_catalog_request_and_parse() {
    let c = cases();
    let cat = &c.catalog;
    let req = build_catalog_request(Some(&cat.request.base_url)).unwrap();
    assert_eq!(req.method.as_str(), cat.request.expect.method);
    assert_eq!(req.url, cat.request.expect.url);
    assert_eq!(headers_as_map(&req), cat.request.expect.headers);
    assert!(cat.request.expect.body.is_null() && req.body.is_empty());
    // Default base.
    assert_eq!(build_catalog_request(None).unwrap().url, "http://127.0.0.1:11434/api/tags");

    let entries = parse_catalog(200, &read(&cat.reply_fixture)).unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, cat.expect_names, "sorted by name");
    assert_eq!(entries[1].size_bytes, Some(2_011_739_019));
    assert_eq!(entries[1].family.as_deref(), Some("llama"));
    assert_eq!(entries[1].parameter_size.as_deref(), Some("3.2B"));

    let err = parse_catalog(404, r#"{"error":"not ollama"}"#).unwrap_err();
    assert!(matches!(err, ModelError::Http { status: 404, .. }));
    assert!(matches!(parse_catalog(200, r#"{"models": "nope"}"#).unwrap_err(), ModelError::Protocol { .. }));
    // The catalog DTO is what the webview receives: camelCase, no secrets representable.
    let v = serde_json::to_value(&entries[0]).unwrap();
    assert!(v.get("sizeBytes").is_some() && v.get("parameterSize").is_some() && v.get("name").is_some());
    assert_eq!(v.as_object().unwrap().len(), 4);
}

#[test]
fn build_request_refuses_what_it_must() {
    let prompt = Prompt::system_user("sys", "user");

    // Cloud kinds without a key.
    for kind in [ProviderKind::OpenaiCompatible, ProviderKind::Anthropic, ProviderKind::Gemini] {
        let cfg = cloud_config(kind);
        let err = build_request(&cfg, None, &prompt, &GenOptions::default()).unwrap_err();
        assert_eq!(err, ModelError::MissingKey { kind }, "{kind}");
        assert!(!err.to_string().is_empty());
    }
    // Ollama ignores a key entirely.
    let mut ollama = cloud_config(ProviderKind::Ollama);
    ollama.base_url = None;
    let req = build_request(&ollama, Some("sk-should-not-appear"), &prompt, &GenOptions::default()).unwrap();
    assert!(req.headers.iter().all(|(k, _)| !k.eq_ignore_ascii_case("authorization")));
    assert!(!req.url.contains("sk-should-not-appear") && !req.body.contains("sk-should-not-appear"));

    // A malformed key is refused before anything is built (header injection, empty).
    let cfg = cloud_config(ProviderKind::Anthropic);
    let too_long = "x".repeat(MAX_KEY_CHARS + 1);
    for bad in ["", "line\nbreak", "tab\there", too_long.as_str()] {
        assert_eq!(build_request(&cfg, Some(bad), &prompt, &GenOptions::default()).unwrap_err(), ModelError::InvalidKey, "{bad:?}");
    }

    // No model id is ever invented.
    let mut no_model = cloud_config(ProviderKind::Anthropic);
    no_model.model_id.clear();
    assert!(matches!(build_request(&no_model, Some("k"), &prompt, &GenOptions::default()).unwrap_err(), ModelError::Config(m) if m.contains("model id")));

    // Gemini model ids go into the URL path, so they must be path-safe (a `models/` prefix is tolerated).
    let mut gem = cloud_config(ProviderKind::Gemini);
    gem.model_id = "gemini-2.0-flash:thinking".into();
    assert!(build_request(&gem, Some("k"), &prompt, &GenOptions::default()).is_err());
    gem.model_id = "models/gemini-2.5-pro".into();
    assert!(build_request(&gem, Some("k"), &prompt, &GenOptions::default()).unwrap().url.ends_with("/models/gemini-2.5-pro:generateContent"));

    // openai-compatible has no default endpoint.
    let mut oa = cloud_config(ProviderKind::OpenaiCompatible);
    oa.base_url = None;
    assert!(build_request(&oa, Some("k"), &prompt, &GenOptions::default()).unwrap_err().to_string().contains("no default"));

    // Anthropic needs a user turn first.
    let assistant_first = Prompt {
        messages: vec![
            Message { role: Role::System, content: "s".into() },
            Message { role: Role::Assistant, content: "hi".into() },
        ],
    };
    let err = build_request(&cfg, Some("k"), &assistant_first, &GenOptions::default()).unwrap_err();
    assert!(matches!(err, ModelError::Prompt(m) if m.contains("user")));

    // Prompts and options are validated for every kind.
    for p in [
        Prompt::default(),
        Prompt { messages: vec![Message { role: Role::System, content: "only system".into() }] },
        Prompt { messages: vec![Message { role: Role::User, content: String::new() }] },
        Prompt {
            messages: vec![
                Message { role: Role::User, content: "u".into() },
                Message { role: Role::System, content: "late system".into() },
            ],
        },
    ] {
        assert!(matches!(build_request(&ollama, None, &p, &GenOptions::default()).unwrap_err(), ModelError::Prompt(_)), "{p:?}");
    }
    for o in [GenOptions { temperature: Some(-0.1), max_tokens: None }, GenOptions { temperature: Some(2.5), max_tokens: None }, GenOptions { temperature: Some(f64::NAN), max_tokens: None }, GenOptions { temperature: None, max_tokens: Some(0) }] {
        assert!(build_request(&ollama, None, &prompt, &o).is_err(), "{o:?}");
    }
}

#[test]
fn base_url_rules() {
    let ok = [
        ("http://127.0.0.1:11434", "http://127.0.0.1:11434"),
        ("http://localhost:11434/", "http://localhost:11434"),
        ("https://api.openai.com", "https://api.openai.com"),
        ("https://openrouter.ai/api/", "https://openrouter.ai/api"),
        ("  https://example.test:8443/prefix/v1/  ", "https://example.test:8443/prefix/v1"),
        // Surrounding whitespace from a pasted value is trimmed; whitespace INSIDE is not.
        ("https://api.openai.com\n", "https://api.openai.com"),
        ("https://[::1]:8443", "https://[::1]:8443"),
    ];
    for (raw, exp) in ok {
        assert_eq!(validate_base_url(raw).unwrap(), exp, "{raw}");
    }
    let bad = [
        "", "   ", "api.openai.com", "ftp://x.test", "https://", "https://:8443", "http://:8443", "https:///",
        "https://user:pass@api.openai.com", "https://api.openai.com?x=1", "https://api.openai.com#frag",
        "https://api.openai.com/v1?key=abc", "https://api.open ai.com", "https://api.openai.com\\x", "https://api.openai.com/x\ny",
    ];
    for raw in bad {
        assert!(validate_base_url(raw).is_err(), "{raw:?} must be rejected");
    }
    assert!(validate_base_url(&format!("https://{}.test", "a".repeat(MAX_BASE_URL_CHARS))).is_err());
}

#[test]
fn model_config_validate_allows_an_empty_model_only_while_disabled() {
    let mut cfg = cloud_config(ProviderKind::Ollama);
    cfg.model_id.clear();
    cfg.enabled = false;
    cfg.validate().unwrap();
    cfg.enabled = true;
    assert!(matches!(cfg.validate().unwrap_err(), ModelError::Config(m) if m.contains("model id")));
    cfg.model_id = "llama3.2:latest".into();
    cfg.validate().unwrap();
    cfg.base_url = Some("https://user:pw@host".into());
    assert!(cfg.validate().is_err(), "a credential-bearing URL is never stored");
    // Endpoints resolve to the documented defaults.
    cfg.base_url = None;
    assert_eq!(cfg.resolve_base_url().unwrap(), "http://127.0.0.1:11434");
    assert_eq!(ProviderKind::default_base_url(ProviderKind::Anthropic), Some(ANTHROPIC_DEFAULT_BASE_URL));
    assert_eq!(ProviderKind::default_base_url(ProviderKind::Gemini), Some(GEMINI_DEFAULT_BASE_URL));
    assert_eq!(ProviderKind::default_base_url(ProviderKind::OpenaiCompatible), None);
}

#[test]
fn request_debug_and_builder_errors_never_contain_the_key() {
    let key = cases().test_key;
    assert!(!key.is_empty());
    let prompt = Prompt::system_user("sys", "user");
    for kind in [ProviderKind::OpenaiCompatible, ProviderKind::Anthropic, ProviderKind::Gemini] {
        let cfg = cloud_config(kind);
        let req = build_request(&cfg, Some(&key), &prompt, &GenOptions::default()).unwrap();
        // The key is really in the request (so the redaction below is meaningful)...
        let header = kind.key_header().unwrap();
        let value = req.header(header).unwrap();
        assert!(value.contains(&key), "{kind}: the test key must reach the documented header");
        // ...and nowhere a Debug line could show it.
        let dbg = format!("{dbg:?}", dbg = req);
        assert!(!dbg.contains(&key), "{kind}: key in HttpRequest Debug: {dbg}");
        assert!(!dbg.contains(value), "{kind}: header value in HttpRequest Debug");
        assert!(dbg.contains("[redacted]"), "{kind}: {dbg}");
        assert!(dbg.contains(&req.url), "the url itself is shown");
        // The key is only in the one documented header: not in the URL, not in the body, not in another header.
        assert!(!req.url.contains(&key));
        assert!(!req.body.contains(&key));
        let carriers = req.headers.iter().filter(|(_, v)| v.contains(&key)).count();
        assert_eq!(carriers, 1, "{kind}");
        // The config (which is what SQLite stores and the webview receives) cannot carry it either.
        assert!(!format!("{:?}", cfg).contains(&key));
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(!json.contains(&key));
    }

    // Every error `build_request` can produce from a key-bearing call: no key in Debug or Display.
    let malformed = format!("bad\n{key}");
    let cfg = cloud_config(ProviderKind::Anthropic);
    let errors = [
        build_request(&cfg, Some(&malformed), &prompt, &GenOptions::default()).unwrap_err(),
        build_request(&cfg, None, &prompt, &GenOptions::default()).unwrap_err(),
        build_request(&cfg, Some(&key), &Prompt::default(), &GenOptions::default()).unwrap_err(),
        build_request(&cfg, Some(&key), &prompt, &GenOptions { temperature: Some(9.0), max_tokens: None }).unwrap_err(),
    ];
    assert!(matches!(errors[0], ModelError::InvalidKey));
    for e in errors {
        assert!(!format!("{e:?}").contains(&key) && !format!("{e:?}").contains(&malformed), "{e:?}");
        assert!(!e.to_string().contains(&key) && !e.to_string().contains(&malformed), "{e}");
    }
}

#[test]
fn redact_secret_and_strip_urls_helpers() {
    assert_eq!(redact_secret("abc abc", "abc"), "[redacted] [redacted]");
    assert_eq!(redact_secret("nothing here", "abc"), "nothing here");
    assert_eq!(redact_secret("abc", ""), "abc");
    assert_eq!(strip_urls("connect to https://api.test/v1/messages?key=SECRET failed: https://x.test/a, then http://127.0.0.1:11434/api/chat."),
        "connect to <url> failed: <url>, then <url>.");
    assert_eq!(strip_urls("no urls"), "no urls");
    assert_eq!(strip_urls("://leading stays, trailing:// is a scheme"), "://leading stays, <url> is a scheme");
    assert_eq!(strip_urls("see (https://a.test/p) and [http://b.test?q=1]"), "see (<url>) and [<url>]");
    // A redacted URL masks only the named parameter.
    let req = HttpRequest {
        method: Method::Get,
        url: "https://a.test/x?key=SECRET&other=1".into(),
        headers: vec![],
        body: String::new(),
    };
    assert_eq!(req.redacted_url(), "https://a.test/x?key=[redacted]&other=1");
}

#[test]
fn serde_spellings_match_the_sql_and_wire_contract() {
    for kind in ProviderKind::ALL {
        assert_eq!(serde_json::to_value(kind).unwrap(), Value::String(kind.as_str().into()));
        assert_eq!(ProviderKind::from_sql(kind.as_str()), Some(kind));
    }
    assert_eq!(ProviderKind::from_sql("bogus"), None);
    assert_eq!(serde_json::to_value(ProviderKind::OpenaiCompatible).unwrap(), "openai-compatible");
    assert_eq!(serde_json::to_value(ConfigId::Background).unwrap(), "background");
    assert_eq!(ConfigId::from_sql("agent"), Some(ConfigId::Agent));
    assert_eq!(ConfigId::from_sql("other"), None);

    // The persisted shape is camelCase on the wire, strict, and has no key field to fill.
    let cfg: ModelConfig = serde_json::from_str(r#"{"configId":"agent","kind":"anthropic","baseUrl":null,"modelId":"m","enabled":false}"#).unwrap();
    assert_eq!(cfg.config_id, ConfigId::Agent);
    assert!(serde_json::from_str::<ModelConfig>(r#"{"configId":"agent","kind":"anthropic","baseUrl":null,"modelId":"m","enabled":false,"apiKey":"x"}"#).is_err());
    assert!(serde_json::from_str::<ModelConfig>(r#"{"config_id":"agent","kind":"anthropic","baseUrl":null,"model_id":"m","enabled":false}"#).is_err());
    let v = serde_json::to_value(&cfg).unwrap();
    assert_eq!(v.as_object().unwrap().len(), 5);
    assert!(!v.to_string().contains("key"));
}
