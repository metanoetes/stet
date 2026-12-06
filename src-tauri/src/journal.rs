use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub anchor: i64,
    pub head: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TraceEvent {
    pub id: String,
    pub seq: u64,
    pub t: f64,
    pub origin: String,
    pub kind: String,
    pub from: i64,
    pub to: i64,
    pub inserted: String,
    pub deleted: String,
    pub selection: Selection,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub reversal_of: Option<String>,
}

const KNOWN_ORIGINS: &[&str] = &[
    "human", "model", "import", "external", "system", "undo", "redo",
];
const KNOWN_KINDS: &[&str] = &[
    "insert", "delete", "replace", "paste", "select", "composition", "reversal",
];

const MAGIC: &str = "STET1 ";
const ARGON2_M_KIB: u32 = 8192;
const ARGON2_T: u32 = 2;
const ARGON2_P: u32 = 1;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const KEY_LEN: usize = 32;

#[derive(Debug, Serialize, Deserialize)]
struct VaultHeader {
    v: u8,
    kdf: String,
    m: u32,
    t: u32,
    p: u32,
    salt: String,
    #[serde(rename = "wrapNonce")]
    wrap_nonce: String,
    wrap: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadResult {
    pub events: Vec<TraceEvent>,
    pub last_valid_seq: u64,
    pub quarantined: bool,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub undecryptable: bool,
}

pub struct Journal {
    pub path: PathBuf,
    last_acked_seq: std::sync::Mutex<u64>,
    data_key: std::sync::Mutex<Option<[u8; KEY_LEN]>>,
}

fn seal(key: &[u8; KEY_LEN], plaintext: &[u8]) -> std::io::Result<String> {
    let cipher = XChaCha20Poly1305::new(Key::from_slice(key));
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = XNonce::from_slice(&nonce_bytes);
    let ct = cipher
        .encrypt(nonce, plaintext)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "seal failed"))?;
    let mut blob = nonce_bytes.to_vec();
    blob.extend_from_slice(&ct);
    Ok(B64.encode(blob))
}

fn open(key: &[u8; KEY_LEN], b64: &str) -> std::io::Result<Vec<u8>> {
    let blob = B64
        .decode(b64.trim())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad base64"))?;
    if blob.len() < NONCE_LEN {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "envelope too short",
        ));
    }
    let (nonce_bytes, ct) = blob.split_at(NONCE_LEN);
    let cipher = XChaCha20Poly1305::new(Key::from_slice(key));
    let pt = cipher
        .decrypt(XNonce::from_slice(nonce_bytes), ct)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "auth failed"))?;
    Ok(pt)
}

fn derive_wrap_key(salt: &[u8], password: &str, m: u32, t: u32, p: u32) -> std::io::Result<[u8; KEY_LEN]> {
    let params = Params::new(m, t, p, Some(KEY_LEN)).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid argon2 params")
    })?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = [0u8; KEY_LEN];
    argon
        .hash_password_into(password.as_bytes(), salt, &mut out)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "argon2 derive failed"))?;
    Ok(out)
}

impl Journal {
    /// Construct a Journal handle. Touches no disk.
    pub fn new(path: impl AsRef<Path>) -> Self {
        Journal {
            path: path.as_ref().to_path_buf(),
            last_acked_seq: std::sync::Mutex::new(0),
            data_key: std::sync::Mutex::new(None),
        }
    }

    /// Create an encrypted vault. Fails if the file exists with content.
    pub fn init(&self, password: &str) -> std::io::Result<()> {
        if password.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "password must not be empty",
            ));
        }
        if self.path.exists() {
            let f = File::open(&self.path)?;
            for line in BufReader::new(f).lines() {
                let line = line?;
                if !line.trim().is_empty() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "journal exists; refusing to clobber",
                    ));
                }
            }
        }
        let mut data_key = [0u8; KEY_LEN];
        rand::rngs::OsRng.fill_bytes(&mut data_key);
        let mut salt = [0u8; SALT_LEN];
        rand::rngs::OsRng.fill_bytes(&mut salt);
        let wrap_key = derive_wrap_key(&salt, password, ARGON2_M_KIB, ARGON2_T, ARGON2_P)?;
        let wrap = seal(&wrap_key, data_key.as_ref())?;
        let wrap_nonce = {
            let blob = B64.decode(&wrap).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "wrap encode")
            })?;
            B64.encode(&blob[..NONCE_LEN])
        };
        let header = VaultHeader {
            v: 1,
            kdf: "argon2id".to_string(),
            m: ARGON2_M_KIB,
            t: ARGON2_T,
            p: ARGON2_P,
            salt: B64.encode(salt),
            wrap_nonce,
            wrap,
        };
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)?;
        let mut line = format!("{MAGIC}{}", serde_json::to_string(&header).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, e)
        })?);
        line.push('\n');
        f.write_all(line.as_bytes())?;
        f.flush()?;
        f.sync_all()?;
        *self.data_key.lock().unwrap() = Some(data_key);
        *self.last_acked_seq.lock().unwrap() = 0;
        Ok(())
    }

    /// Unlock the vault with a password. Never deletes the file.
    pub fn unlock(&self, password: &str) -> std::io::Result<LoadResult> {
        // Drop any key from a prior successful unlock first: a wrong
        // password on re-unlock must never silently keep using the old key.
        *self.data_key.lock().unwrap() = None;
        let header = match self.read_header() {
            Some(h) => h,
            None => {
                return Ok(LoadResult {
                    events: vec![],
                    last_valid_seq: 0,
                    quarantined: false,
                    locked: false,
                    undecryptable: true,
                })
            }
        };
        let salt = match B64.decode(&header.salt) {
            Ok(s) if s.len() == SALT_LEN => s,
            _ => {
                return Ok(LoadResult {
                    events: vec![],
                    last_valid_seq: 0,
                    quarantined: false,
                    locked: false,
                    undecryptable: true,
                })
            }
        };
        let wrap_key = match derive_wrap_key(&salt, password, header.m, header.t, header.p) {
            Ok(k) => k,
            Err(_) => {
                return Ok(LoadResult {
                    events: vec![],
                    last_valid_seq: 0,
                    quarantined: false,
                    locked: false,
                    undecryptable: true,
                })
            }
        };
        let data_key_vec = match open(&wrap_key, &header.wrap) {
            Ok(k) if k.len() == KEY_LEN => k,
            _ => {
                return Ok(LoadResult {
                    events: vec![],
                    last_valid_seq: 0,
                    quarantined: false,
                    locked: false,
                    undecryptable: true,
                })
            }
        };
        let mut key = [0u8; KEY_LEN];
        key.copy_from_slice(&data_key_vec);
        *self.data_key.lock().unwrap() = Some(key);
        self.load()
    }

    /// Drop the in-memory data key (zeroed first). Append after lock
    /// fails exactly like append before unlock.
    pub fn lock(&self) {
        let mut guard = self.data_key.lock().unwrap();
        if let Some(k) = guard.as_mut() {
            for b in k.iter_mut() {
                *b = 0;
            }
        }
        *guard = None;
    }

    fn read_header(&self) -> Option<VaultHeader> {
        if !self.path.exists() {
            return None;
        }
        let f = File::open(&self.path).ok()?;
        for line in BufReader::new(f).lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => return None,
            };
            if line.trim().is_empty() {
                continue;
            }
            if !line.starts_with(MAGIC) {
                return None;
            }
            return serde_json::from_str(&line[MAGIC.len()..]).ok();
        }
        None
    }

    fn file_is_vault(&self) -> bool {
        if !self.path.exists() {
            return false;
        }
        let f = match File::open(&self.path) {
            Ok(f) => f,
            Err(_) => return false,
        };
        for line in BufReader::new(f).lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => return false,
            };
            if line.trim().is_empty() {
                continue;
            }
            return line.starts_with(MAGIC);
        }
        false
    }

    /// Append one event. Durable: flush + sync_all.
    pub fn append(&self, ev: &TraceEvent) -> std::io::Result<()> {
        let key = self.data_key.lock().unwrap().clone();
        match key {
            Some(k) => {
                let json = serde_json::to_string(ev)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                let envelope = seal(&k, json.as_bytes())?;
                let mut f = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)?;
                let mut line = envelope;
                line.push('\n');
                f.write_all(line.as_bytes())?;
                f.flush()?;
                f.sync_all()?;
            }
            None => {
                if self.file_is_vault() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "journal is locked",
                    ));
                }
                let mut f = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)?;
                let mut line = serde_json::to_string(ev)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                line.push('\n');
                f.write_all(line.as_bytes())?;
                f.flush()?;
                f.sync_all()?;
            }
        }
        let mut ack = self.last_acked_seq.lock().unwrap();
        if ev.seq > *ack {
            *ack = ev.seq;
        }
        Ok(())
    }

    /// Dual-mode load: plaintext JSONL or encrypted vault.
    pub fn load(&self) -> std::io::Result<LoadResult> {
        if !self.path.exists() {
            return Ok(LoadResult {
                events: vec![],
                last_valid_seq: 0,
                quarantined: false,
                locked: false,
                undecryptable: false,
            });
        }
        let f = File::open(&self.path)?;
        let key = self.data_key.lock().unwrap().clone();
        let mut events = Vec::new();
        let mut last_valid_seq = 0u64;
        let mut quarantined = false;
        let mut first_line = true;
        let locked = false;
        for line in BufReader::new(f).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if first_line {
                first_line = false;
                if line.starts_with(MAGIC) {
                    match key {
                        None => {
                            return Ok(LoadResult {
                                events: vec![],
                                last_valid_seq: 0,
                                quarantined: false,
                                locked: true,
                                undecryptable: false,
                            });
                        }
                        Some(_) => {
                            // fall through to envelope decryption below
                        }
                    }
                }
            }
            if line.starts_with(MAGIC) {
                // header line (only meaningful as first, but tolerate position)
                continue;
            }
            let parsed: Option<TraceEvent> = match key {
                Some(ref k) => match open(k, &line) {
                    Ok(pt) => String::from_utf8(pt)
                        .ok()
                        .and_then(|s| serde_json::from_str(&s).ok()),
                    Err(_) => None,
                },
                None => serde_json::from_str(&line).ok(),
            };
            match parsed {
                Some(ev) => {
                    if !KNOWN_ORIGINS.contains(&ev.origin.as_str())
                        || !KNOWN_KINDS.contains(&ev.kind.as_str())
                    {
                        quarantined = true;
                        break;
                    }
                    if ev.seq <= last_valid_seq {
                        quarantined = true;
                        break;
                    }
                    last_valid_seq = ev.seq;
                    events.push(ev);
                }
                None => {
                    quarantined = true;
                    break;
                }
            }
        }
        *self.last_acked_seq.lock().unwrap() = last_valid_seq;
        Ok(LoadResult {
            events,
            last_valid_seq,
            quarantined,
            locked,
            undecryptable: false,
        })
    }

    pub fn last_acked_seq(&self) -> u64 {
        *self.last_acked_seq.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(seq: u64, kind: &str, inserted: &str) -> TraceEvent {
        TraceEvent {
            id: format!("evt-{seq}"),
            seq,
            t: 1234.0,
            origin: "human".to_string(),
            kind: kind.to_string(),
            from: 0,
            to: 0,
            inserted: inserted.to_string(),
            deleted: String::new(),
            selection: Selection { anchor: 0, head: 0 },
            reversal_of: None,
        }
    }

    #[test]
    fn roundtrip_insert_event() {
        let dir = tempfile::tempdir().unwrap();
        let j = Journal::new(dir.path().join("t.jsonl"));
        j.append(&ev(1, "insert", "hello")).unwrap();
        let r = j.load().unwrap();
        assert!(!r.quarantined);
        assert_eq!(r.events.len(), 1);
        assert_eq!(r.events[0].inserted, "hello");
        assert_eq!(r.last_valid_seq, 1);
        assert_eq!(j.last_acked_seq(), 1);
    }

    #[test]
    fn two_appends_load_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let j = Journal::new(dir.path().join("t.jsonl"));
        j.append(&ev(1, "insert", "a")).unwrap();
        j.append(&ev(2, "insert", "b")).unwrap();
        let r = j.load().unwrap();
        assert!(!r.quarantined);
        assert_eq!(r.events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(j.last_acked_seq(), 2);
    }

    #[test]
    fn malformed_third_line_quarantines() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let j = Journal::new(&p);
        j.append(&ev(1, "insert", "a")).unwrap();
        j.append(&ev(2, "insert", "b")).unwrap();
        drop(j);
        {
            use std::io::Write;
            let mut f = OpenOptions::new().append(true).open(&p).unwrap();
            writeln!(f, "{{not json").unwrap();
        }
        let j = Journal::new(&p);
        let r = j.load().unwrap();
        assert!(r.quarantined);
        assert_eq!(r.events.len(), 2);
        assert_eq!(r.last_valid_seq, 2);
        assert_eq!(j.last_acked_seq(), 2);
    }

    #[test]
    fn unknown_kind_quarantines() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let j = Journal::new(&p);
        j.append(&ev(1, "insert", "a")).unwrap();
        drop(j);
        {
            use std::io::Write;
            let mut f = OpenOptions::new().append(true).open(&p).unwrap();
            let mut e = ev(2, "teleport", "x");
            e.id = "bad".into();
            writeln!(f, "{}", serde_json::to_string(&e).unwrap()).unwrap();
        }
        let j = Journal::new(&p);
        let r = j.load().unwrap();
        assert!(r.quarantined);
        assert_eq!(r.events.len(), 1);
        assert_eq!(r.last_valid_seq, 1);
    }

    #[test]
    fn trailing_blank_line_loads_clean() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let j = Journal::new(&p);
        j.append(&ev(1, "insert", "a")).unwrap();
        j.append(&ev(2, "insert", "b")).unwrap();
        drop(j);
        {
            use std::io::Write;
            let mut f = OpenOptions::new().append(true).open(&p).unwrap();
            writeln!(f).unwrap(); // trailing blank line
            writeln!(f, "   ").unwrap(); // whitespace-only line
        }
        let j = Journal::new(&p);
        let r = j.load().unwrap();
        assert!(!r.quarantined);
        assert_eq!(r.events.len(), 2);
        assert_eq!(r.last_valid_seq, 2);
    }

    #[test]
    fn seq_going_backwards_quarantines() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let j = Journal::new(&p);
        j.append(&ev(1, "insert", "a")).unwrap();
        j.append(&ev(2, "insert", "b")).unwrap();
        drop(j);
        {
            use std::io::Write;
            let mut f = OpenOptions::new().append(true).open(&p).unwrap();
            writeln!(f, "{}", serde_json::to_string(&ev(2, "insert", "dup")).unwrap()).unwrap();
        }
        let j = Journal::new(&p);
        let r = j.load().unwrap();
        assert!(r.quarantined);
        assert_eq!(r.events.len(), 2);
        assert_eq!(r.last_valid_seq, 2);
    }

    #[test]
    fn unknown_origin_quarantines() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let j = Journal::new(&p);
        j.append(&ev(1, "insert", "a")).unwrap();
        drop(j);
        {
            use std::io::Write;
            let mut f = OpenOptions::new().append(true).open(&p).unwrap();
            let mut e = ev(2, "insert", "x");
            e.origin = "gremlin".into();
            writeln!(f, "{}", serde_json::to_string(&e).unwrap()).unwrap();
        }
        let j = Journal::new(&p);
        let r = j.load().unwrap();
        assert!(r.quarantined);
        assert_eq!(r.events.len(), 1);
    }

    #[test]
    fn reversal_field_serializes_as_reversal_of_camel_case() {
        let mut e = ev(3, "reversal", "put-back");
        e.reversal_of = Some("evt-1".to_string());
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"reversalOf\""), "json was: {json}");
        assert!(!json.contains("reversal_of"));
        let back: TraceEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(back, e);
        assert_eq!(back.reversal_of.as_deref(), Some("evt-1"));
    }

    #[test]
    fn load_seeds_last_acked_seq() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let j = Journal::new(&p);
        j.append(&ev(1, "insert", "a")).unwrap();
        j.append(&ev(2, "insert", "b")).unwrap();
        drop(j);
        let j2 = Journal::new(&p);
        assert_eq!(j2.last_acked_seq(), 0); // new() touches no disk
        j2.load().unwrap();
        assert_eq!(j2.last_acked_seq(), 2); // seeded by load()
    }

    // ---- Slice 2b: encryption tests ----

    #[test]
    fn encrypt_append_load_roundtrip_with_password() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let j = Journal::new(&p);
        j.init("correct horse").unwrap();
        j.append(&ev(1, "insert", "secret a")).unwrap();
        j.append(&ev(2, "insert", "secret b")).unwrap();
        drop(j);
        // Fresh handle on the same path: locked until unlocked.
        let j2 = Journal::new(&p);
        let locked = j2.load().unwrap();
        assert!(locked.locked);
        assert!(!locked.quarantined);
        assert!(!locked.undecryptable);
        assert!(locked.events.is_empty());
        let r = j2.unlock("correct horse").unwrap();
        assert!(!r.quarantined);
        assert!(!r.locked);
        assert!(!r.undecryptable);
        assert_eq!(r.events.len(), 2);
        assert_eq!(r.events[0].inserted, "secret a");
        assert_eq!(r.events[1].inserted, "secret b");
        assert_eq!(r.last_valid_seq, 2);
        assert_eq!(j2.last_acked_seq(), 2);
    }

    #[test]
    fn wrong_password_is_undecryptable_and_file_survives() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let j = Journal::new(&p);
        j.init("right").unwrap();
        j.append(&ev(1, "insert", "x")).unwrap();
        drop(j);
        let size_before = std::fs::metadata(&p).unwrap().len();
        let j2 = Journal::new(&p);
        let r = j2.unlock("wrong").unwrap();
        assert!(r.undecryptable);
        assert!(!r.locked);
        assert!(!r.quarantined);
        assert!(r.events.is_empty());
        assert_eq!(r.last_valid_seq, 0);
        assert!(p.exists());
        let first = BufReader::new(File::open(&p).unwrap())
            .lines()
            .next()
            .unwrap()
            .unwrap();
        assert!(first.starts_with("STET1 "));
        let size_after = std::fs::metadata(&p).unwrap().len();
        assert!(size_after >= size_before);
        assert!(size_after > 0);
    }

    #[test]
    fn malformed_envelope_quarantines_earlier_events() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let j = Journal::new(&p);
        j.init("pw").unwrap();
        j.append(&ev(1, "insert", "a")).unwrap();
        j.append(&ev(2, "insert", "b")).unwrap();
        drop(j);
        {
            use std::io::Write;
            let mut f = OpenOptions::new().append(true).open(&p).unwrap();
            writeln!(f, "garbage-not-base64-envelope!!!").unwrap();
        }
        let j2 = Journal::new(&p);
        let r = j2.unlock("pw").unwrap();
        assert!(!r.undecryptable);
        assert!(r.quarantined);
        assert_eq!(r.events.len(), 2);
        assert_eq!(r.last_valid_seq, 2);
        assert_eq!(j2.last_acked_seq(), 2);
    }

    // ---- init must never clobber existing content ----

    #[test]
    fn init_refuses_existing_plaintext_jsonl_and_leaves_it_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let j = Journal::new(&p);
        j.append(&ev(1, "insert", "a")).unwrap();
        drop(j);
        let before = std::fs::read(&p).unwrap();
        let j2 = Journal::new(&p);
        let err = j2.init("pw").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&p).unwrap(), before);
        // And a subsequent load still reads the plaintext log.
        let r = j2.load().unwrap();
        assert!(!r.quarantined);
        assert_eq!(r.events.len(), 1);
    }

    #[test]
    fn init_refuses_existing_vault_and_leaves_it_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let j = Journal::new(&p);
        j.init("original").unwrap();
        j.append(&ev(1, "insert", "x")).unwrap();
        drop(j);
        let before = std::fs::read(&p).unwrap();
        let j2 = Journal::new(&p);
        let err = j2.init("other").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&p).unwrap(), before);
        // The original vault still unlocks with its own password.
        let r = j2.unlock("original").unwrap();
        assert!(!r.undecryptable);
        assert_eq!(r.events.len(), 1);
    }

    #[test]
    fn init_allows_whitespace_only_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        std::fs::write(&p, "\n   \n\n").unwrap();
        let j = Journal::new(&p);
        j.init("pw").unwrap();
        let first = BufReader::new(File::open(&p).unwrap())
            .lines()
            .next()
            .unwrap()
            .unwrap();
        assert!(first.starts_with("STET1 "));
        let locked = Journal::new(&p);
        assert!(locked.load().unwrap().locked);
    }

    // ---- Slice 7: lock() ----

    #[test]
    fn lock_drops_key_append_fails_unlock_again_works() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        let j = Journal::new(&p);
        j.init("pw").unwrap();
        j.append(&ev(1, "insert", "a")).unwrap();
        j.lock();
        let err = j.append(&ev(2, "insert", "b")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(j.load().unwrap().locked, true);
        let r = j.unlock("pw").unwrap();
        assert!(!r.undecryptable);
        assert!(!r.locked);
        assert_eq!(r.events.len(), 1);
        j.append(&ev(2, "insert", "b")).unwrap();
        let r2 = j.load().unwrap();
        assert!(!r2.quarantined);
        assert_eq!(r2.events.len(), 2);
    }
}
