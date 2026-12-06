use std::path::Path;

use rand::RngCore;
use rusqlite::{Connection, ErrorCode};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use super::{migrate, Result, StoreError};

/// The 32-byte SQLCipher key. Built from raw bytes by whoever owns it: tests use `Key::random()`,
/// the desktop runtime will build it from the OS keychain in S2. Nothing in this crate reads a keychain.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct Key([u8; 32]);

impl Key {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Key(bytes)
    }

    pub fn from_slice(bytes: &[u8]) -> Result<Self> {
        let arr: [u8; 32] = bytes.try_into().map_err(|_| StoreError::KeyLength)?;
        Ok(Key(arr))
    }

    /// Ephemeral key from the OS CSPRNG. Not persisted anywhere.
    pub fn random() -> Self {
        let mut k = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut k);
        Key(k)
    }

    /// Explicit internal copy for background reader threads (both copies remain `ZeroizeOnDrop`).
    pub(crate) fn duplicate(&self) -> Self {
        Key(self.0)
    }

    /// SQLCipher raw-key pragma value, `x'<64 hex>'`: skips the passphrase KDF.
    fn pragma_value(&self) -> Zeroizing<String> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut s = Zeroizing::new(String::with_capacity(67));
        s.push_str("x'");
        for b in self.0 {
            s.push(HEX[(b >> 4) as usize] as char);
            s.push(HEX[(b & 0xf) as usize] as char);
        }
        s.push('\'');
        s
    }
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(<redacted>)")
    }
}

/// Open (creating if absent) the encrypted database at `path`, set pragmas, migrate to latest.
pub fn open(path: &Path, key: &Key) -> Result<Connection> {
    init(Connection::open(path)?, key, true)
}

/// In-memory database, same sequence. WAL does not apply to `:memory:`, so that pragma is not asserted.
pub fn open_memory(key: &Key) -> Result<Connection> {
    init(Connection::open_in_memory()?, key, false)
}

/// A second connection for reads (`load_doc`), keyed like the writer's. It never migrates, never changes the
/// journal mode, and `query_only` makes any write attempt an error, so the writer thread stays the only writer.
/// WAL readers see exactly the committed rows (`queue_acks_after_commit` demonstrates it).
pub fn open_reader(path: &Path, key: &Key) -> Result<Connection> {
    let conn = Connection::open(path)?;
    unlock(&conn, key)?;
    conn.pragma_update(None, "query_only", true)?;
    conn.pragma_update(None, "foreign_keys", true)?;
    Ok(conn)
}

/// `PRAGMA key`, the fail-closed SQLCipher check, and the first real read (a wrong key surfaces here).
fn unlock(conn: &Connection, key: &Key) -> Result<()> {
    // SQLCipher needs the key before the first statement that touches the file.
    let pragma = Zeroizing::new(format!("PRAGMA key = \"{}\";", key.pragma_value().as_str()));
    conn.execute_batch(pragma.as_str())?;

    // Fails closed if the linked sqlite is plain SQLite: PRAGMA key would be a silent no-op there.
    let cipher: Option<String> = match conn.query_row("PRAGMA cipher_version", [], |r| r.get(0)) {
        Ok(v) => Some(v),
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(e) => return Err(e.into()),
    };
    if cipher.as_deref().map_or(true, str::is_empty) {
        return Err(StoreError::NotSqlcipher);
    }

    // First real read: a wrong key (or a plaintext file) surfaces here as SQLITE_NOTADB.
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0))
        .map_err(|e| match e.sqlite_error_code() {
            Some(ErrorCode::NotADatabase) => StoreError::BadKey,
            _ => StoreError::Sqlite(e),
        })?;
    Ok(())
}

fn init(mut conn: Connection, key: &Key, file_backed: bool) -> Result<Connection> {
    unlock(&conn, key)?;

    if file_backed {
        let mode: String = conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(StoreError::Pragma { pragma: "journal_mode", expected: "wal", got: mode });
        }
    }
    // FULL is what lets a DurableAck mean "fsynced".
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.pragma_update(None, "foreign_keys", true)?;

    migrate::to_latest(&mut conn)?;
    Ok(conn)
}

#[derive(Debug, PartialEq, Eq)]
pub struct PragmaState {
    pub journal_mode: String,
    /// 0 OFF, 1 NORMAL, 2 FULL, 3 EXTRA
    pub synchronous: i64,
    pub foreign_keys: bool,
}

pub fn pragma_state(conn: &Connection) -> Result<PragmaState> {
    Ok(PragmaState {
        journal_mode: conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?,
        synchronous: conn.pragma_query_value(None, "synchronous", |r| r.get(0))?,
        foreign_keys: conn.pragma_query_value(None, "foreign_keys", |r| r.get(0))?,
    })
}
