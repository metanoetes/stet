//! Layer 2 worker (`SPEC.md` §4 Layer 2).
//!
//! - Reads committed `l1_events` and persisted `l2_bursts` watermarks over a **`query_only` read connection**
//!   (`store::open_reader`), never through the writer, and never blocks `WriteQueue` while reading or chunking.
//! - Runs on a plain OS thread (`std::thread` + `mpsc::Receiver::recv_timeout`; no async runtime).
//! - Periodically ticks so the `pause` trigger fires when typing stops, and runs an immediate pass when woken
//!   by a committed structural event (`enter`, `paste`, `big_delete`, `ai_resolution`).
//! - Persists **closed bursts only**; the open tail remains unpersisted until a future event or `pause` closes it.
//! - Enqueues zero `WriteQueue` jobs when a pass finds no newly closed bursts (no idle fsyncs or `commit_seq` churn).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::core::burst::{chunk_with_history, Burst, BurstConfig};
use crate::store::bursts::{docs_with_unchunked_events, load_events_after, load_prior_bursts, write_bursts};
use crate::store::{open_reader, Key, PostCommitHook, StoreError, WriteHandle};

pub const DEFAULT_TICK_INTERVAL: Duration = Duration::from_millis(250);

/// Wall-clock source injected into `L2Worker` (`commands/` passes `SystemTime`, tests pass deterministic clocks).
pub type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync + 'static>;

enum Signal {
    Wake,
    Shutdown,
}

/// Run one deterministic Layer 2 pass across every document with unchunked `l1_events` at `now_ms`.
///
/// 1. Opens a `query_only` WAL reader (`open_reader`) and computes `chunk_with_history` completely off the writer thread.
/// 2. Drops the reader.
/// 3. If any burst closed, enqueues a single write job on `writer` passing the same `BurstConfig` to `write_bursts`,
///    awaits commit, and returns the count of newly inserted rows. If nothing closed, returns `Ok(0)` without
///    touching `WriteQueue`.
pub fn run_pass(
    path: &Path,
    key: &Key,
    writer: &WriteHandle,
    config: &BurstConfig,
    now_ms: i64,
) -> Result<usize, StoreError> {
    let reader = open_reader(path, key)?;
    let doc_ids = docs_with_unchunked_events(&reader)?;
    let mut pending: Vec<(String, Vec<Burst>)> = Vec::new();

    for doc_id in doc_ids {
        let (watermark_tx, prior) = load_prior_bursts(&reader, &doc_id)?;
        let events = load_events_after(&reader, &doc_id, watermark_tx)?;
        if events.is_empty() {
            continue;
        }
        let closed = chunk_with_history(&prior, &events, config, now_ms);
        if !closed.is_empty() {
            pending.push((doc_id, closed));
        }
    }
    drop(reader);

    if pending.is_empty() {
        return Ok(0);
    }

    let cfg_for_writer = config.clone();
    let (count_tx, count_rx) = mpsc::channel::<usize>();
    let ack_rx = writer.enqueue(Box::new(move |tx| {
        let mut total = 0usize;
        for (doc_id, closed) in &pending {
            total += write_bursts(tx, doc_id, closed, &cfg_for_writer)?;
        }
        let _ = count_tx.send(total);
        Ok(())
    }));

    match ack_rx.blocking_recv() {
        Ok(Ok(_ack)) => Ok(count_rx.recv().unwrap_or(0)),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(StoreError::QueueClosed),
    }
}

pub struct L2Worker {
    tx: Option<mpsc::Sender<Signal>>,
    thread: Option<JoinHandle<()>>,
}

impl L2Worker {
    pub fn spawn(
        path: PathBuf,
        key: Key,
        writer: WriteHandle,
        config: BurstConfig,
        tick_interval: Duration,
        clock: ClockFn,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<Signal>();
        let thread = std::thread::Builder::new()
            .name("stet-l2".into())
            .spawn(move || worker_loop(path, key, writer, config, tick_interval, clock, rx))
            .expect("spawn stet-l2 worker thread");
        L2Worker { tx: Some(tx), thread: Some(thread) }
    }

    /// Trigger an immediate chunking pass (non-blocking).
    pub fn wake(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Signal::Wake);
        }
    }

    /// Build a `PostCommitHook` suitable for `WriteQueue::enqueue_with_post_commit`.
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

    fn stop_inner(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Signal::Shutdown);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for L2Worker {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn worker_loop(
    path: PathBuf,
    key: Key,
    writer: WriteHandle,
    config: BurstConfig,
    tick_interval: Duration,
    clock: ClockFn,
    rx: mpsc::Receiver<Signal>,
) {
    // Run an initial pass on startup so any unchunked events from an earlier session settle promptly.
    let _ = run_pass(&path, &key, &writer, &config, clock());

    loop {
        match rx.recv_timeout(tick_interval) {
            Ok(Signal::Wake) => {
                // Coalesce bursty wake signals while preserving Shutdown.
                let mut shutting_down = false;
                while let Ok(sig) = rx.try_recv() {
                    if matches!(sig, Signal::Shutdown) {
                        shutting_down = true;
                        break;
                    }
                }
                let _ = run_pass(&path, &key, &writer, &config, clock());
                if shutting_down {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                let _ = run_pass(&path, &key, &writer, &config, clock());
            }
            Ok(Signal::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[cfg(test)]
include!("l2_tests.rs");
