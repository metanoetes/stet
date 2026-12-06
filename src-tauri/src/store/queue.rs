//! Single-writer queue (guardrail G3).
//!
//! One thread owns the write connection. Callers `enqueue` a job and get a oneshot back; the ack is
//! sent only after `COMMIT` returns under `synchronous=FULL`, so it means "fsynced". Keystroke
//! handlers never touch SQLite: they enqueue and move on.

use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

use rusqlite::{Connection, Transaction};
use tokio::sync::oneshot;

use super::{Result, StoreError};

/// Proof that a write transaction committed. Only this module can construct one (private field),
/// so neither the browser adapter nor any other caller can mint durability.
///
/// ```compile_fail
/// let _forged = stet_lib::store::DurableAck { commit_seq: 1 };
/// ```
#[derive(Debug, PartialEq, Eq)]
pub struct DurableAck {
    commit_seq: u64,
}

impl DurableAck {
    /// 1-based, strictly increasing in commit order, and persisted: it keeps counting across relaunches.
    pub fn commit_seq(&self) -> u64 {
        self.commit_seq
    }
}

/// A unit of work run inside one transaction. Returning `Err` rolls the transaction back.
pub type WriteJob = Box<dyn FnOnce(&Transaction<'_>) -> Result<()> + Send + 'static>;

/// Optional callback invoked on the writer thread *after* `COMMIT` succeeds (e.g. waking the L2 worker
/// once a structural event's rows are visible to WAL readers). Must be non-blocking.
pub type PostCommitHook = Arc<dyn Fn() + Send + Sync + 'static>;

type AckTx = oneshot::Sender<Result<DurableAck>>;

enum QueueMsg {
    Job {
        job: WriteJob,
        ack: AckTx,
        post_commit: Option<PostCommitHook>,
    },
    Shutdown,
}

/// Cloneable sender handle for background workers (`workers::l2`) to enqueue closed-burst writes
/// without owning `WriteQueue` or blocking its `Drop`.
#[derive(Clone)]
pub struct WriteHandle {
    tx: mpsc::Sender<QueueMsg>,
}

impl WriteHandle {
    pub fn enqueue(&self, job: WriteJob) -> oneshot::Receiver<Result<DurableAck>> {
        self.enqueue_with_post_commit(job, None)
    }

    pub fn enqueue_with_post_commit(
        &self,
        job: WriteJob,
        post_commit: Option<PostCommitHook>,
    ) -> oneshot::Receiver<Result<DurableAck>> {
        let (ack_tx, ack_rx) = oneshot::channel();
        if let Err(mpsc::SendError(QueueMsg::Job { ack, .. })) = self.tx.send(QueueMsg::Job {
            job,
            ack: ack_tx,
            post_commit,
        }) {
            let _ = ack.send(Err(StoreError::QueueClosed));
        }
        ack_rx
    }
}

pub struct WriteQueue {
    tx: Option<mpsc::Sender<QueueMsg>>,
    thread: Option<JoinHandle<Connection>>,
}

impl WriteQueue {
    /// Move `conn` (already opened, keyed and migrated via `store::open`) onto the writer thread.
    pub fn spawn(conn: Connection) -> Self {
        let (tx, rx) = mpsc::channel::<QueueMsg>();
        let thread = std::thread::Builder::new()
            .name("stet-writer".into())
            .spawn(move || writer_loop(conn, rx))
            .expect("spawn writer thread");
        WriteQueue { tx: Some(tx), thread: Some(thread) }
    }

    /// Obtain a cloneable handle for background workers (`workers::l2`).
    pub fn handle(&self) -> Result<WriteHandle> {
        let tx = self.tx.as_ref().ok_or(StoreError::QueueClosed)?;
        Ok(WriteHandle { tx: tx.clone() })
    }

    /// Queue a write. The receiver resolves with `Ok(DurableAck)` after commit, or `Err` if the job
    /// failed (rolled back). It is dropped unresolved only if the writer thread died.
    pub fn enqueue(&self, job: WriteJob) -> oneshot::Receiver<Result<DurableAck>> {
        self.enqueue_with_post_commit(job, None)
    }

    /// Queue a write and invoke `post_commit` only after `COMMIT` succeeds.
    pub fn enqueue_with_post_commit(
        &self,
        job: WriteJob,
        post_commit: Option<PostCommitHook>,
    ) -> oneshot::Receiver<Result<DurableAck>> {
        match &self.tx {
            Some(tx) => WriteHandle { tx: tx.clone() }.enqueue_with_post_commit(job, post_commit),
            None => {
                let (ack_tx, ack_rx) = oneshot::channel();
                let _ = ack_tx.send(Err(StoreError::QueueClosed));
                ack_rx
            }
        }
    }

    /// Drain pending jobs queued ahead of this call, stop the writer, and hand the connection back.
    pub fn shutdown(mut self) -> Connection {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(QueueMsg::Shutdown);
        }
        self.thread.take().expect("joined once").join().expect("writer thread panicked")
    }
}

impl Drop for WriteQueue {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(QueueMsg::Shutdown);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn writer_loop(mut conn: Connection, rx: mpsc::Receiver<QueueMsg>) -> Connection {
    // Ends on explicit `Shutdown` (draining earlier FIFO jobs first) or when all Senders drop.
    while let Ok(msg) = rx.recv() {
        match msg {
            QueueMsg::Job { job, ack, post_commit } => {
                let outcome = run_one(&mut conn, job).map(|commit_seq| DurableAck { commit_seq });
                let committed = outcome.is_ok();
                // The receiver may have been dropped; the write is durable regardless.
                let _ = ack.send(outcome);
                if committed {
                    if let Some(hook) = post_commit {
                        hook();
                    }
                }
            }
            QueueMsg::Shutdown => break,
        }
    }
    conn
}

/// Run one job in one transaction and return its commit sequence number.
///
/// The counter lives in `store_meta` and is bumped in the SAME transaction as the job (migration 0002), so it
/// survives relaunch and a rollback un-bumps it. The value is only handed out after `COMMIT` returned.
fn run_one(conn: &mut Connection, job: WriteJob) -> Result<u64> {
    let tx = conn.transaction()?;
    job(&tx)?;
    let seq: i64 = tx.query_row("UPDATE store_meta SET v = v + 1 WHERE k = 'commit_seq' RETURNING v", [], |r| r.get(0))?;
    tx.commit()?; // fsync under synchronous=FULL happens before this returns
    Ok(seq as u64)
}
