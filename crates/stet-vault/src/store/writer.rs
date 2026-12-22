//! One writer thread, one SQLCipher connection, one FIFO command queue.
//!
//! Reads and writes are both submitted to the same connection owner, so SQLite never sees two
//! concurrent writers from this crate. A [`DurableAck`] is sent to the caller only after
//! `COMMIT` returned successfully on the writer thread (with `synchronous=FULL`), never before.

use std::any::Any;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};

use rusqlite::{Connection, Transaction};

use super::error::StoreError;

/// Proof that one write transaction committed.
///
/// Its field is private to the store module, so no caller outside `store` can mint durability.
/// `tx_id` is `Some` for a committed `post_changes` append and `None` for other writes.
///
/// ```compile_fail
/// // The field is private: durability cannot be forged outside the store.
/// let _ack = stet_vault::store::DurableAck { tx_id: Some(1) };
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurableAck {
    tx_id: Option<i64>,
}

impl DurableAck {
    pub(crate) fn new(tx_id: Option<i64>) -> Self {
        DurableAck { tx_id }
    }

    /// The committed `post_changes.tx_id` for an append-change write; `None` for other writes.
    pub fn tx_id(&self) -> Option<i64> {
        self.tx_id
    }
}

pub(crate) type WriteResult = Result<Option<i64>, StoreError>;
type WriteRun = Box<dyn FnOnce(&Transaction<'_>) -> WriteResult + Send + 'static>;
type WriteValue = Box<dyn Any + Send>;
type WriteValueRun =
    Box<dyn FnOnce(&Transaction<'_>) -> Result<WriteValue, StoreError> + Send + 'static>;
type ReadRun =
    Box<dyn FnOnce(&Connection) -> Result<Box<dyn Any + Send>, StoreError> + Send + 'static>;

enum Command {
    Write {
        run: WriteRun,
        reply: SyncSender<Result<DurableAck, StoreError>>,
    },
    WriteValue {
        run: WriteValueRun,
        reply: SyncSender<Result<WriteValue, StoreError>>,
    },
    Read {
        run: ReadRun,
        reply: SyncSender<Result<Box<dyn Any + Send>, StoreError>>,
    },
    Shutdown,
}

fn recv_reply<T>(receiver: &Receiver<Result<T, StoreError>>) -> Result<T, StoreError> {
    receiver.recv().map_err(|_| StoreError::QueueClosed)?
}

/// Owns the writer thread handle and its command sender.
pub(crate) struct Writer {
    tx: Option<mpsc::Sender<Command>>,
    join: Option<JoinHandle<()>>,
}

impl Writer {
    /// Move `conn` (already keyed, configured, and schema-checked) onto a dedicated writer thread.
    pub(crate) fn spawn(conn: Connection) -> Self {
        let (tx, rx) = mpsc::channel::<Command>();
        let join = thread::Builder::new()
            .name("stet-vault-writer".into())
            .spawn(move || writer_loop(conn, rx))
            .expect("spawn stet-vault writer thread");
        Writer {
            tx: Some(tx),
            join: Some(join),
        }
    }

    /// Submit one transaction job and block until the writer either commits (returning the ack) or
    /// rolls back (returning the error). The ack is sent only after `COMMIT` succeeds.
    pub(crate) fn write<F>(&self, run: F) -> Result<DurableAck, StoreError>
    where
        F: FnOnce(&Transaction<'_>) -> WriteResult + Send + 'static,
    {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let command = Command::Write {
            run: Box::new(run),
            reply: reply_tx,
        };
        self.send(command)?;
        recv_reply(&reply_rx)
    }

    /// Submit one transaction job that returns a typed value, and block until the writer either
    /// commits (returning the value) or rolls back (returning the error). Like [`Writer::write`],
    /// the value is handed back only after `COMMIT` succeeded, so a caller can never observe a
    /// result for a write that was not durable. Used by the compound writes (DSH turn import)
    /// whose outcome is more than one `tx_id`.
    pub(crate) fn write_value<T, F>(&self, run: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T, StoreError> + Send + 'static,
    {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let run: WriteValueRun = Box::new(move |tx| {
            let value = run(tx)?;
            Ok(Box::new(value) as WriteValue)
        });
        self.send(Command::WriteValue {
            run,
            reply: reply_tx,
        })?;
        let boxed = recv_reply(&reply_rx)?;
        boxed
            .downcast::<T>()
            .map(|value| *value)
            .map_err(|_| StoreError::Internal("write job returned an unexpected type".into()))
    }

    /// Submit one read against the writer connection and return its typed result.
    pub(crate) fn read<T, F>(&self, run: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let run: ReadRun = Box::new(move |conn| {
            let value = run(conn)?;
            Ok(Box::new(value) as Box<dyn Any + Send>)
        });
        self.send(Command::Read {
            run,
            reply: reply_tx,
        })?;
        let boxed = recv_reply(&reply_rx)?;
        boxed
            .downcast::<T>()
            .map(|value| *value)
            .map_err(|_| StoreError::Internal("read job returned an unexpected type".into()))
    }

    fn send(&self, command: Command) -> Result<(), StoreError> {
        self.tx
            .as_ref()
            .ok_or(StoreError::QueueClosed)?
            .send(command)
            .map_err(|_| StoreError::QueueClosed)
    }

    /// Drain already queued work, stop the writer thread, and join it.
    pub(crate) fn shutdown(&mut self) -> Result<(), StoreError> {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Command::Shutdown);
        }
        if let Some(join) = self.join.take() {
            join.join().map_err(|_| StoreError::WriterPanicked)?;
        }
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn writer_loop(mut conn: Connection, rx: Receiver<Command>) {
    while let Ok(command) = rx.recv() {
        match command {
            Command::Write { run, reply } => {
                let outcome = execute_write(&mut conn, run);
                // The caller may have gone away; the write is durable regardless.
                let _ = reply.send(outcome);
            }
            Command::WriteValue { run, reply } => {
                let outcome = execute_write_value(&mut conn, run);
                let _ = reply.send(outcome);
            }
            Command::Read { run, reply } => {
                let outcome = run(&conn);
                let _ = reply.send(outcome);
            }
            Command::Shutdown => break,
        }
    }

    // Best effort: leave a single encrypted file after a clean close. Failure here (for example a
    // another process still reading the WAL) does not undo any committed write.
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
}

fn execute_write(conn: &mut Connection, run: WriteRun) -> Result<DurableAck, StoreError> {
    let tx = conn.transaction()?;
    let tx_id = run(&tx)?;
    tx.commit()?; // under synchronous=FULL, fsync happens before commit returns
    Ok(DurableAck::new(tx_id))
}

fn execute_write_value(
    conn: &mut Connection,
    run: WriteValueRun,
) -> Result<WriteValue, StoreError> {
    let tx = conn.transaction()?;
    let value = run(&tx)?; // an error drops `tx`, which rolls back every statement so far
    tx.commit()?; // under synchronous=FULL, fsync happens before commit returns
    Ok(value)
}
