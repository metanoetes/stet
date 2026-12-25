//! The v8 vault's single writer thread: one SQLCipher connection, one FIFO command queue.
//!
//! This is the v7 `store::writer` design, reproduced because that module is private to `store`
//! (and this slice may not change `store/mod.rs`). It returns the same public
//! [`DurableAck`], sent only after `COMMIT` returned on the writer thread under
//! `synchronous=FULL`. Reads are submitted to the same connection owner, so SQLite never sees two
//! concurrent writers from this crate.

use std::any::Any;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use rusqlite::{Connection, OpenFlags, Transaction};

use super::schema::{ensure_sqlite_vec, set_busy_timeout, unlock};
use crate::store::{DurableAck, Key, StoreError};

/// Default number of read-only SQLCipher WAL connections in [`ReaderPool`] (`WP-U2`).
pub(crate) const DEFAULT_READER_POOL_SIZE: usize = 3;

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

/// Owns the writer thread handle, its command sender, and the monotonic committed graph epoch.
pub(crate) struct Writer {
    tx: Option<mpsc::Sender<Command>>,
    join: Option<JoinHandle<()>>,
    epoch: Arc<AtomicU64>,
}

impl Writer {
    /// Move `conn` (already keyed, configured, and schema-checked) onto a dedicated thread.
    pub(crate) fn spawn(conn: Connection) -> Self {
        let (tx, rx) = mpsc::channel::<Command>();
        let epoch = Arc::new(AtomicU64::new(1));
        let epoch_worker = Arc::clone(&epoch);
        let join = thread::Builder::new()
            .name("stet-v8-writer".into())
            .spawn(move || writer_loop(conn, rx, epoch_worker))
            .expect("spawn stet-v8 writer thread");
        Writer {
            tx: Some(tx),
            join: Some(join),
            epoch,
        }
    }

    /// Monotonic counter incremented after every committed write transaction (`WP-U2`).
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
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

fn writer_loop(mut conn: Connection, rx: Receiver<Command>, epoch: Arc<AtomicU64>) {
    while let Ok(command) = rx.recv() {
        match command {
            Command::Write { run, reply } => {
                let outcome = execute_write(&mut conn, run);
                if outcome.is_ok() {
                    epoch.fetch_add(1, Ordering::AcqRel);
                }
                // The caller may have gone away; the write is durable regardless.
                let _ = reply.send(outcome);
            }
            Command::WriteValue { run, reply } => {
                let outcome = execute_write_value(&mut conn, run);
                if outcome.is_ok() {
                    epoch.fetch_add(1, Ordering::AcqRel);
                }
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

// ---- Read-Only SQLCipher WAL Pool (`WP-U2`) ------------------------------------------------

enum ReaderBackend {
    Pooled {
        conns: Mutex<Vec<(Connection, i64)>>,
        ready: Condvar,
        closed: AtomicBool,
        last_seen_dv: AtomicI64,
        external_epoch: AtomicU64,
    },
    InMemoryFallback,
}

/// Concurrent read-only SQLCipher WAL connection pool (`PRAGMA query_only = ON`) eliminating
/// writer-queue contention for `search_field`, `walk_arrows`, `get_topic_brief`, and MCP reads.
///
/// Declared before [`Writer`] on [`super::Vault`] so pooled reader handles close before
/// `Writer::drop` executes `PRAGMA wal_checkpoint(TRUNCATE)`.
pub(crate) struct ReaderPool {
    backend: Arc<ReaderBackend>,
}

impl ReaderPool {
    pub(crate) fn open_file_backed(
        path: &Path,
        key: &Key,
        pool_size: usize,
    ) -> Result<Self, StoreError> {
        let cap = pool_size.clamp(1, 8);
        let mut conns = Vec::with_capacity(cap);
        let mut initial_dv = 0i64;
        for idx in 0..cap {
            let conn = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            set_busy_timeout(&conn)?;
            unlock(&conn, key)?;
            conn.pragma_update(None, "foreign_keys", "ON")?;
            conn.pragma_update(None, "query_only", "ON")?;
            ensure_sqlite_vec(&conn)?;
            let _ = conn.query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |r| {
                r.get::<_, i64>(0)
            });
            let init_dv: i64 = conn
                .query_row("PRAGMA data_version", [], |r| r.get(0))
                .unwrap_or(0);
            if idx == 0 {
                initial_dv = init_dv;
            }
            conns.push((conn, init_dv));
        }
        Ok(Self {
            backend: Arc::new(ReaderBackend::Pooled {
                conns: Mutex::new(conns),
                ready: Condvar::new(),
                closed: AtomicBool::new(false),
                last_seen_dv: AtomicI64::new(initial_dv),
                external_epoch: AtomicU64::new(0),
            }),
        })
    }

    pub(crate) fn in_memory() -> Self {
        Self {
            backend: Arc::new(ReaderBackend::InMemoryFallback),
        }
    }

    /// Return the latest observed external epoch without acquiring a pooled connection.
    pub(crate) fn current_external_epoch(&self) -> u64 {
        match &*self.backend {
            ReaderBackend::InMemoryFallback => 0,
            ReaderBackend::Pooled { external_epoch, .. } => external_epoch.load(Ordering::Acquire),
        }
    }

    /// Observe SQLite's `PRAGMA data_version` on a pooled reader connection so external writers
    /// (such as `stet-cli` writing while `stet-vaultd` is live) immediately bump the cache epoch
    /// without per-connection cache thrashing across the pooled handles.
    pub(crate) fn external_epoch(&self) -> Result<u64, StoreError> {
        match &*self.backend {
            ReaderBackend::InMemoryFallback => Ok(0),
            ReaderBackend::Pooled {
                conns,
                ready,
                closed,
                last_seen_dv,
                external_epoch,
            } => {
                let (conn, mut last_dv) = {
                    let mut guard = conns
                        .lock()
                        .map_err(|_| StoreError::Internal("reader pool mutex poisoned".into()))?;
                    loop {
                        if closed.load(Ordering::Acquire) {
                            return Err(StoreError::QueueClosed);
                        }
                        if let Some(entry) = guard.pop() {
                            break entry;
                        }
                        guard = ready.wait(guard).map_err(|_| {
                            StoreError::Internal("reader pool condvar poisoned".into())
                        })?;
                    }
                };
                let dv_res = conn.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0));
                let epoch_val = match dv_res {
                    Ok(dv) => {
                        if dv != last_dv {
                            last_dv = dv;
                        }
                        let mut seen = last_seen_dv.load(Ordering::Acquire);
                        let mut bumped = false;
                        while dv > seen {
                            match last_seen_dv.compare_exchange_weak(
                                seen,
                                dv,
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            ) {
                                Ok(_) => {
                                    bumped = true;
                                    break;
                                }
                                Err(actual) => seen = actual,
                            }
                        }
                        if bumped {
                            external_epoch.fetch_add(1, Ordering::AcqRel) + 1
                        } else {
                            external_epoch.load(Ordering::Acquire)
                        }
                    }
                    Err(err) => {
                        if !closed.load(Ordering::Acquire) {
                            if let Ok(mut guard) = conns.lock() {
                                guard.push((conn, last_dv));
                                ready.notify_one();
                            }
                        }
                        return Err(StoreError::from(err));
                    }
                };
                if !closed.load(Ordering::Acquire) {
                    if let Ok(mut guard) = conns.lock() {
                        guard.push((conn, last_dv));
                        ready.notify_one();
                    }
                }
                Ok(epoch_val)
            }
        }
    }

    /// Execute a read-only closure on a pooled WAL reader connection, or delegate to `writer`
    /// when the vault is `:memory:`.
    pub(crate) fn read<T, F>(&self, writer: &Writer, run: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
    {
        match &*self.backend {
            ReaderBackend::InMemoryFallback => writer.read(run),
            ReaderBackend::Pooled {
                conns,
                ready,
                closed,
                ..
            } => {
                let entry = {
                    let mut guard = conns
                        .lock()
                        .map_err(|_| StoreError::Internal("reader pool mutex poisoned".into()))?;
                    loop {
                        if closed.load(Ordering::Acquire) {
                            return Err(StoreError::QueueClosed);
                        }
                        if let Some(c) = guard.pop() {
                            break c;
                        }
                        guard = ready.wait(guard).map_err(|_| {
                            StoreError::Internal("reader pool condvar poisoned".into())
                        })?;
                    }
                };
                struct ReturnGuard<'a> {
                    backend: &'a ReaderBackend,
                    entry: Option<(Connection, i64)>,
                }
                impl Drop for ReturnGuard<'_> {
                    fn drop(&mut self) {
                        if let (
                            Some(c),
                            ReaderBackend::Pooled {
                                conns,
                                ready,
                                closed,
                                ..
                            },
                        ) = (self.entry.take(), self.backend)
                        {
                            if !closed.load(Ordering::Acquire) {
                                if let Ok(mut guard) = conns.lock() {
                                    guard.push(c);
                                    ready.notify_one();
                                }
                            }
                        }
                    }
                }
                let guard = ReturnGuard {
                    backend: &self.backend,
                    entry: Some(entry),
                };
                run(&guard
                    .entry
                    .as_ref()
                    .expect("checked-out reader connection")
                    .0)
            }
        }
    }

    /// Drain and drop all pooled reader connections so WAL checkpointing can truncate cleanly.
    pub(crate) fn close(&self) {
        if let ReaderBackend::Pooled {
            conns,
            ready,
            closed,
            ..
        } = &*self.backend
        {
            closed.store(true, Ordering::Release);
            if let Ok(mut guard) = conns.lock() {
                guard.clear();
                ready.notify_all();
            }
        }
    }
}

impl Drop for ReaderPool {
    fn drop(&mut self) {
        self.close();
    }
}
