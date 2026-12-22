//! The v8 vault's single writer thread: one SQLCipher connection, one FIFO command queue.
//!
//! This is the v7 `store::writer` design, reproduced because that module is private to `store`
//! (and this slice may not change `store/mod.rs`). It returns the same public
//! [`DurableAck`], sent only after `COMMIT` returned on the writer thread under
//! `synchronous=FULL`. Reads are submitted to the same connection owner, so SQLite never sees two
//! concurrent writers from this crate.

use std::any::Any;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};

use rusqlite::{Connection, Transaction};

use crate::store::{DurableAck, StoreError};

type WriteRun = Box<dyn FnOnce(&Transaction<'_>) -> Result<(), StoreError> + Send + 'static>;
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

fn downcast<T: 'static>(boxed: Box<dyn Any + Send>) -> Result<T, StoreError> {
    boxed
        .downcast::<T>()
        .map(|value| *value)
        .map_err(|_| StoreError::Internal("writer job returned an unexpected type".into()))
}

/// Owns the writer thread handle and its command sender.
pub(crate) struct Writer {
    tx: Option<mpsc::Sender<Command>>,
    join: Option<JoinHandle<()>>,
}

impl Writer {
    /// Move `conn` (already keyed, configured, and schema-checked) onto a dedicated thread.
    pub(crate) fn spawn(conn: Connection) -> Self {
        let (tx, rx) = mpsc::channel::<Command>();
        let join = thread::Builder::new()
            .name("stet-v8-writer".into())
            .spawn(move || writer_loop(conn, rx))
            .expect("spawn stet-v8 writer thread");
        Writer {
            tx: Some(tx),
            join: Some(join),
        }
    }

    /// Submit one transaction job and block until it commits (ack) or rolls back (error).
    pub(crate) fn write<F>(&self, run: F) -> Result<DurableAck, StoreError>
    where
        F: FnOnce(&Transaction<'_>) -> Result<(), StoreError> + Send + 'static,
    {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.send(Command::Write {
            run: Box::new(run),
            reply: reply_tx,
        })?;
        recv_reply(&reply_rx)
    }

    /// Like [`Writer::write`], for a job whose outcome is a typed value. The value is handed
    /// back only after `COMMIT` succeeded.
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
        downcast(recv_reply(&reply_rx)?)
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
        downcast(recv_reply(&reply_rx)?)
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
    // Best effort: leave a single encrypted file after a clean close.
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
}

fn execute_write(conn: &mut Connection, run: WriteRun) -> Result<DurableAck, StoreError> {
    let tx = conn.transaction()?;
    run(&tx)?; // an error drops `tx`, which rolls back every statement so far
    tx.commit()?; // under synchronous=FULL, fsync happens before commit returns
    Ok(DurableAck::new(None))
}

fn execute_write_value(
    conn: &mut Connection,
    run: WriteValueRun,
) -> Result<WriteValue, StoreError> {
    let tx = conn.transaction()?;
    let value = run(&tx)?;
    tx.commit()?; // under synchronous=FULL, fsync happens before commit returns
    Ok(value)
}
