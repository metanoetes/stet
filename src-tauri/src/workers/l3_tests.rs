// Included into `workers::l3` via `include!` so tests are addressable as `workers::l3::<name>`.
//
// Every model call here goes through `Scripted`, a `Transport` that answers from a queue and records what it was
// asked. No test opens a socket (the HTTP client is not even compiled without the `net` feature).

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicUsize};
use std::sync::Mutex;

use rusqlite::Connection;
use serde_json::{json, Value};

use crate::core::models::HttpRequest;
use crate::net::HttpResponse;
use crate::store::lineage::lineage_for_node;
use crate::store::vault::Vault;
use crate::store::wire::ModelConfigIn;
use crate::store::{open, Key, WriteQueue};
use crate::workers::l2::{append_step, MemKs};

// ---------------------------------------------------------------------------- the scripted transport

type Hook = Box<dyn Fn(usize) + Send + Sync>;

struct Scripted {
    script: Mutex<VecDeque<Result<HttpResponse, ModelError>>>,
    seen: Mutex<Vec<HttpRequest>>,
    hook: Mutex<Option<Hook>>,
}

impl Scripted {
    fn new(steps: impl IntoIterator<Item = Result<HttpResponse, ModelError>>) -> Arc<Self> {
        Arc::new(Scripted { script: Mutex::new(steps.into_iter().collect()), seen: Mutex::new(Vec::new()), hook: Mutex::new(None) })
    }

    fn push(&self, step: Result<HttpResponse, ModelError>) {
        self.script.lock().unwrap().push_back(step);
    }

    fn calls(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    fn request(&self, i: usize) -> HttpRequest {
        self.seen.lock().unwrap()[i].clone()
    }

    /// The user message of the i-th request (the evidence the model was shown), whatever the provider shape.
    fn prompt_text(&self, i: usize) -> String {
        let body: Value = serde_json::from_str(&self.request(i).body).unwrap();
        body["messages"].as_array().unwrap().iter().map(|m| m["content"].as_str().unwrap().to_string()).collect::<Vec<_>>().join("\n")
    }
}

impl Transport for Scripted {
    fn send(&self, req: &HttpRequest, _timeout: Duration) -> Result<HttpResponse, ModelError> {
        let index = {
            let mut seen = self.seen.lock().unwrap();
            seen.push(req.clone());
            seen.len() - 1
        };
        if let Some(hook) = self.hook.lock().unwrap().as_ref() {
            hook(index);
        }
        self.script.lock().unwrap().pop_front().expect("the scripted transport was asked for more answers than the test gave it")
    }
}

/// An Ollama chat answer whose content is `text`.
fn ollama_ok(text: &str) -> Result<HttpResponse, ModelError> {
    let body = json!({ "model": "llama3.2:latest", "message": { "role": "assistant", "content": text }, "done_reason": "stop", "done": true });
    Ok(HttpResponse { status: 200, body: body.to_string() })
}

fn connect_refused() -> Result<HttpResponse, ModelError> {
    Err(ModelError::Transport { failure: TransportFailure::Connect, message: "connection refused".into() })
}

fn timed_out() -> Result<HttpResponse, ModelError> {
    Err(ModelError::Timeout { ms: 60_000 })
}

/// A reply the parser accepts for the burst of `node` that starts at `tx`.
fn good_reply(node: &str, tx: i64) -> Result<HttpResponse, ModelError> {
    ollama_ok(&json!([node_json(node, tx, "lin_1", "refinement")]).to_string())
}

fn node_json(node: &str, tx: i64, id: &str, classification: &str) -> Value {
    json!({
        "lineage_id": id, "node_id": node, "tx_range": [tx, tx], "classification": classification,
        "before_state": "before", "after_state": "after", "inferred_intent": "tightened it", "ai_involvement": "none"
    })
}

const A: &str = "n_aaaa00000001";
const B: &str = "n_bbbb00000002";
const C: &str = "n_cccc00000003";

// ---------------------------------------------------------------------------- the harness

struct Harness {
    _dir: tempfile::TempDir,
    vault: Vault,
    path: std::path::PathBuf,
    key: [u8; 32],
    doc_id: String,
}

/// A real vault with the first `n` (1..=3) of three paragraphs edited, and their Layer 2 bursts closed:
/// A (tx 1), B (tx 2, high-friction), C (tx 3). Written through `append_events`, so the rows are the app's own.
fn harness(n: usize) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stet.db");
    let key = [0x42u8; 32];
    let ks = MemKs::default();
    let vault = Vault::open(&path, Key::from_bytes(key), &ks, 100, [0x07; 16]).unwrap();
    let doc_id = vault.default_doc_id().to_string();
    let steps: [(&str, &str, i64, i64, &str); 3] = [
        (A, "insert", 20, 0, "first paragraph text"),
        (B, "replace", 50, 30, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
        (C, "insert", 10, 0, "third text"),
    ];
    for (i, (node, op, ins, del, text)) in steps.iter().take(n).enumerate() {
        append_step(&vault, i as i64 + 1, 1_000 + 500 * i as i64, node, op, *ins, *del, text, Some(("init", None)));
    }
    assert_eq!(vault.run_l2_pass(1_000_000).unwrap(), n, "every paragraph's burst closes");
    Harness { _dir: dir, vault, path, key, doc_id }
}

impl Harness {
    fn reader(&self) -> Connection {
        open_reader(&self.path, &Key::from_bytes(self.key)).unwrap()
    }

    fn enable(&self, enabled: bool) {
        self.set_config("ollama", None, "llama3.2:latest", enabled);
    }

    fn set_config(&self, kind: &str, base_url: Option<&str>, model_id: &str, enabled: bool) {
        self.vault
            .set_model_config(ModelConfigIn {
                config_id: "background".into(),
                kind: kind.into(),
                base_url: base_url.map(str::to_string),
                model_id: model_id.into(),
                enabled,
                updated_ms: 5,
            })
            .unwrap()
            .blocking_recv()
            .unwrap()
            .unwrap();
    }

    fn env(&self, transport: &Arc<Scripted>, config: L3Config) -> L3Env {
        self.env_with_keys(transport, config, Arc::new(|_| None))
    }

    fn env_with_keys(&self, transport: &Arc<Scripted>, config: L3Config, keys: KeyFn) -> L3Env {
        let t: Arc<dyn Transport> = transport.clone();
        L3Env::new(self.vault.store_access().unwrap(), t, keys, config)
    }

    fn count(&self, table: &str) -> i64 {
        self.reader().query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }

    fn commit_seq(&self) -> i64 {
        self.reader().query_row("SELECT v FROM store_meta WHERE k = 'commit_seq'", [], |r| r.get(0)).unwrap()
    }

    /// `(tx_first, state, attempts)` for every job, by `tx_first`.
    fn jobs(&self) -> Vec<(i64, String, i64)> {
        let conn = self.reader();
        let mut stmt = conn.prepare("SELECT tx_first, state, attempts FROM l3_jobs ORDER BY tx_first").unwrap();
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    }

    fn last_error(&self, tx_first: i64) -> Option<String> {
        self.reader().query_row("SELECT last_error FROM l3_jobs WHERE tx_first = ?1", [tx_first], |r| r.get(0)).unwrap()
    }

    /// A second, writable connection, for the schema change B2's migration will make. Used only while the vault's
    /// own writer is idle.
    fn side_writer(&self) -> Connection {
        open(&self.path, &Key::from_bytes(self.key)).unwrap()
    }
}

fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !cond() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ---------------------------------------------------------------------------- the happy path and its order

#[test]
fn one_pass_enqueues_runs_and_writes_lineage_high_friction_first() {
    let h = harness(3);
    h.enable(true);
    let before = h.reader();
    assert!(!crate::store::lineage::docs_have_taste_scope(&before).unwrap(), "B1 adds no taste column: the exclusion gate is inert");
    drop(before);
    assert_eq!((h.count("l3_jobs"), h.count("l3_lineage")), (0, 0));

    // B (tx 2) is high-friction, so it is asked first; then A (tx 1), then C (tx 3).
    let t = Scripted::new([good_reply(B, 2), good_reply(A, 1), good_reply(C, 3)]);
    let env = h.env(&t, L3Config::default());
    let report = run_pass(&env, 777).unwrap();

    assert_eq!(report, PassReport { enqueued: 3, done: 3, lineage_rows: 3, ..PassReport::default() });
    assert_eq!(t.calls(), 3, "a good first reply costs exactly one call");
    for (i, (node, text)) in [(B, "bbbbbbbb"), (A, "first paragraph text"), (C, "third text")].into_iter().enumerate() {
        let sent = t.prompt_text(i);
        assert!(sent.contains(node), "request {i} should be about {node}");
        assert!(sent.contains(text), "request {i} must carry the Layer 1 text, not just counts");
    }
    assert_eq!(h.jobs(), vec![(1, "done".into(), 1), (2, "done".into(), 1), (3, "done".into(), 1)]);

    let conn = h.reader();
    let rows: Vec<(String, String, i64, i64, String, String, String, String, String, i64)> = conn
        .prepare("SELECT lineage_id, node_id, tx_first, tx_last, classification, before_state, after_state, inferred_intent, model_id, created_ms FROM l3_lineage ORDER BY tx_first")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0], ("lin_1_1_1".into(), A.into(), 1, 1, "refinement".into(), "before".into(), "after".into(), "tightened it".into(), "llama3.2:latest".into(), 777));
    assert_eq!(rows.iter().map(|r| r.1.as_str()).collect::<Vec<_>>(), [A, B, C]);
    assert!(rows.iter().all(|r| r.0.starts_with("lin_") && r.0.len() > 4), "ids are minted per job, not taken from the model's `lin_1`");
    assert_eq!(rows.iter().map(|r| &r.0).collect::<std::collections::HashSet<_>>().len(), 3, "three replies that all said lin_1 still get distinct primary keys");
    assert!(h.jobs().iter().all(|j| h.last_error(j.0).is_none()));
}

#[test]
fn a_second_pass_over_done_jobs_does_nothing_at_all() {
    let h = harness(2);
    h.enable(true);
    let t = Scripted::new([good_reply(B, 2), good_reply(A, 1)]);
    let env = h.env(&t, L3Config::default());
    assert_eq!(run_pass(&env, 1).unwrap().done, 2);

    let (seq, lineage, jobs) = (h.commit_seq(), h.count("l3_lineage"), h.jobs());
    let again = run_pass(&env, 2).unwrap();
    assert_eq!(again, PassReport::default(), "nothing enqueued, nothing run, nothing skipped");
    assert_eq!(t.calls(), 2, "no model call for a done job");
    assert_eq!((h.commit_seq(), h.count("l3_lineage"), h.jobs()), (seq, lineage, jobs), "no write, no row changed, commit_seq did not move");
}

#[test]
fn job_state_is_running_during_the_model_call_and_the_writer_is_free() {
    let h = harness(1);
    h.enable(true);
    let t = Scripted::new([good_reply(A, 1)]);
    let (path, key) = (h.path.clone(), h.key);
    let writer = h.vault.store_access().unwrap().writer;
    let observed: Arc<Mutex<Vec<(String, i64, bool)>>> = Arc::default();
    let obs = Arc::clone(&observed);
    *t.hook.lock().unwrap() = Some(Box::new(move |_| {
        let conn = open_reader(&path, &Key::from_bytes(key)).unwrap();
        let (state, attempts): (String, i64) =
            conn.query_row("SELECT state, attempts FROM l3_jobs", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        // If a write transaction were held across the call, this unrelated write could not commit.
        let mut rx = writer.enqueue(Box::new(|_tx| Ok(())));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let committed = loop {
            match rx.try_recv() {
                Ok(r) => break r.is_ok(),
                Err(_) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break false,
            }
        };
        obs.lock().unwrap().push((state, attempts, committed));
    }));

    let env = h.env(&t, L3Config::default());
    assert_eq!(run_pass(&env, 1).unwrap().done, 1);
    assert_eq!(*observed.lock().unwrap(), vec![("running".to_string(), 0, true)]);
    assert_eq!(h.jobs(), vec![(1, "done".into(), 1)]);
}

// ---------------------------------------------------------------------------- malformed replies

#[test]
fn a_malformed_reply_retries_once_with_the_error_appended_then_fails_with_the_real_error() {
    let h = harness(1);
    h.enable(true);
    let t = Scripted::new([ollama_ok("I think this paragraph was tightened."), ollama_ok(&json!([node_json(A, 1, "lin_1", "polish")]).to_string())]);
    let env = h.env(&t, L3Config::default());
    let report = run_pass(&env, 1).unwrap();

    assert_eq!(report, PassReport { enqueued: 1, failed: 1, ..PassReport::default() });
    assert_eq!(t.calls(), 2, "exactly one retry, not two");
    assert!(!t.prompt_text(0).contains("Your previous reply was rejected"));
    let retry = t.prompt_text(1);
    assert!(retry.contains("Your previous reply was rejected"), "{retry}");
    assert!(retry.contains("no JSON array of lineage objects"), "the retry names what was wrong with the first reply");

    assert_eq!(h.jobs(), vec![(1, "failed".into(), 1)], "one job attempt, though two model calls");
    let err = h.last_error(1).unwrap();
    assert!(err.contains("malformed reply after one retry") && err.contains("unknown classification \"polish\""), "{err}");
    assert_eq!(h.count("l3_lineage"), 0, "no fabricated rows");
}

#[test]
fn the_second_attempts_valid_nodes_are_written_and_the_refused_ones_are_named_in_last_error() {
    let h = harness(1);
    h.enable(true);
    let second = json!([node_json(A, 1, "lin_1", "refinement"), node_json(A, 1, "lin_2", "polish"), node_json("n_ffff0000ffff", 1, "lin_3", "tone_shift")]);
    let t = Scripted::new([ollama_ok("not json at all"), ollama_ok(&second.to_string())]);
    let env = h.env(&t, L3Config::default());
    let report = run_pass(&env, 1).unwrap();

    assert_eq!((report.done, report.failed, report.lineage_rows), (1, 0, 1));
    assert_eq!(h.jobs(), vec![(1, "done".into(), 1)]);
    assert_eq!(h.count("l3_lineage"), 1, "only the valid node is stored");
    let note = h.last_error(1).expect("a partial result is never silent");
    assert!(note.starts_with("partial: 1 node(s) kept"), "{note}");
    assert!(note.contains("unknown classification \"polish\"") && note.contains("n_ffff0000ffff"), "both refusals are named: {note}");
}

#[test]
fn a_partly_valid_first_reply_is_still_retried_rather_than_silently_trimmed() {
    let h = harness(1);
    h.enable(true);
    let first = json!([node_json(A, 1, "lin_1", "refinement"), node_json(A, 1, "lin_2", "polish")]);
    let t = Scripted::new([ollama_ok(&first.to_string()), good_reply(A, 1)]);
    let env = h.env(&t, L3Config::default());
    assert_eq!(run_pass(&env, 1).unwrap().done, 1);
    assert_eq!(t.calls(), 2);
    assert!(t.prompt_text(1).contains("unknown classification"));
    assert_eq!(h.last_error(1), None, "the clean second reply leaves no note");
    assert_eq!(h.count("l3_lineage"), 1);
}

#[test]
fn a_truncated_reply_is_a_failed_job_not_a_salvaged_one() {
    let h = harness(1);
    h.enable(true);
    let cut = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../contract/fixtures/lineage/truncated.txt")).unwrap();
    let t = Scripted::new([ollama_ok(&cut), ollama_ok(&cut)]);
    let env = h.env(&t, L3Config::default());
    run_pass(&env, 1).unwrap();
    assert_eq!(h.jobs(), vec![(1, "failed".into(), 1)]);
    assert!(h.last_error(1).unwrap().contains("cut off"), "{:?}", h.last_error(1));
    assert_eq!(h.count("l3_lineage"), 0);
}

// ---------------------------------------------------------------------------- whose fault a failure is

#[test]
fn a_timeout_fails_the_job_is_never_retried_in_place_and_goes_permanent_after_three_attempts() {
    let h = harness(1);
    h.enable(true);
    let t = Scripted::new([timed_out()]);
    let env = h.env(&t, L3Config::default());

    let r1 = run_pass(&env, 1).unwrap();
    assert_eq!((r1.failed, r1.done), (1, 0));
    assert!(r1.stopped.as_deref().unwrap().contains("did not finish"), "a timeout also ends the pass: {r1:?}");
    assert_eq!(t.calls(), 1, "a timeout is never retried within the pass");
    assert_eq!(h.jobs(), vec![(1, "failed".into(), 1)]);
    assert!(h.last_error(1).unwrap().contains("did not finish within 60000 ms"));

    // Retry-eligible: failed with attempts < 3 is picked up again on the next pass.
    t.push(timed_out());
    run_pass(&env, 2).unwrap();
    assert_eq!((t.calls(), h.jobs()), (2, vec![(1, "failed".into(), 2)]));
    t.push(timed_out());
    run_pass(&env, 3).unwrap();
    assert_eq!((t.calls(), h.jobs()), (3, vec![(1, "failed".into(), 3)]));

    // Permanent: attempts == max, so no further pass touches it (the empty script would panic if it were asked).
    let seq = h.commit_seq();
    assert_eq!(run_pass(&env, 4).unwrap(), PassReport::default());
    assert_eq!((t.calls(), h.commit_seq()), (3, seq));
    assert!(h.last_error(1).unwrap().contains("did not finish"));
}

#[test]
fn a_failed_job_that_succeeds_on_a_later_pass_ends_done_with_its_attempts_counted() {
    let h = harness(1);
    h.enable(true);
    let t = Scripted::new([timed_out(), good_reply(A, 1)]);
    let env = h.env(&t, L3Config::default());
    run_pass(&env, 1).unwrap();
    assert_eq!(h.jobs(), vec![(1, "failed".into(), 1)]);
    let report = run_pass(&env, 2).unwrap();
    assert_eq!((report.done, report.lineage_rows), (1, 1));
    assert_eq!(h.jobs(), vec![(1, "done".into(), 2)]);
    assert_eq!(h.last_error(1), None, "a later success clears the old error");
}

#[test]
fn an_unreachable_provider_requeues_without_charging_an_attempt_and_stops_the_pass() {
    let h = harness(3);
    h.enable(true);
    // `complete` itself retries a connection failure once, so a dead endpoint consumes two scripted answers.
    let t = Scripted::new([connect_refused(), connect_refused()]);
    let env = h.env(&t, L3Config::default());
    let report = run_pass(&env, 1).unwrap();

    assert_eq!((report.enqueued, report.done, report.failed, report.requeued), (3, 0, 0, 1));
    assert!(report.stopped.as_deref().unwrap().contains("could not reach"), "{report:?}");
    assert_eq!(t.calls(), 2, "the pass stopped at the first job: three jobs did not each pay for a dead endpoint");
    assert_eq!(h.jobs(), vec![(1, "queued".into(), 0), (2, "queued".into(), 0), (3, "queued".into(), 0)]);
    assert!(h.last_error(2).unwrap().contains("could not reach"), "the job that hit it says so");

    // The provider comes back: everything completes, each job charged exactly its one real attempt.
    t.push(good_reply(B, 2));
    t.push(good_reply(A, 1));
    t.push(good_reply(C, 3));
    let report = run_pass(&env, 2).unwrap();
    assert_eq!((report.done, report.requeued), (3, 0));
    assert_eq!(h.jobs(), vec![(1, "done".into(), 1), (2, "done".into(), 1), (3, "done".into(), 1)]);
    assert_eq!(h.last_error(2), None);
}

#[test]
fn an_error_object_inside_a_200_is_the_providers_problem_not_the_jobs() {
    let h = harness(1);
    h.enable(true);
    let model_not_found = Ok(HttpResponse { status: 200, body: json!({ "error": "model \"llama3.2:latest\" not found, try pulling it first" }).to_string() });
    let t = Scripted::new([model_not_found]);
    let env = h.env(&t, L3Config::default());
    let report = run_pass(&env, 1).unwrap();
    assert_eq!((report.requeued, report.failed), (1, 0));
    assert_eq!(h.jobs(), vec![(1, "queued".into(), 0)]);
    assert!(h.last_error(1).unwrap().contains("not found"));
}

#[test]
fn a_provider_answer_about_this_request_charges_the_job_and_lets_the_pass_continue() {
    let h = harness(2);
    h.enable(true);
    let too_long = Ok(HttpResponse { status: 413, body: json!({ "error": "request too large" }).to_string() });
    let t = Scripted::new([too_long, good_reply(A, 1)]);
    let env = h.env(&t, L3Config::default());
    let report = run_pass(&env, 1).unwrap();
    assert_eq!((report.failed, report.done, report.requeued), (1, 1, 0));
    assert_eq!(h.jobs(), vec![(1, "done".into(), 1), (2, "failed".into(), 1)]);
}

#[test]
fn a_job_whose_burst_vanished_fails_with_the_reason_and_asks_no_model() {
    let h = harness(1);
    h.enable(true);
    // A job for a range `l2_bursts` does not have (as after a rebuild that changed boundaries).
    let doc = h.doc_id.clone();
    let writer = h.vault.store_access().unwrap().writer;
    let ack = writer.enqueue(Box::new(move |tx| {
        tx.execute("INSERT INTO l3_jobs (doc_id, tx_first, tx_last) VALUES (?1, 90, 95)", [&doc])?;
        Ok(())
    }));
    ack.blocking_recv().unwrap().unwrap();
    let t = Scripted::new([good_reply(A, 1)]);
    let env = h.env(&t, L3Config::default());
    let report = run_pass(&env, 1).unwrap();
    assert_eq!((report.done, report.failed), (1, 1));
    assert_eq!(t.calls(), 1, "only the real burst was sent to the model");
    assert!(h.last_error(90).unwrap().contains("no longer in l2_bursts"));
}

#[test]
fn no_key_ever_reaches_a_job_row_even_when_the_provider_echoes_it() {
    const SECRET: &str = "sk-test-9f8e7d6c5b4a-NOT-A-REAL-KEY";
    let h = harness(1);
    let base = concat!("https", "://", "models.example.invalid", "/v1");
    h.set_config("openai-compatible", Some(base), "some-model", true);
    let echo = Ok(HttpResponse { status: 401, body: json!({ "error": { "message": format!("Incorrect API key provided: {SECRET}") } }).to_string() });
    let t = Scripted::new([echo]);
    let keys: KeyFn = Arc::new(|_| Some(Zeroizing::new(SECRET.to_string())));
    let env = h.env_with_keys(&t, L3Config::default(), keys);
    let report = run_pass(&env, 1).unwrap();

    assert!(t.request(0).header("authorization").unwrap().contains(SECRET), "the key really was sent, so the absence below means something");
    assert_eq!(report.requeued, 1, "a rejected key is the provider's verdict, not the job's");
    let err = h.last_error(1).unwrap();
    assert!(err.contains("401") && !err.contains(SECRET), "{err}");
    assert!(!format!("{report:?}").contains(SECRET));
    let conn = h.reader();
    let any: i64 = conn
        .query_row("SELECT count(*) FROM l3_jobs WHERE last_error LIKE ?1", [format!("%{SECRET}%")], |r| r.get(0))
        .unwrap();
    assert_eq!(any, 0);
}

// ---------------------------------------------------------------------------- off by default, and excluded

#[test]
fn a_disabled_provider_is_a_verified_no_op() {
    let h = harness(3);
    // First-launch state: the migration seeded `enabled = 0`; nothing has been switched on.
    let asked_for_a_key = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&asked_for_a_key);
    let keys: KeyFn = Arc::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        None
    });
    let t = Scripted::new([]);
    let env = h.env_with_keys(&t, L3Config::default(), keys);

    let tables = ["l3_jobs", "l3_lineage", "l2_bursts", "l1_events", "model_configs", "nodes"];
    let counts = || tables.map(|t| h.count(t));
    let before = (counts(), h.commit_seq());
    assert_eq!(before.0[0..2], [0, 0]);
    assert!(before.0[2] == 3, "there is real work waiting: three closed bursts");

    let report = run_pass(&env, 123).unwrap();
    assert_eq!(report, PassReport { skipped: Some(SkipReason::Disabled), ..PassReport::default() });
    assert_eq!(t.calls(), 0, "no model contacted");
    assert_eq!(asked_for_a_key.load(Ordering::SeqCst), 0, "the keychain is not even consulted while disabled");
    assert_eq!((counts(), h.commit_seq()), before, "zero rows changed, zero commits made");

    // Not a broken harness: the very same environment does the work once the author turns the model on.
    h.enable(true);
    t.push(good_reply(B, 2));
    t.push(good_reply(A, 1));
    t.push(good_reply(C, 3));
    assert_eq!(run_pass(&env, 124).unwrap().done, 3);
    assert_eq!(asked_for_a_key.load(Ordering::SeqCst), 1, "one key lookup per pass, only once enabled");

    // And off again: stops again, leaving what was written alone.
    h.enable(false);
    let after = (counts(), h.commit_seq());
    assert_eq!(run_pass(&env, 125).unwrap().skipped, Some(SkipReason::Disabled));
    assert_eq!((counts(), h.commit_seq()), after);
}

#[test]
fn a_provider_that_needs_a_key_and_has_none_changes_nothing() {
    let h = harness(2);
    let base = concat!("https", "://", "models.example.invalid", "/v1");
    h.set_config("openai-compatible", Some(base), "some-model", true);
    let t = Scripted::new([]);
    let env = h.env(&t, L3Config::default()); // the key closure answers None
    let before = (h.count("l3_jobs"), h.commit_seq());
    let report = run_pass(&env, 1).unwrap();
    assert_eq!(report.skipped, Some(SkipReason::MissingKey));
    assert_eq!((t.calls(), h.count("l3_jobs"), h.commit_seq()), (0, before.0, before.1));
}

#[test]
fn an_excluded_document_gets_no_jobs_and_no_lineage_and_is_never_sent() {
    let h = harness(3);
    h.enable(true);
    // B2's migration adds this column; simulated here with the shape the Phase 1 test proved ALTER-able.
    let side = h.side_writer();
    side.execute_batch("ALTER TABLE docs ADD COLUMN taste_scope TEXT NOT NULL DEFAULT 'global' CHECK (taste_scope IN ('global','document_only','excluded'))").unwrap();
    side.execute("UPDATE docs SET taste_scope = 'excluded' WHERE doc_id = ?1", [&h.doc_id]).unwrap();
    assert!(crate::store::lineage::docs_have_taste_scope(&h.reader()).unwrap());

    let t = Scripted::new([]);
    let env = h.env(&t, L3Config::default());
    let seq = h.commit_seq();
    let report = run_pass(&env, 1).unwrap();
    assert_eq!(report, PassReport::default());
    assert_eq!((h.count("l3_jobs"), h.count("l3_lineage"), t.calls(), h.commit_seq()), (0, 0, 0, seq), "no job row at all");

    // `document_only` is a profile scope, not an extraction ban: it extracts.
    side.execute("UPDATE docs SET taste_scope = 'document_only' WHERE doc_id = ?1", [&h.doc_id]).unwrap();
    t.push(good_reply(B, 2));
    t.push(good_reply(A, 1));
    t.push(good_reply(C, 3));
    assert_eq!(run_pass(&env, 2).unwrap().done, 3);
}

#[test]
fn excluding_a_document_after_jobs_exist_stops_extraction_without_touching_them() {
    let h = harness(2);
    h.enable(true);
    // Jobs get created, then the provider is down, so they sit `queued`.
    let t = Scripted::new([connect_refused(), connect_refused()]);
    let env = h.env(&t, L3Config::default());
    run_pass(&env, 1).unwrap();
    assert_eq!(h.jobs(), vec![(1, "queued".into(), 0), (2, "queued".into(), 0)]);

    let side = h.side_writer();
    side.execute_batch("ALTER TABLE docs ADD COLUMN taste_scope TEXT NOT NULL DEFAULT 'global'").unwrap();
    side.execute("UPDATE docs SET taste_scope = 'excluded' WHERE doc_id = ?1", [&h.doc_id]).unwrap();
    let calls = t.calls();
    let report = run_pass(&env, 2).unwrap();
    assert_eq!((report, t.calls()), (PassReport::default(), calls), "an excluded document's text is never sent");
    assert_eq!(h.jobs(), vec![(1, "queued".into(), 0), (2, "queued".into(), 0)]);

    side.execute("UPDATE docs SET taste_scope = 'global' WHERE doc_id = ?1", [&h.doc_id]).unwrap();
    t.push(good_reply(B, 2));
    t.push(good_reply(A, 1));
    assert_eq!(run_pass(&env, 3).unwrap().done, 2, "un-excluding resumes where it left off");
}

// ---------------------------------------------------------------------------- bounded work and recovery

#[test]
fn max_jobs_per_pass_bounds_both_enqueueing_and_running_and_high_friction_goes_first() {
    let h = harness(3);
    h.enable(true);
    let t = Scripted::new([good_reply(B, 2), good_reply(A, 1)]);
    let env = h.env(&t, L3Config { max_jobs_per_pass: 2, ..L3Config::default() });

    let r1 = run_pass(&env, 1).unwrap();
    assert_eq!((r1.enqueued, r1.done), (2, 2));
    assert_eq!(h.jobs(), vec![(1, "done".into(), 1), (2, "done".into(), 1)], "C was not even enqueued yet: A and B (high-friction) first");

    t.push(good_reply(C, 3));
    let r2 = run_pass(&env, 2).unwrap();
    assert_eq!((r2.enqueued, r2.done), (1, 1));
    assert_eq!(run_pass(&env, 3).unwrap(), PassReport::default());
    assert_eq!(t.calls(), 3);
}

#[test]
fn a_running_row_left_by_a_crash_is_recovered_charging_the_interrupted_attempt() {
    let h = harness(2);
    h.enable(true);
    let t = Scripted::new([]);
    let env = h.env(&t, L3Config::default());

    let seq = h.commit_seq();
    assert_eq!(recover_interrupted(&env).unwrap(), 0);
    assert_eq!(h.commit_seq(), seq, "nothing to recover means nothing written");

    let doc = h.doc_id.clone();
    let ack = env.access.writer.enqueue(Box::new(move |tx| {
        tx.execute("INSERT INTO l3_jobs (doc_id, tx_first, tx_last, state, attempts) VALUES (?1, 1, 1, 'running', 0)", [&doc])?;
        tx.execute("INSERT INTO l3_jobs (doc_id, tx_first, tx_last, state, attempts) VALUES (?1, 2, 2, 'running', 2)", [&doc])?;
        Ok(())
    }));
    ack.blocking_recv().unwrap().unwrap();
    assert_eq!(recover_interrupted(&env).unwrap(), 2);
    assert_eq!(h.jobs(), vec![(1, "queued".into(), 1), (2, "failed".into(), 3)], "a job that always crashes the app cannot loop forever");
    assert!(h.last_error(2).unwrap().contains("interrupted"));
}

#[test]
fn a_pass_is_due_only_after_min_interval_and_a_backwards_clock_cannot_wedge_it() {
    assert!(pass_is_due(None, 0, 15_000));
    assert!(!pass_is_due(Some(1_000), 15_999, 15_000));
    assert!(pass_is_due(Some(1_000), 16_000, 15_000));
    assert!(pass_is_due(Some(50_000), 10, 15_000), "clock went backwards");
    assert!(pass_is_due(Some(5), 5, 0));
}

#[test]
fn the_worker_thread_runs_passes_but_never_sooner_than_min_interval() {
    let h = harness(1);
    h.enable(true);
    let t = Scripted::new([good_reply(A, 1)]);
    let now = Arc::new(AtomicI64::new(1_000));
    let clock_now = Arc::clone(&now);
    let config = L3Config { min_interval_ms: 10_000, ..L3Config::default() };
    let worker = L3Worker::spawn(h.env(&t, config), Duration::from_millis(15), Arc::new(move || clock_now.load(Ordering::SeqCst)));

    wait_until("the first pass to finish the job", || h.jobs() == vec![(1, "done".into(), 1)]);

    // A second paragraph is edited and its burst closes; the worker is woken but the interval has not elapsed.
    append_step(&h.vault, 2, 500_000, "n_dddd00000004", "insert", 12, 0, "fourth text.", Some(("init", None)));
    assert_eq!(h.vault.run_l2_pass(2_000_000).unwrap(), 1);
    t.push(good_reply("n_dddd00000004", 2));
    worker.wake();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!((h.count("l3_jobs"), t.calls()), (1, 1), "a wake inside min_interval does not start a pass");

    now.store(11_500, Ordering::SeqCst);
    wait_until("the second pass to run once the interval elapsed", || h.jobs().len() == 2 && h.jobs()[1].1 == "done");
    assert_eq!(t.calls(), 2);
    worker.shutdown();
}

#[test]
fn shutting_the_worker_down_with_a_disabled_model_is_prompt_and_silent() {
    let h = harness(1);
    let t = Scripted::new([]);
    let worker = L3Worker::spawn(h.env(&t, L3Config::default()), Duration::from_millis(15), Arc::new(|| 1));
    std::thread::sleep(Duration::from_millis(60));
    let started = std::time::Instant::now();
    worker.shutdown();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!((h.count("l3_jobs"), t.calls()), (0, 0));
}

// ---------------------------------------------------------------------------- reading it back (Ghost View)

#[test]
fn ghost_view_query_returns_a_nodes_lineage_and_walks_split_and_merge_ancestry() {
    let h = harness(3);
    h.enable(true);
    let t = Scripted::new([good_reply(B, 2), good_reply(A, 1), good_reply(C, 3)]);
    run_pass(&h.env(&t, L3Config::default()), 9).unwrap();

    let conn = h.reader();
    let own = lineage_for_node(&conn, &h.doc_id, B).unwrap();
    assert_eq!(own.len(), 1);
    assert_eq!((own[0].node_id.as_str(), own[0].tx_first, own[0].classification.as_str(), own[0].model_id.as_str()), (B, 2, "refinement", "llama3.2:latest"));

    // D is born by splitting B: its Ghost View includes B's history, but B's does not include D's.
    append_step(&h.vault, 4, 600_000, "n_dddd00000004", "insert", 4, 0, "tail", Some(("split", Some(B))));
    let split_child = lineage_for_node(&h.reader(), &h.doc_id, "n_dddd00000004").unwrap();
    assert_eq!(split_child.iter().map(|l| l.node_id.as_str()).collect::<Vec<_>>(), [B], "a split child inherits the parent's lineage");
    assert_eq!(lineage_for_node(&h.reader(), &h.doc_id, B).unwrap().len(), 1);

    // C is merged into B (the shape `nodes` records for a merge): B's Ghost View now carries C's history too,
    // oldest first (C's burst is tx 3, B's is tx 2, so B's own row leads).
    let side = h.side_writer();
    side.execute("UPDATE nodes SET end_kind = 'merged', end_tx = 4, merged_into = ?1 WHERE node_id = ?2", [B, C]).unwrap();
    let merged = lineage_for_node(&h.reader(), &h.doc_id, B).unwrap();
    assert_eq!(merged.iter().map(|l| (l.node_id.as_str(), l.tx_last)).collect::<Vec<_>>(), [(B, 2), (C, 3)]);
    // ... and the split child sees both through B.
    assert_eq!(lineage_for_node(&h.reader(), &h.doc_id, "n_dddd00000004").unwrap().len(), 2);
    // The merged-away node still shows only its own.
    assert_eq!(lineage_for_node(&h.reader(), &h.doc_id, C).unwrap().len(), 1);

    // Another document's rows never leak in, and an unrelated paragraph sees only its own.
    assert!(lineage_for_node(&h.reader(), &"0".repeat(32), B).unwrap().is_empty());
    assert_eq!(lineage_for_node(&h.reader(), &h.doc_id, A).unwrap().iter().map(|l| l.node_id.as_str()).collect::<Vec<_>>(), [A]);
}

#[test]
fn raw_queue_can_be_driven_without_a_vault() {
    // The worker needs only a path, a key and a `WriteHandle`: prove that against a bare queue, no `Vault`.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bare.db");
    let key = Key::from_bytes([0x11; 32]);
    let queue = WriteQueue::spawn(open(&path, &key).unwrap());
    let access = StoreAccess { path: path.clone(), key: Key::from_bytes([0x11; 32]), writer: queue.handle().unwrap() };
    let t = Scripted::new([]);
    let env = L3Env::new(access, t.clone(), Arc::new(|_| None), L3Config::default());
    // Seeded migration state: the background slot exists and is disabled, so this is the first-launch no-op.
    assert_eq!(run_pass(&env, 1).unwrap().skipped, Some(SkipReason::Disabled));
    assert_eq!(t.calls(), 0);
}

// ---------------------------------------------------------------------------- the zero-network proof

#[test]
fn l3_names_the_complete_door_and_never_the_wire() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let read = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap();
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
    let door = concat!("net::", "complete");
    let other_net_calls = [concat!("net::", "catalog"), concat!("net::", "test_connection"), concat!("net::", "http")];

    // workers/l3.rs: may reach the model through exactly `complete` (and name the `Transport` port), nothing else.
    let l3 = read("workers/l3.rs");
    for tok in wire_tokens {
        assert!(!l3.contains(tok), "workers/l3.rs names {tok}");
    }
    let code: Vec<&str> = l3.lines().filter(|l| !l.trim_start().starts_with("//")).collect();
    let net_lines: Vec<&str> = code.iter().copied().filter(|l| l.contains(concat!("crate::", "net"))).collect();
    assert_eq!(net_lines, [format!("use crate::{}::{{complete, Transport}};", "net")], "the only `crate::net` the worker may name");
    assert!(code.iter().any(|l| l.contains("complete(")), "the worker calls the one door");
    for tok in other_net_calls {
        assert!(!code.iter().any(|l| l.contains(tok)), "workers/l3.rs reaches {tok}");
    }
    assert!(door.ends_with("complete"));

    // The pure and persistence halves cannot reach the network at all, nor read a clock.
    for rel in ["core/lineage.rs", "store/lineage.rs"] {
        let src = read(rel);
        for tok in wire_tokens {
            assert!(!src.contains(tok), "{rel} names {tok}");
        }
        let code: String = src.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
        assert!(!code.contains(concat!("crate::", "net")), "{rel} reaches the net module");
        for clock in [concat!("System", "Time"), concat!("Instant::", "now")] {
            assert!(!code.contains(clock), "{rel} reads a clock ({clock})");
        }
    }
    let pure = read("core/lineage.rs");
    for dep in [concat!("crate::", "store"), "rusqlite", "tauri", concat!("rand", "::")] {
        assert!(!pure.lines().filter(|l| !l.trim_start().starts_with("//")).any(|l| l.contains(dep)), "core/lineage.rs is pure but names {dep}");
    }

    // The worker's own dependency list: nothing that could open a connection.
    for line in l3.lines().filter(|l| l.trim_start().starts_with("use ")) {
        assert!(!line.contains(concat!("std::", "net")) && !line.contains("process"), "{line}");
    }
}
