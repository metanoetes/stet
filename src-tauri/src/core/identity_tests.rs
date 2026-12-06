// Included into `identity` by `include!` so the tests are addressable as `identity::<name>`.
// Every keychain here is `EphemeralStore` (cfg(test) only): nothing reaches the OS keychain (G2).

use std::path::Path;

use crate::keychain::EphemeralStore;
use crate::store::{self, Key};

const NOW: i64 = 1_700_000_000_000;

fn mem() -> Connection {
    store::open_memory(&Key::random()).unwrap()
}

fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
}

fn key_rows(conn: &Connection) -> Vec<(String, i64, Vec<u8>, String, Option<i64>, i64)> {
    let mut stmt = conn
        .prepare("SELECT role, account, pubkey, label, retired_ms, created_ms FROM keys ORDER BY key_id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

fn seed_row_bytes(conn: &Connection) -> (Vec<u8>, Vec<u8>, String) {
    conn.query_row("SELECT nonce, sealed, keychain_ref FROM key_seed", [], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })
    .unwrap()
}

/// The entropy behind a vault, recovered the long way (test-only; production has `export_mnemonic`).
fn entropy_of(conn: &Connection, ks: &dyn KeyStore) -> Zeroizing<[u8; 32]> {
    open_entropy(conn, ks).unwrap().0
}

#[test]
fn silent_first_run_creates_exactly_two_keys() {
    let mut conn = mem();
    let ks = EphemeralStore::new();
    assert_eq!(count(&conn, "key_seed"), 0);
    assert_eq!(count(&conn, "keys"), 0);

    let id = ensure_identity(&mut conn, &ks, NOW).unwrap();

    assert_eq!(count(&conn, "key_seed"), 1);
    assert_eq!(count(&conn, "keys"), 2);
    let human: i64 = conn.query_row("SELECT count(*) FROM keys WHERE role='human' AND account=0", [], |r| r.get(0)).unwrap();
    let agent: i64 = conn.query_row("SELECT count(*) FROM keys WHERE role='agent' AND account=1", [], |r| r.get(0)).unwrap();
    assert_eq!((human, agent), (1, 1));

    let rows = key_rows(&conn);
    assert_eq!(rows[0].2, id.human_pubkey);
    assert_eq!(rows[1].2, id.agent_pubkey);
    assert_ne!(id.human_pubkey, id.agent_pubkey);
    assert_eq!(rows[1].3, "default agent");
    assert!(rows.iter().all(|r| r.4.is_none() && r.5 == NOW), "not retired, stamped with the caller's clock");

    // The KEK went to the keychain under the documented reference, and only that.
    assert_eq!(ks.len(), 1);
    assert_eq!(seed_row_bytes(&conn).2, "stet.seed.v1");
    assert_eq!(ks.load_kek("stet.seed.v1").unwrap().unwrap().len(), 32);
}

#[test]
fn second_run_adds_no_rows() {
    let mut conn = mem();
    let ks = EphemeralStore::new();
    let first = ensure_identity(&mut conn, &ks, NOW).unwrap();
    let seed_before = seed_row_bytes(&conn);
    let keys_before = key_rows(&conn);
    let kek_before = ks.load_kek("stet.seed.v1").unwrap();

    let second = ensure_identity(&mut conn, &ks, NOW + 1).unwrap();

    assert_eq!(first, second);
    assert_eq!((count(&conn, "key_seed"), count(&conn, "keys")), (1, 2));
    assert_eq!(seed_row_bytes(&conn), seed_before, "sealed seed untouched");
    assert_eq!(key_rows(&conn), keys_before, "key rows untouched");
    assert_eq!(ks.load_kek("stet.seed.v1").unwrap(), kek_before, "KEK untouched");
    assert_eq!(ks.len(), 1);
}

#[test]
fn seed_mismatch_is_an_error() {
    let ks = EphemeralStore::new();

    // (a) the human row points at a different pubkey: the AAD no longer matches, so the seed will not open.
    let mut conn = mem();
    ensure_identity(&mut conn, &ks, NOW).unwrap();
    let seed_before = seed_row_bytes(&conn);
    conn.execute("UPDATE keys SET pubkey = ?1 WHERE role = 'human'", [[0x77u8; 32].as_slice()]).unwrap();
    let rows_before = key_rows(&conn);
    assert!(matches!(ensure_identity(&mut conn, &ks, NOW), Err(IdentityError::Seal(SealError::Open))));
    assert_eq!(key_rows(&conn), rows_before, "no silent re-key");
    assert_eq!(seed_row_bytes(&conn), seed_before, "no silent re-seal");

    // (b) the agent row points at a different pubkey: the seed opens, derivation disagrees.
    let ks = EphemeralStore::new();
    let mut conn = mem();
    ensure_identity(&mut conn, &ks, NOW).unwrap();
    conn.execute("UPDATE keys SET pubkey = ?1 WHERE role = 'agent'", [[0x55u8; 32].as_slice()]).unwrap();
    let rows_before = key_rows(&conn);
    assert!(matches!(
        ensure_identity(&mut conn, &ks, NOW),
        Err(IdentityError::KeyMismatch { account: 1, .. })
    ));
    assert_eq!(key_rows(&conn), rows_before);
    assert_eq!(count(&conn, "key_seed"), 1);

    // (c) the keychain lost the KEK: refuse, and above all do not mint a second seed.
    let ks = EphemeralStore::new();
    let mut conn = mem();
    ensure_identity(&mut conn, &ks, NOW).unwrap();
    let seed_before = seed_row_bytes(&conn);
    let empty = EphemeralStore::new();
    assert!(matches!(ensure_identity(&mut conn, &empty, NOW), Err(IdentityError::KekMissing(_))));
    assert_eq!(seed_row_bytes(&conn), seed_before);
    assert_eq!(empty.len(), 0, "a failed verify must not write a new KEK");

    // (d) a different KEK in the keychain: refuse.
    let wrong = EphemeralStore::new();
    wrong.store_kek("stet.seed.v1", &[9; 32]).unwrap();
    assert!(matches!(ensure_identity(&mut conn, &wrong, NOW), Err(IdentityError::Seal(SealError::Open))));

    // (e) key rows with no seed: refuse to mint alongside them.
    let ks = EphemeralStore::new();
    let mut conn = mem();
    ensure_identity(&mut conn, &ks, NOW).unwrap();
    conn.execute("DELETE FROM key_seed", []).unwrap();
    assert!(matches!(ensure_identity(&mut conn, &EphemeralStore::new(), NOW), Err(IdentityError::Inconsistent(_))));
    assert_eq!(count(&conn, "key_seed"), 0);
}

#[test]
fn an_orphaned_kek_is_reused_not_overwritten() {
    // An earlier run stored a KEK, then died before the DB commit. The next run must adopt it.
    let ks = EphemeralStore::new();
    ks.store_kek("stet.seed.v1", &[3; 32]).unwrap();
    let mut conn = mem();
    ensure_identity(&mut conn, &ks, NOW).unwrap();
    assert_eq!(ks.load_kek("stet.seed.v1").unwrap().unwrap(), vec![3; 32]);

    // A malformed item is an error, not something to paper over.
    let bad = EphemeralStore::new();
    bad.store_kek("stet.seed.v1", &[3; 7]).unwrap();
    let mut conn = mem();
    assert!(matches!(ensure_identity(&mut conn, &bad, NOW), Err(IdentityError::KekMalformed)));
    assert_eq!(count(&conn, "key_seed") + count(&conn, "keys"), 0);
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

fn read_if_exists(p: &Path) -> Vec<u8> {
    std::fs::read(p).unwrap_or_default()
}

#[test]
fn no_plaintext_secret_in_db() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stet.db");
    let wal = dir.path().join("stet.db-wal");
    let ks = EphemeralStore::new();

    let mut conn = store::open(&path, &Key::random()).unwrap();
    ensure_identity(&mut conn, &ks, NOW).unwrap();

    // What a thief would be hunting for.
    let entropy = entropy_of(&conn, &ks);
    let entropy_hex = keys::hex(&*entropy);
    let phrase = export_mnemonic(&conn, &ks).unwrap();

    // 1. The raw files, read while the connection is live (the -wal holds the uncheckpointed writes) ...
    let live_main = read_if_exists(&path);
    let live_wal = read_if_exists(&wal);
    assert!(!live_wal.is_empty(), "expected the -wal to hold the first-run writes");
    // ... and the SQLCipher layer means these hits would be coincidence, so also check the *decrypted* view:
    // 2. every value the keyed connection can read out of the identity tables.
    let mut decrypted = Vec::new();
    for sql in ["SELECT nonce, sealed, keychain_ref FROM key_seed", "SELECT role, account, pubkey, label FROM keys"] {
        let mut stmt = conn.prepare(sql).unwrap();
        let n = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for i in 0..n {
                match row.get_ref(i).unwrap() {
                    rusqlite::types::ValueRef::Blob(b) => decrypted.extend_from_slice(b),
                    rusqlite::types::ValueRef::Text(t) => decrypted.extend_from_slice(t),
                    rusqlite::types::ValueRef::Integer(i) => decrypted.extend_from_slice(&i.to_le_bytes()),
                    _ => {}
                }
            }
        }
    }
    // Control: the scanner does find a needle that is present.
    assert!(contains(&decrypted, b"stet.seed.v1"), "scanner control failed");
    assert!(contains(&decrypted, &key_rows(&conn)[0].2), "scanner control failed");

    drop(conn);
    let closed_main = read_if_exists(&path);
    let closed_wal = read_if_exists(&wal);

    let needles: [(&str, &[u8]); 3] =
        [("entropy bytes", &entropy[..]), ("entropy hex", entropy_hex.as_bytes()), ("mnemonic", phrase.as_bytes())];
    for (what, needle) in needles {
        for (where_, hay) in [
            ("main (live)", &live_main),
            ("-wal (live)", &live_wal),
            ("main (closed)", &closed_main),
            ("-wal (closed)", &closed_wal),
            ("decrypted identity columns", &decrypted),
        ] {
            assert!(!contains(hay, needle), "{what} found in {where_}");
        }
    }
    // The first mnemonic word followed by the second, as a coarser probe for the phrase.
    let first_two = phrase.split(' ').take(2).collect::<Vec<_>>().join(" ");
    assert!(!contains(&decrypted, first_two.as_bytes()));

    // And the sealed column is not the entropy (it is ciphertext plus a tag: 48 bytes).
    let conn = store::open(&path, &Key::from_bytes([0; 32]));
    assert!(conn.is_err(), "sanity: the file really is keyed");
}

#[test]
fn sealed_column_is_not_the_entropy() {
    let mut conn = mem();
    let ks = EphemeralStore::new();
    ensure_identity(&mut conn, &ks, NOW).unwrap();
    let entropy = entropy_of(&conn, &ks);
    let (nonce, sealed, _) = seed_row_bytes(&conn);
    assert_eq!(nonce.len(), 24);
    assert_eq!(sealed.len(), 48);
    assert_ne!(&sealed[..32], &entropy[..]);
    assert!(!contains(&sealed, &entropy[..]));
}

#[test]
fn export_roundtrips_to_the_same_human_key() {
    let mut conn = mem();
    let ks = EphemeralStore::new();
    let id = ensure_identity(&mut conn, &ks, NOW).unwrap();

    let phrase = export_mnemonic(&conn, &ks).unwrap();
    assert_eq!(phrase.split(' ').count(), 24);

    // Recovery on a fresh machine: only the words.
    let entropy = keys::entropy_from_mnemonic(&phrase).unwrap();
    let seed = keys::seed_from_mnemonic(&phrase, "").unwrap();
    assert_eq!(keys::human_key(&seed).unwrap().pubkey, id.human_pubkey);
    assert_eq!(keys::agent_key(&seed, 1).unwrap().pubkey, id.agent_pubkey);
    assert_eq!(*entropy, *entropy_of(&conn, &ks));

    // Export reads; it writes nothing.
    assert_eq!((count(&conn, "key_seed"), count(&conn, "keys")), (1, 2));

    // Without the KEK there is no export, and nothing is created trying.
    let empty = EphemeralStore::new();
    assert!(matches!(export_mnemonic(&conn, &empty), Err(IdentityError::KekMissing(_))));
    assert_eq!(empty.len(), 0);

    // Before first run there is nothing to export.
    assert!(matches!(export_mnemonic(&mem(), &ks), Err(IdentityError::Inconsistent(_))));
}

#[test]
fn identity_and_errors_carry_no_secrets() {
    let mut conn = mem();
    let ks = EphemeralStore::new();
    let id = ensure_identity(&mut conn, &ks, NOW).unwrap();
    let entropy = entropy_of(&conn, &ks);
    let kek = ks.load_kek("stet.seed.v1").unwrap().unwrap();
    let dump = format!("{id:?} {:?} {:?}", seal::Key32::from_slice(&kek).unwrap(), IdentityError::KekMalformed);
    assert!(!dump.contains(&keys::hex(&*entropy)));
    assert!(!dump.contains(&keys::hex(&kek)));
    assert!(dump.contains("<redacted>"));
}
