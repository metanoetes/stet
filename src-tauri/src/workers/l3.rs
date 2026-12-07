//! Layer 3 worker (`SPEC.md` §4 Layer 3): closed Layer 2 bursts in, semantic lineage nodes out.
//!
//! Same shape as `workers::l2`: a plain OS thread (`std::thread` + `mpsc::Receiver::recv_timeout`, no async
//! runtime), reads over a `query_only` reader (`store::open_reader`), writes as short jobs on the `WriteQueue`
//! through a `WriteHandle`. **No write transaction is ever open across the model call**: a job is marked `running`
//! in one transaction, the model is called with no transaction anywhere, and the result lands in a second one.
//!
//! The one thing this worker can do that no other can is call a model, and it does so through exactly one door,
//! `crate::net::complete`, with a `Transport` injected by the caller (the real client in the desktop runtime, a
//! script in tests). It names no HTTP client, no socket and no URL; the test
//! `l3_names_the_complete_door_and_never_the_wire` pins that.
//!
//! ## What a pass does
//!
//! 1. **Gate.** Unless the Background slot is `enabled`, valid, and (for providers that need one) has a key in the
//!    keychain, the pass is a no-op: it reads one row, changes nothing, and the key closure is never called. This is
//!    the first-launch state (`0003_model_configs.sql` seeds `enabled = 0`).
//! 2. **Enqueue.** Closed bursts with no `l3_jobs` row get a `queued` one (high-friction first), at most
//!    `max_jobs_per_pass` per pass. Idempotent; documents with `taste_scope = 'excluded'` get none.
//! 3. **Run.** Up to `max_jobs_per_pass` runnable jobs (`queued`, high-friction first, then `tx_first`; then `failed`
//!    ones still under `max_attempts`), one at a time: mark `running`, build the prompt, `complete`, `parse_lineage`,
//!    and write the rows and `done` together.
//!
//! ## When a model reply is wrong
//!
//! A reply with any refused node, or none valid, is retried ONCE in the same job with the validation error appended
//! to the prompt. After the retry: the second reply's valid nodes are written and `done` is recorded with the refused
//! ones named in `last_error` (a `done` job with a non-null `last_error` is a partial result, never a silent one); if
//! the second reply has no valid node the job is `failed` with that real error. Nothing is fabricated.
//!
//! ## Whose fault a failure is
//!
//! Only the job's own failures charge an attempt (`attempts` in `l3_jobs`): a timeout, a malformed reply, a
//! provider answer about this request (400, 413, 422, 500, a bad envelope). A provider that is unreachable, refuses the
//! key, is overloaded, or reports a configuration error says nothing about the job: the job goes back to `queued`
//! uncharged and the pass stops, so an Ollama that is simply not running cannot burn every job's three attempts.
//! A timeout is never retried by `complete`; here it is `failed` (retry-eligible while `attempts < max_attempts`) and
//! also ends the pass, since the next call would very likely wait just as long.
//!
//! Known limit: a job that deterministically draws a provider-level error would be re-selected first on every pass
//! (the order is by friction and `tx_first`). It costs one call per `min_interval_ms` and its `last_error` says why.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use rusqlite::Transaction;
use zeroize::Zeroizing;

use crate::core::lineage::{build_extraction_prompt, parse_lineage, with_validation_feedback, ExtractionContext, LineageNode};
use crate::core::models::{ConfigId, GenOptions, ModelConfig, ModelError, Prompt, TransportFailure};
use crate::net::{complete, Transport};
use crate::store::lineage::{self as jobs, JobRow};
use crate::store::model_configs;
use crate::store::taste as taste_store;
use crate::store::vault::StoreAccess;
use crate::store::{open_reader, PostCommitHook, StoreError, WriteHandle};
use crate::workers::l2::ClockFn;

/// How often the worker thread wakes to ask whether a pass is due. Cheap: a due pass with nothing to do is one read.
pub const DEFAULT_TICK_INTERVAL: Duration = Duration::from_secs(5);

/// A job that has been attempted this many times is permanent. Three, per the slice brief.
pub const MAX_ATTEMPTS: u32 = 3;

/// The key for a slot, fetched fresh for each pass and dropped (zeroized) when the pass ends. The desktop runtime
/// passes a closure over the keychain (`keychain::load_model_key`); tests pass a literal. The worker never sees a
/// `KeyStore`, so it cannot touch the keychain on its own.
pub type KeyFn = Arc<dyn Fn(ConfigId) -> Option<Zeroizing<String>> + Send + Sync + 'static>;

/// Bounded work per pass, and the model call's own limits.
#[derive(Debug, Clone)]
pub struct L3Config {
    /// At most this many jobs are enqueued, and at most this many are run, per pass.
    pub max_jobs_per_pass: usize,
    /// The worker thread starts a pass no sooner than this after the previous one began.
    pub min_interval_ms: i64,
    /// The hard limit handed to `complete` for each model call. A timeout is never retried by the transport.
    pub timeout: Duration,
    /// Attempts after which a `failed` job is permanent.
    pub max_attempts: u32,
    /// Zero temperature: extraction should be repeatable, not creative.
    pub gen: GenOptions,
}

impl Default for L3Config {
    fn default() -> Self {
        Self {
            max_jobs_per_pass: 4,
            min_interval_ms: 15_000,
            timeout: Duration::from_secs(60),
            max_attempts: MAX_ATTEMPTS,
            gen: GenOptions { temperature: Some(0.0), max_tokens: Some(4_096) },
        }
    }
}

/// Everything a pass needs. Built by the caller (`commands/` at runtime, tests directly); nothing here reads a clock,
/// a keychain, or a socket on its own.
pub struct L3Env {
    pub access: StoreAccess,
    pub transport: Arc<dyn Transport>,
    pub keys: KeyFn,
    pub config: L3Config,
    /// Set by `L3Worker::shutdown`; checked between jobs so quitting waits for at most the call in flight.
    stop: Arc<AtomicBool>,
}

impl L3Env {
    pub fn new(access: StoreAccess, transport: Arc<dyn Transport>, keys: KeyFn, config: L3Config) -> Self {
        L3Env { access, transport, keys, config, stop: Arc::new(AtomicBool::new(false)) }
    }
}

/// Why a pass did nothing at all. None of these write a row or touch the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    /// The Background slot is off (the first-launch default) or has no row.
    Disabled,
    /// Enabled but not usable (for example no model id); the words are the config's own validation error.
    InvalidConfig(String),
    /// The provider needs an API key and the keychain has none for the Background slot.
    MissingKey,
}

/// What one pass did, for tests and (later) the UI.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassReport {
    pub skipped: Option<SkipReason>,
    pub enqueued: usize,
    /// Jobs that reached `done`, and the `l3_lineage` rows they wrote.
    pub done: usize,
    pub lineage_rows: usize,
    /// Jobs that ended `failed` this pass (retry-eligible or not; `l3_jobs.attempts` says which).
    pub failed: usize,
    /// Jobs put back to `queued` without charging an attempt.
    pub requeued: usize,
    /// Why the pass stopped before running every selected job, if it did.
    pub stopped: Option<String>,
}

/// `true` when a pass should start at `now_ms`, given when the last one started. A clock that moved backwards counts
/// as due, so a corrected system clock cannot wedge the worker.
pub fn pass_is_due(last_started_ms: Option<i64>, now_ms: i64, min_interval_ms: i64) -> bool {
    match last_started_ms {
        None => true,
        Some(last) => now_ms < last || now_ms - last >= min_interval_ms,
    }
}

/// Enqueue one write and wait for its commit.
fn write(writer: &WriteHandle, job: impl FnOnce(&Transaction<'_>) -> Result<(), StoreError> + Send + 'static) -> Result<(), StoreError> {
    match writer.enqueue(Box::new(job)).blocking_recv() {
        Ok(Ok(_ack)) => Ok(()),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(StoreError::QueueClosed),
    }
}

/// Put back to `queued` every job a dead worker left `running`. Call once, at worker start, before the first pass.
/// Writes nothing when there is nothing to recover.
pub fn recover_interrupted(env: &L3Env) -> Result<usize, StoreError> {
    let reader = open_reader(&env.access.path, &env.access.key)?;
    if !jobs::has_running_jobs(&reader)? {
        return Ok(0);
    }
    drop(reader);
    let max = env.config.max_attempts;
    let (tx, rx) = mpsc::channel::<usize>();
    write(&env.access.writer, move |t| {
        let n = jobs::recover_interrupted(t, max)?;
        let _ = tx.send(n);
        Ok(())
    })?;
    Ok(rx.recv().unwrap_or(0))
}

/// The Background slot if, and only if, a model may be called with it right now.
fn usable_background(reader: &rusqlite::Connection) -> Result<Result<ModelConfig, SkipReason>, StoreError> {
    let Some(rec) = model_configs::load(reader, ConfigId::Background)? else {
        return Ok(Err(SkipReason::Disabled));
    };
    if !rec.config.enabled {
        return Ok(Err(SkipReason::Disabled));
    }
    if let Err(e) = rec.config.validate() {
        return Ok(Err(SkipReason::InvalidConfig(e.to_string())));
    }
    Ok(Ok(rec.config))
}

/// Run one pass at `now_ms` (the clock is the caller's, as in `l2::run_pass`).
pub fn run_pass(env: &L3Env, now_ms: i64) -> Result<PassReport, StoreError> {
    let mut report = PassReport::default();
    let reader = open_reader(&env.access.path, &env.access.key)?;

    // 1. The gate. A disabled slot returns before the key closure, the queue, or anything else is touched.
    let cfg = match usable_background(&reader)? {
        Ok(cfg) => cfg,
        Err(why) => {
            report.skipped = Some(why);
            return Ok(report);
        }
    };
    let key = (env.keys)(ConfigId::Background);
    if cfg.kind.needs_key() && key.is_none() {
        report.skipped = Some(SkipReason::MissingKey);
        return Ok(report);
    }

    // 2. Enqueue: a read decides, so an idle pass costs no write and no `commit_seq`.
    let limit = env.config.max_jobs_per_pass;
    if jobs::has_unjobbed_bursts(&reader)? {
        let (tx, rx) = mpsc::channel::<usize>();
        write(&env.access.writer, move |t| {
            let _ = tx.send(jobs::enqueue_missing_jobs(t, limit)?);
            Ok(())
        })?;
        report.enqueued = rx.recv().unwrap_or(0);
    }

    // 3. Run.
    let selected = jobs::runnable_jobs(&reader, env.config.max_attempts, limit)?;
    for job in selected {
        if env.stop.load(Ordering::SeqCst) {
            report.stopped = Some("shutting down".into());
            break;
        }
        // The author may have switched the model off, or excluded the document, since this pass began.
        match usable_background(&reader)? {
            Ok(_) => {}
            Err(why) => {
                report.skipped = Some(why);
                report.stopped = Some("the Background model was turned off during the pass".into());
                break;
            }
        }
        if jobs::doc_is_excluded(&reader, &job.doc_id)? {
            continue;
        }
        let key_str = key.as_ref().map(|k| k.as_str());
        if let Flow::Stop(why) = run_job(env, &reader, &cfg, key_str, &job, now_ms, &mut report)? {
            report.stopped = Some(why);
            break;
        }
    }
    Ok(report)
}

enum Flow {
    Continue,
    Stop(String),
}

/// What extracting one job came to, before it is written.
enum Outcome {
    Done { nodes: Vec<LineageNode>, note: Option<String>, model_id: String },
    /// The job's own failure: charge an attempt. `stop` ends the pass too.
    Failed { error: String, stop: bool },
    /// The provider's failure: charge nothing, requeue, end the pass.
    ProviderDown { error: String },
}

fn run_job(
    env: &L3Env,
    reader: &rusqlite::Connection,
    cfg: &ModelConfig,
    key: Option<&str>,
    job: &JobRow,
    now_ms: i64,
    report: &mut PassReport,
) -> Result<Flow, StoreError> {
    let job_id = job.job_id;
    write(&env.access.writer, move |t| jobs::mark_running(t, job_id))?;

    // From here until a finishing write succeeds the job is `running`; every path below ends in one.
    let outcome = match extract(env, reader, cfg, key, job) {
        Ok(o) => o,
        Err(e) => Outcome::Failed { error: format!("could not read the job's burst: {e}"), stop: false },
    };

    match outcome {
        Outcome::Done { nodes, note, model_id } => {
            let (j, n) = (job.clone(), nodes.clone());
            let written = write(&env.access.writer, move |t| {
                jobs::finish_done(t, &j, &n, &model_id, now_ms, note.as_deref())?;
                Ok(())
            });
            match written {
                Ok(()) => {
                    report.done += 1;
                    report.lineage_rows += nodes.len();
                    Ok(Flow::Continue)
                }
                // The rows were rolled back with the transaction (for example a node that no longer exists), so say
                // so on the job instead of leaving it `running`.
                Err(e) => fail(env, job, format!("the extracted lineage could not be stored: {e}"), false, report),
            }
        }
        Outcome::Failed { error, stop } => fail(env, job, error, stop, report),
        Outcome::ProviderDown { error } => {
            let msg = error.clone();
            write(&env.access.writer, move |t| jobs::requeue_unattempted(t, job_id, &msg))?;
            report.requeued += 1;
            Ok(Flow::Stop(error))
        }
    }
}

fn fail(env: &L3Env, job: &JobRow, error: String, stop: bool, report: &mut PassReport) -> Result<Flow, StoreError> {
    let (job_id, msg) = (job.job_id, error.clone());
    write(&env.access.writer, move |t| jobs::finish_failed(t, job_id, &msg))?;
    report.failed += 1;
    Ok(if stop { Flow::Stop(error) } else { Flow::Continue })
}

/// Build the prompt, call the model, parse; on a bad reply call once more with the error appended.
fn extract(env: &L3Env, reader: &rusqlite::Connection, cfg: &ModelConfig, key: Option<&str>, job: &JobRow) -> Result<Outcome, StoreError> {
    let Some(burst) = jobs::load_burst(reader, job)? else {
        return Ok(Outcome::Failed { error: "the burst this job refers to is no longer in l2_bursts".into(), stop: false });
    };
    let edits = jobs::load_edit_evidence(reader, job)?;
    if edits.is_empty() {
        // Nothing to extract from: a model asked anyway would invent before/after text.
        return Ok(Outcome::Failed { error: "no Layer 1 edits were found in the burst's range".into(), stop: false });
    }

    // The author's standing refusals (`taste_traits.state = 'muted'`, in this document's view), read per job on the
    // reader so a mute takes effect on the very next model call. `doc_excerpt` stays `None`: Rust has no Automerge
    // materialiser, and the Layer 1 deltas in `edits` are what exists.
    let muted = taste_store::muted_statements(reader, &job.doc_id)?;
    let ctx = ExtractionContext { muted_traits: &muted, doc_excerpt: None, edits: &edits };
    let base = build_extraction_prompt(std::slice::from_ref(&burst), &ctx);

    let call = |prompt: &Prompt| complete(cfg, key, prompt, &env.config.gen, env.transport.as_ref(), env.config.timeout);

    let first = match call(&base) {
        Ok(reply) => reply,
        Err(e) => return Ok(classify(e)),
    };
    let first_problem = match parse_lineage(&first.text, &burst) {
        Ok(p) if p.rejections.is_empty() => {
            return Ok(Outcome::Done { nodes: p.nodes, note: None, model_id: first.model.unwrap_or_else(|| cfg.model_id.clone()) });
        }
        Ok(p) => p.rejection_summary(),
        Err(e) => e.to_string(),
    };

    if env.stop.load(Ordering::SeqCst) {
        return Ok(Outcome::Failed { error: format!("{first_problem} (not retried: shutting down)"), stop: true });
    }
    let retry = with_validation_feedback(&base, &first_problem);
    let second = match call(&retry) {
        Ok(reply) => reply,
        Err(e) => {
            return Ok(match classify(e) {
                Outcome::Failed { error, stop } => Outcome::Failed { error: format!("{error}; the first reply had been rejected: {first_problem}"), stop },
                other => other,
            })
        }
    };
    let model_id = second.model.clone().unwrap_or_else(|| cfg.model_id.clone());
    Ok(match parse_lineage(&second.text, &burst) {
        Ok(p) => {
            let note = (!p.rejections.is_empty()).then(|| format!("partial: {} node(s) kept, refused: {}", p.nodes.len(), p.rejection_summary()));
            Outcome::Done { nodes: p.nodes, note, model_id }
        }
        Err(e) => Outcome::Failed { error: format!("malformed reply after one retry: {e}"), stop: false },
    })
}

/// Is this model error the job's, or the provider's? See the module docs.
fn classify(e: ModelError) -> Outcome {
    let error = e.to_string();
    match e {
        ModelError::Timeout { .. } => Outcome::Failed { error, stop: true },
        ModelError::Protocol { .. } | ModelError::Transport { failure: TransportFailure::Io, .. } => Outcome::Failed { error, stop: false },
        ModelError::Http { status, .. } if matches!(status, 400 | 413 | 422 | 500) => Outcome::Failed { error, stop: false },
        // Unreachable, key refused or missing, overloaded, a configuration error, or an error object in a 200
        // ("model not found"): none of it is about this job.
        _ => Outcome::ProviderDown { error },
    }
}

// ------------------------------------------------------------------------------------------------
// the thread

enum Signal {
    Wake,
    Shutdown,
}

pub struct L3Worker {
    tx: Option<mpsc::Sender<Signal>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl L3Worker {
    pub fn spawn(env: L3Env, tick_interval: Duration, clock: ClockFn) -> Self {
        let (tx, rx) = mpsc::channel::<Signal>();
        let stop = Arc::clone(&env.stop);
        let thread = std::thread::Builder::new()
            .name("stet-l3".into())
            .spawn(move || worker_loop(env, tick_interval, clock, rx))
            .expect("spawn stet-l3 worker thread");
        L3Worker { tx: Some(tx), stop, thread: Some(thread) }
    }

    /// Ask for a pass now (still subject to `min_interval_ms`). Non-blocking.
    pub fn wake(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Signal::Wake);
        }
    }

    /// A `PostCommitHook` that wakes the worker, for `WriteQueue::enqueue_with_post_commit`.
    pub fn wake_hook(&self) -> PostCommitHook {
        let tx = self.tx.clone();
        Arc::new(move || {
            if let Some(tx) = &tx {
                let _ = tx.send(Signal::Wake);
            }
        })
    }

    pub fn shutdown(mut self) {
        self.stop_inner();
    }

    /// Joins the thread. A model call already in flight is waited for, so this blocks for at most the configured
    /// timeout; no further job is started once the stop flag is set.
    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Signal::Shutdown);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for L3Worker {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn worker_loop(env: L3Env, tick_interval: Duration, clock: ClockFn, rx: mpsc::Receiver<Signal>) {
    let _ = recover_interrupted(&env);
    let mut last_started: Option<i64> = None;
    let pass = |last_started: &mut Option<i64>| {
        let now = clock();
        if pass_is_due(*last_started, now, env.config.min_interval_ms) {
            *last_started = Some(now);
            let _ = run_pass(&env, now);
        }
    };
    pass(&mut last_started);

    loop {
        match rx.recv_timeout(tick_interval) {
            Ok(Signal::Wake) => {
                let mut shutting_down = false;
                while let Ok(sig) = rx.try_recv() {
                    if matches!(sig, Signal::Shutdown) {
                        shutting_down = true;
                        break;
                    }
                }
                if !shutting_down {
                    pass(&mut last_started);
                }
                if shutting_down {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => pass(&mut last_started),
            Ok(Signal::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[cfg(test)]
include!("l3_tests.rs");
#[cfg(test)]
include!("l3_taste_tests.rs");
