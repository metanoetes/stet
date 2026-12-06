//! Single-writer queue (guardrail G3).
//!
//! One thread owns the write connection. Callers `enqueue` a job and get a oneshot back; the ack is
//! sent only after `COMMIT` returns under `synchronous=FULL`, so it means "fsynced". Keystroke
//! handlers never touch SQLite: they enqueue and move on.

use std::sync::mpsc;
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

type AckTx = oneshot::Sender<Result<DurableAck>>;

pub struct WriteQueue {
    tx: Option<mpsc::Sender<(WriteJob, AckTx)>>,
    thread: Option<JoinHandle<Connection>>,
}

impl WriteQueue {
    /// Move `conn` (already opened, keyed and migrated via `store::open`) onto the writer thread.
    pub fn spawn(conn: Connection) -> Self {
        let (tx, rx) = mpsc::channel::<(WriteJob, AckTx)>();
        let thread = std::thread::Builder::new()
            .name("stet-writer".into())
            .spawn(move || writer_loop(conn, rx))
            .expect("spawn writer thread");
        WriteQueue { tx: Some(tx), thread: Some(thread) }
    }

    /// Queue a write. The receiver resolves with `Ok(DurableAck)` after commit, or `Err` if the job
    /// failed (rolled back). It is dropped unresolved only if the writer thread died.
    pub fn enqueue(&self, job: WriteJob) -> oneshot::Receiver<Result<DurableAck>> {
        let (ack_tx, ack_rx) = oneshot::channel();
        match &self.tx {
            Some(tx) => {
                if let Err(mpsc::SendError((_, ack_tx))) = tx.send((job, ack_tx)) {
                    let _ = ack_tx.send(Err(StoreError::QueueClosed));
                }
            }
            None => {
                let _ = ack_tx.send(Err(StoreError::QueueClosed));
            }
        }
        ack_rx
    }

    /// Drain pending jobs, stop the writer, and hand the connection back.
    pub fn shutdown(mut self) -> Connection {
        self.tx.take();
        self.thread.take().expect("joined once").join().expect("writer thread panicked")
    }
}

impl Drop for WriteQueue {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn writer_loop(mut conn: Connection, rx: mpsc::Receiver<(WriteJob, AckTx)>) -> Connection {
    // Ends when every Sender is dropped; queued jobs are drained first.
    while let Ok((job, ack)) = rx.recv() {
        let outcome = run_one(&mut conn, job).map(|commit_seq| DurableAck { commit_seq });
        // The receiver may have been dropped; the write is durable regardless.
        let _ = ack.send(outcome);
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
