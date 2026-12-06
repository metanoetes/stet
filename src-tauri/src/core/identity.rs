//! The silent identity service (invariant 4: zero-friction onboarding).
//!
//! `ensure_identity` is the whole first-launch story: it mints a seed, seals it under a KEK held in
//! the keychain, and records the human and default-agent public keys. No prompt, no UI, no return
//! value the user ever sees. Private keys are derived on demand and dropped; they are never stored
//! in `keys`, never serialized, and never outlive a call.
//!
//! Unlike `keys` and `seal`, this module touches a `Connection` and a `KeyStore`, so it is a service
//! rather than pure logic. It still takes no clock (the caller passes `now_ms`) and logs nothing.

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use zeroize::Zeroizing;

use super::keys::{self, KeysError};
use super::seal::{self, Key32, SealError, Sealed};
use crate::keychain::{KeyStore, KeychainError, SEED_KEK_REF};

/// The NIP-06 account of the author and of the first (default) agent.
const HUMAN_ACCOUNT: u32 = 0;
const DEFAULT_AGENT_ACCOUNT: u32 = 1;
/// `key_seed.version` this code writes and reads.
const SEED_VERSION: i64 = 1;

#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Keychain(#[from] KeychainError),
    #[error(transparent)]
    Seal(#[from] SealError),
    #[error(transparent)]
    Keys(#[from] KeysError),
    #[error("the keychain has no item {0:?}, so this vault's sealed seed cannot be opened")]
    KekMissing(String),
    #[error("the keychain item for the seed is not a 32-byte key")]
    KekMalformed,
    #[error("the keychain did not return the key it was just given; refusing to seal a seed it could not reopen")]
    KekNotPersisted,
    #[error("stored {role} key (account {account}) does not match the key derived from the sealed seed; refusing to re-key")]
    KeyMismatch { role: String, account: u32 },
    #[error("identity tables are inconsistent: {0}")]
    Inconsistent(&'static str),
}

pub type Result<T> = std::result::Result<T, IdentityError>;

/// Public identity only. Nothing secret is representable here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pub human_pubkey: [u8; 32],
    pub agent_pubkey: [u8; 32],
}

struct SeedRow {
    nonce: [u8; 24],
    sealed: Vec<u8>,
    keychain_ref: String,
}

struct KeyRow {
    role: String,
    account: u32,
    pubkey: [u8; 32],
}

/// Idempotent. First call mints the seed and the two key rows; later calls only verify.
///
/// A mismatch between the sealed seed and the `keys` rows is a hard error: this function never
/// re-keys. Run it before the write queue starts, or on the writer thread, since it writes.
pub fn ensure_identity(conn: &mut Connection, ks: &dyn KeyStore, now_ms: i64) -> Result<Identity> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let identity = match read_seed_row(&tx)? {
        Some(_) => verify(&tx, ks)?,
        None => create(&tx, ks, now_ms)?,
    };
    tx.commit()?;
    Ok(identity)
}

/// The BIP39 recovery phrase for this vault's seed.
///
/// G1: callable only from a Settings-only command (S5). This is the only function in the codebase
/// that yields the mnemonic. It takes the keychain explicitly, reads the DB without writing to it,
/// and never logs or `Debug`-prints. The caller must hand the `Zeroizing<String>` straight to the
/// Settings surface and drop it.
pub fn export_mnemonic(conn: &Connection, ks: &dyn KeyStore) -> Result<Zeroizing<String>> {
    let (entropy, human_pubkey) = open_entropy(conn, ks)?;
    // Recovery must land on the same author key, or the phrase is worthless: prove it before handing it out.
    let seed = keys::seed_from_entropy(&entropy, "")?;
    if keys::human_key(&seed)?.pubkey != human_pubkey {
        return Err(IdentityError::KeyMismatch { role: "human".into(), account: HUMAN_ACCOUNT });
    }
    Ok(keys::mnemonic_from_entropy(&entropy)?)
}

fn read_seed_row(conn: &Connection) -> Result<Option<SeedRow>> {
    let row = conn
        .query_row("SELECT version, nonce, sealed, keychain_ref FROM key_seed WHERE id = 1", [], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, Vec<u8>>(2)?, r.get::<_, String>(3)?))
        })
        .optional()?;
    let Some((version, nonce, sealed, keychain_ref)) = row else { return Ok(None) };
    if version != SEED_VERSION {
        return Err(IdentityError::Inconsistent("unsupported key_seed version"));
    }
    let nonce: [u8; 24] = nonce.try_into().map_err(|_| IdentityError::Inconsistent("key_seed nonce is not 24 bytes"))?;
    Ok(Some(SeedRow { nonce, sealed, keychain_ref }))
}

fn read_key_rows(conn: &Connection) -> Result<Vec<KeyRow>> {
    let mut stmt = conn.prepare("SELECT role, account, pubkey FROM keys ORDER BY key_id")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Vec<u8>>(2)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (role, account, pubkey) = row?;
        let account = u32::try_from(account).map_err(|_| IdentityError::Inconsistent("keys.account out of range"))?;
        let pubkey: [u8; 32] = pubkey.try_into().map_err(|_| IdentityError::Inconsistent("keys.pubkey is not 32 bytes"))?;
        out.push(KeyRow { role, account, pubkey });
    }
    Ok(out)
}

fn load_kek(ks: &dyn KeyStore, reference: &str) -> Result<Key32> {
    let bytes = ks.load_kek(reference)?.ok_or_else(|| IdentityError::KekMissing(reference.to_string()))?;
    let bytes = Zeroizing::new(bytes);
    Key32::from_slice(&bytes).map_err(|_| IdentityError::KekMalformed)
}

/// Unseal the entropy. Returns it with the human pubkey it was bound to (the AAD).
fn open_entropy(conn: &Connection, ks: &dyn KeyStore) -> Result<(Zeroizing<[u8; 32]>, [u8; 32])> {
    let seed_row = read_seed_row(conn)?.ok_or(IdentityError::Inconsistent("no key_seed row"))?;
    let human_pubkey = read_key_rows(conn)?
        .into_iter()
        .find(|k| k.role == "human" && k.account == HUMAN_ACCOUNT)
        .ok_or(IdentityError::Inconsistent("no human key row"))?
        .pubkey;
    let kek = load_kek(ks, &seed_row.keychain_ref)?;
    let sealed = Sealed { nonce: seed_row.nonce, ciphertext: seed_row.sealed };
    let entropy = seal::open(&kek, &sealed, &human_pubkey)?;
    Ok((entropy, human_pubkey))
}

/// A `key_seed` row exists: open it, re-derive every stored key and require an exact match.
fn verify(tx: &Transaction<'_>, ks: &dyn KeyStore) -> Result<Identity> {
    let (entropy, _) = open_entropy(tx, ks)?;
    let seed = keys::seed_from_entropy(&entropy, "")?;

    let mut human = None;
    let mut agent = None;
    for row in read_key_rows(tx)? {
        match (row.role.as_str(), row.account) {
            ("human", HUMAN_ACCOUNT) => human = Some(row.pubkey),
            ("human", _) => return Err(IdentityError::Inconsistent("a human key on a non-zero account")),
            ("agent", 0) => return Err(IdentityError::Inconsistent("an agent key on account 0")),
            ("agent", DEFAULT_AGENT_ACCOUNT) => agent = Some(row.pubkey),
            _ => {}
        }
        if keys::nip06_account(&seed, row.account)?.pubkey != row.pubkey {
            return Err(IdentityError::KeyMismatch { role: row.role, account: row.account });
        }
    }
    Ok(Identity {
        human_pubkey: human.ok_or(IdentityError::Inconsistent("no human key row"))?,
        agent_pubkey: agent.ok_or(IdentityError::Inconsistent("no default agent key row"))?,
    })
}

/// No `key_seed` row: mint everything.
fn create(tx: &Transaction<'_>, ks: &dyn KeyStore, now_ms: i64) -> Result<Identity> {
    if !read_key_rows(tx)?.is_empty() {
        return Err(IdentityError::Inconsistent("keys rows exist but there is no key_seed row"));
    }

    // Reuse a KEK already filed under our reference instead of overwriting it: an earlier run may have
    // stored one and then failed before the DB commit, and clobbering a live item could orphan a seed.
    let kek = match ks.load_kek(SEED_KEK_REF)? {
        Some(existing) => {
            let existing = Zeroizing::new(existing);
            Key32::from_slice(&existing).map_err(|_| IdentityError::KekMalformed)?
        }
        None => {
            let kek = Key32::random();
            ks.store_kek(SEED_KEK_REF, kek.as_bytes())?;
            kek
        }
    };
    // The KEK must be retrievable before we commit a seed that depends on it.
    let back = ks.load_kek(SEED_KEK_REF)?.map(Zeroizing::new);
    if back.as_ref().map(|b| b.as_slice()) != Some(kek.as_bytes().as_slice()) {
        return Err(IdentityError::KekNotPersisted);
    }

    let entropy = keys::new_entropy();
    let seed = keys::seed_from_entropy(&entropy, "")?;
    let human = keys::human_key(&seed)?;
    let agent = keys::agent_key(&seed, DEFAULT_AGENT_ACCOUNT)?;
    let sealed = seal::seal(&kek, &entropy, &human.pubkey)?;

    tx.execute(
        "INSERT INTO key_seed (id, version, nonce, sealed, keychain_ref) VALUES (1, ?1, ?2, ?3, ?4)",
        params![SEED_VERSION, sealed.nonce.as_slice(), sealed.ciphertext, SEED_KEK_REF],
    )?;
    let insert = "INSERT INTO keys (role, account, pubkey, label, created_ms) VALUES (?1, ?2, ?3, ?4, ?5)";
    tx.execute(insert, params!["human", HUMAN_ACCOUNT, human.pubkey.as_slice(), "", now_ms])?;
    tx.execute(insert, params!["agent", DEFAULT_AGENT_ACCOUNT, agent.pubkey.as_slice(), "default agent", now_ms])?;

    Ok(Identity { human_pubkey: human.pubkey, agent_pubkey: agent.pubkey })
}

#[cfg(test)]
include!("identity_tests.rs");
