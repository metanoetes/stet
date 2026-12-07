// Included into `workers::propose` by `include!`, so the tests are addressable as `workers::propose::<name>`.
//
// A real vault (the app's migrations, a real writer thread); the model is `Scripted`, a `Transport` that answers from
// a queue and records what it was asked. No test opens a socket: the HTTP client is not even compiled without the
// `net` feature.

use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::{json, Value};

use crate::core::models::{HttpRequest, TransportFailure};
use crate::net::HttpResponse;
use crate::store::vault::Vault;
use crate::store::wire::{ModelConfigIn, NewProposalIn, ResolveProposalIn};
use crate::store::Key;
use crate::workers::l2::{append_step, MemKs};

struct Scripted {
    script: Mutex<VecDeque<Result<HttpResponse, ModelError>>>,
    seen: Mutex<Vec<HttpRequest>>,
}

impl Scripted {
    fn new(steps: impl IntoIterator<Item = Result<HttpResponse, ModelError>>) -> Arc<Self> {
        Arc::new(Scripted { script: Mutex::new(steps.into_iter().collect()), seen: Mutex::new(Vec::new()) })
    }

    fn calls(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    fn prompt_text(&self, i: usize) -> String {
        let body: Value = serde_json::from_str(&self.seen.lock().unwrap()[i].body).unwrap();
        body["messages"].as_array().unwrap().iter().map(|m| m["content"].as_str().unwrap().to_string()).collect::<Vec<_>>().join("\n")
    }
}

impl Transport for Scripted {
    fn send(&self, req: &HttpRequest, _timeout: Duration) -> Result<HttpResponse, ModelError> {
        self.seen.lock().unwrap().push(req.clone());
        self.script.lock().unwrap().pop_front().expect("the scripted transport was asked for more answers than the test gave it")
    }
}

fn ollama_ok(text: &str) -> Result<HttpResponse, ModelError> {
    let body = json!({ "model": "llama3.2:latest", "message": { "role": "assistant", "content": text }, "done_reason": "stop", "done": true });
    Ok(HttpResponse { status: 200, body: body.to_string() })
}

const A: &str = "n_aaaa00000001";

struct Harness {
    _dir: tempfile::TempDir,
    vault: Vault,
    path: std::path::PathBuf,
    key: [u8; 32],
    doc_id: String,
}

fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stet.db");
    let key = [0x42u8; 32];
    let vault = Vault::open(&path, Key::from_bytes(key), &MemKs::default(), 100, [0x07; 16]).unwrap();
    let doc_id = vault.default_doc_id().to_string();
    // One paragraph, born by a real change + events write.
    append_step(&vault, 1, 1_000, A, "insert", 13, 0, "the quick fox", Some(("init", None)));
    Harness { _dir: dir, vault, path, key, doc_id }
}

impl Harness {
    fn reader(&self) -> rusqlite::Connection {
        open_reader(&self.path, &Key::from_bytes(self.key)).unwrap()
    }

    fn agent(&self, kind: &str, enabled: bool) {
        self.vault
            .set_model_config(ModelConfigIn {
                config_id: "agent".into(),
                kind: kind.into(),
                base_url: None,
                model_id: if kind == "ollama" { "llama3.2:latest".into() } else { "claude-sonnet-5-5".into() },
                enabled,
                updated_ms: 5,
            })
            .unwrap()
            .blocking_recv()
            .unwrap()
            .unwrap();
    }

    fn env(&self, t: &Arc<Scripted>) -> ProposeEnv {
        let tr: Arc<dyn Transport> = t.clone();
        ProposeEnv::new(self.vault.store_access().unwrap(), tr, Arc::new(|_| None), self.vault.identity().agent_pubkey)
    }

    fn count(&self, table: &str) -> i64 {
        self.reader().query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }

    fn thread(&self, id: &str, ask: &str) {
        self.vault
            .thread_create(id.into(), "m_aaaaaaaaaaaa".into(), self.doc_id.clone(), A.into(), ask.into(), 50)
            .unwrap()
            .blocking_recv()
            .unwrap()
            .unwrap();
    }
}

fn heads(c: char) -> Vec<String> {
    vec![c.to_string().repeat(64)]
}

fn req<'a>(id: &'a str, doc: &'a str, thread: Option<&'a str>, base: &'a [String], before: &'a str) -> ProposeRequest<'a> {
    ProposeRequest { proposal_id: id, doc_id: doc, node_id: A, thread_id: thread, instruction: "make it slower", before_text: before, base_heads: base, context: None, now_ms: 10_000 }
}

// ---------------------------------------------------------------------------- the gate

#[test]
fn an_agent_that_is_off_is_a_verified_no_op() {
    let h = harness();
    let t = Scripted::new([]);
    let base = heads('a');
    let err = request_proposal(&h.env(&t), &req("p_aaaaaaaaaaaa", &h.doc_id, None, &base, "the quick fox")).unwrap_err();
    assert!(matches!(err, ProposeError::Disabled), "{err:?}");
    assert_eq!(t.calls(), 0, "nothing was sent");
    assert_eq!(h.count("proposals"), 0);
}

#[test]
fn a_cloud_provider_with_no_key_never_sends() {
    let h = harness();
    h.agent("anthropic", true);
    let t = Scripted::new([]);
    let base = heads('a');
    let err = request_proposal(&h.env(&t), &req("p_aaaaaaaaaaaa", &h.doc_id, None, &base, "the quick fox")).unwrap_err();
    assert!(matches!(err, ProposeError::MissingKey), "{err:?}");
    assert_eq!(t.calls(), 0);
}

// ---------------------------------------------------------------------------- a proposal exists, and the document is untouched

#[test]
fn a_proposal_is_a_row_and_the_document_is_not_touched() {
    let h = harness();
    h.agent("ollama", true);
    h.thread("t_aaaaaaaaaaaa", "make it slower");
    let t = Scripted::new([ollama_ok("the slow fox")]);
    let base = heads('a');
    let changes_before = h.count("am_changes");
    let events_before = h.count("l1_events");

    let p = request_proposal(&h.env(&t), &req("p_aaaaaaaaaaaa", &h.doc_id, Some("t_aaaaaaaaaaaa"), &base, "the quick fox")).unwrap();

    assert_eq!((p.before_text.as_str(), p.proposed_text.as_str()), ("the quick fox", "the slow fox"));
    assert_eq!((p.resolution.clone(), p.base_heads.clone()), (None, base));
    assert_eq!(p.agent_pubkey, crate::store::wire::hex_encode(&h.vault.identity().agent_pubkey), "the NIP-06 agent child key, not the human's");
    assert_ne!(p.agent_pubkey, crate::store::wire::hex_encode(&h.vault.identity().human_pubkey));
    assert_eq!(h.count("am_changes"), changes_before, "the agent wrote no change");
    assert_eq!(h.count("l1_events"), events_before, "and no event: a proposal is not an edit");
    let sent = t.prompt_text(0);
    assert!(sent.contains("the quick fox") && sent.contains("make it slower"), "the model saw the paragraph and the ask");
}

#[test]
fn a_reply_that_is_not_a_proposal_stores_nothing() {
    let h = harness();
    h.agent("ollama", true);
    let t = Scripted::new([ollama_ok("the quick fox"), ollama_ok("one\n\ntwo"), ollama_ok("   ")]);
    let base = heads('a');
    let env = h.env(&t);
    let r = |id| request_proposal(&env, &req(id, &h.doc_id, None, &base, "the quick fox"));
    assert!(matches!(r("p_aaaaaaaaaaaa"), Err(ProposeError::Reply(ProposalError::NothingToPropose))));
    assert!(matches!(r("p_bbbbbbbbbbbb"), Err(ProposeError::Reply(ProposalError::BadReply(_)))));
    assert!(matches!(r("p_cccccccccccc"), Err(ProposeError::Reply(ProposalError::BadReply(_)))));
    assert_eq!(h.count("proposals"), 0);
}

#[test]
fn a_transport_failure_stores_nothing_and_does_not_leak() {
    let h = harness();
    h.agent("ollama", true);
    let t = Scripted::new([Err(ModelError::Timeout { ms: 60_000 })]);
    let base = heads('a');
    let err = request_proposal(&h.env(&t), &req("p_aaaaaaaaaaaa", &h.doc_id, None, &base, "the quick fox")).unwrap_err();
    assert!(matches!(err, ProposeError::Model(ModelError::Timeout { .. })), "{err:?}");
    assert_eq!(h.count("proposals"), 0);
    let _ = TransportFailure::Connect; // the variant exists; a connect failure is retried once by `net::complete`
}

// ---------------------------------------------------------------------------- recompute

#[test]
fn recompute_creates_a_new_proposal_and_leaves_the_stale_row() {
    let h = harness();
    h.agent("ollama", true);
    h.thread("t_aaaaaaaaaaaa", "make it slower");
    let t = Scripted::new([ollama_ok("the slow fox"), ollama_ok("the slow brown fox")]);
    let env = h.env(&t);
    let base1 = heads('a');
    let first = request_proposal(&env, &req("p_aaaaaaaaaaaa", &h.doc_id, Some("t_aaaaaaaaaaaa"), &base1, "the quick fox")).unwrap();

    // The author kept typing: the paragraph and the heads are different now. Recompute against them.
    let base2 = heads('b');
    let changes_before = h.count("am_changes");
    let second = recompute(
        &env,
        &RecomputeRequest {
            old_proposal_id: "p_aaaaaaaaaaaa",
            new_proposal_id: "p_bbbbbbbbbbbb",
            node_id: A,
            before_text: "the quick brown fox",
            base_heads: &base2,
            context: None,
            now_ms: 20_000,
        },
    )
    .unwrap();

    assert_ne!(second.proposal_id, first.proposal_id, "a NEW proposal");
    assert_eq!(second.base_heads, base2, "fresh base_heads");
    assert_eq!(second.before_text, "the quick brown fox");
    assert_eq!(second.thread_id, first.thread_id);
    assert_eq!(h.count("proposals"), 2, "the stale row is still there");
    let all = proposals::list(&h.reader(), &h.doc_id).unwrap();
    let old = all.iter().find(|p| p.proposal_id == "p_aaaaaaaaaaaa").unwrap();
    assert_eq!(
        (old.base_heads.clone(), old.before_text.clone(), old.proposed_text.clone(), old.resolution.clone()),
        (first.base_heads.clone(), first.before_text.clone(), first.proposed_text.clone(), None),
        "untouched: not rebased, not resolved, not rewritten"
    );
    assert_eq!(old.superseded_by.as_deref(), Some("p_bbbbbbbbbbbb"), "history can say it was recomputed");
    assert_eq!(h.count("am_changes"), changes_before, "recompute does not write the document either");

    // The second call asked the same thing about the NEW text, not the old one.
    let sent = t.prompt_text(1);
    assert!(sent.contains("make it slower") && sent.contains("the quick brown fox"), "{sent}");
}

#[test]
fn a_resolved_proposal_cannot_be_recomputed() {
    let h = harness();
    h.agent("ollama", true);
    let t = Scripted::new([ollama_ok("the slow fox")]);
    let env = h.env(&t);
    let base = heads('a');
    request_proposal(&env, &req("p_aaaaaaaaaaaa", &h.doc_id, None, &base, "the quick fox")).unwrap();
    h.vault
        .proposal_resolve(
            ResolveProposalIn { proposal_id: "p_aaaaaaaaaaaa".into(), resolution: "dismissed".into(), final_text: None, change_hash: None, observed_node_text: None },
            11_000,
        )
        .unwrap()
        .blocking_recv()
        .unwrap()
        .unwrap();
    let err = recompute(
        &env,
        &RecomputeRequest { old_proposal_id: "p_aaaaaaaaaaaa", new_proposal_id: "p_bbbbbbbbbbbb", node_id: A, before_text: "x", base_heads: &base, context: None, now_ms: 1 },
    )
    .unwrap_err();
    assert!(matches!(err, ProposeError::Reply(ProposalError::AlreadyResolved("dismissed"))), "{err:?}");
    assert_eq!(t.calls(), 1, "no second model call");
}

// ---------------------------------------------------------------------------- through the real queue

#[test]
fn a_dismissal_through_the_vault_is_a_layer_two_boundary_and_a_layer_three_fact() {
    let h = harness();
    let created = h
        .vault
        .proposal_create(
            "p_aaaaaaaaaaaa".into(),
            NewProposalIn {
                doc_id: h.doc_id.clone(),
                node_id: A.into(),
                thread_id: None,
                base_heads: heads('a'),
                before_text: "the quick fox".into(),
                proposed_text: "the slow fox".into(),
            },
            10_000,
        )
        .unwrap()
        .blocking_recv()
        .unwrap();
    assert!(created.is_ok());
    let changes_before = h.count("am_changes");
    h.vault
        .proposal_resolve(
            ResolveProposalIn { proposal_id: "p_aaaaaaaaaaaa".into(), resolution: "dismissed".into(), final_text: None, change_hash: None, observed_node_text: None },
            11_000,
        )
        .unwrap()
        .blocking_recv()
        .unwrap()
        .unwrap();
    assert_eq!(h.count("am_changes"), changes_before, "dismiss: no document change");
    let (kind, op): (String, String) = h
        .reader()
        .query_row("SELECT kind, op_type FROM l1_events ORDER BY tx_id DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!((kind.as_str(), op.as_str()), ("proposal_resolved", "dismiss"));
    // Layer 2 closes the open burst on it, with the reason made for exactly this.
    h.vault.run_l2_pass(10_000_000).unwrap();
    let reasons: Vec<String> = h.vault.l2_bursts(&h.doc_id, None, None).unwrap().into_iter().map(|b| b.close_reason).collect();
    assert!(reasons.iter().any(|r| r == "ai_resolution"), "{reasons:?}");
}

#[test]
fn a_refusal_through_the_vault_rolls_back_and_says_refused() {
    let h = harness();
    h.vault
        .proposal_create(
            "p_aaaaaaaaaaaa".into(),
            NewProposalIn { doc_id: h.doc_id.clone(), node_id: A.into(), thread_id: None, base_heads: heads('a'), before_text: "the quick fox".into(), proposed_text: "the slow fox".into() },
            10_000,
        )
        .unwrap()
        .blocking_recv()
        .unwrap()
        .unwrap();
    // An accept that names a change that does not exist.
    let err = h
        .vault
        .proposal_resolve(
            ResolveProposalIn {
                proposal_id: "p_aaaaaaaaaaaa".into(),
                resolution: "accepted".into(),
                final_text: None,
                change_hash: Some("ee".repeat(32)),
                observed_node_text: Some("the quick fox".into()),
            },
            11_000,
        )
        .unwrap()
        .blocking_recv()
        .unwrap()
        .unwrap_err();
    assert_eq!(crate::store::wire::ApiError::from_write(&err).code, "refused", "a refusal is its own code, never the storage badge's");
    let p = proposals::load(&h.reader(), "p_aaaaaaaaaaaa").unwrap().unwrap();
    assert_eq!(p.resolution, None, "still pending");
}
/// The same pin the Layer 3 worker has (`workers::l3::l3_names_the_complete_door_and_never_the_wire`), for the second
/// worker that may call a model: it reaches `net::complete` and `net::DEFAULT_TIMEOUT` — nothing else, and never the
/// wire. `l2_tests::l2_has_zero_network_or_llm_dependency_surface` allowlists this file; this test says how much the
/// allowlist buys.
#[test]
fn propose_names_the_complete_door_and_never_the_wire() {
    let root = ::std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let src = ::std::fs::read_to_string(root.join("workers/propose.rs")).unwrap();
    // Assembled with `concat!` so this scanner does not trip over its own source (the crate-wide scan reads this file).
    let wire_tokens = [
        concat!("std::", "net"),
        concat!("tokio::", "net"),
        concat!("Tcp", "Stream"),
        concat!("Udp", "Socket"),
        concat!("Tcp", "Listener"),
        concat!("ur", "eq"),
        concat!("req", "west"),
        concat!("hy", "per"),
        concat!("Http", "Transport"),
        concat!("http", "://"),
        concat!("https", "://"),
        concat!("Command::", "new"),
        concat!("std::process", "::Command"),
    ];
    for tok in wire_tokens {
        assert!(!src.contains(tok), "workers/propose.rs names {tok}");
    }

    let code: Vec<&str> = src.lines().filter(|l| !l.trim_start().starts_with("//")).collect();
    // Exactly one `crate::net` line, and it imports the port, not an endpoint.
    let net_lines: Vec<&&str> = code.iter().filter(|l| l.contains(concat!("crate::", "net"))).collect();
    assert_eq!(net_lines.len(), 1, "workers/propose.rs: {net_lines:?}");
    assert!(net_lines[0].contains(concat!("Trans", "port")), "{net_lines:?}");

    // The two doors, and no others.
    assert!(code.iter().any(|l| l.contains(concat!("net::", "complete"))), "the worker calls the one door");
    assert!(code.iter().any(|l| l.contains(concat!("net::", "DEFAULT_", "TIMEOUT"))), "the worker uses the shared timeout");
    for other in [concat!("net::", "catalog"), concat!("net::", "test_connection"), concat!("net::", "http")] {
        assert!(!code.iter().any(|l| l.contains(other)), "workers/propose.rs reaches {other}");
    }

    // It holds no Automerge actor and cannot name one: a proposal is a row, never a change.
    for tok in [concat!("Auto", "merge"), concat!("am_", "changes"), concat!("append_", "change")] {
        assert!(!code.iter().any(|l| l.contains(tok)), "workers/propose.rs names {tok}");
    }
}
