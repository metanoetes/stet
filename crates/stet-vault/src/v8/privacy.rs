//! Stage 5 Privacy Hardening, Off-the-Record Shredable Scratch Mode, Encrypted SQLCipher
//! Snapshot Backup/Restore, and Optional macOS Keychain Key Wrapping.
//!
//! 1. **Trace-Stripped `ephemeral_ghost` Export (`SPEC.md` §5.2):**
//!    Exports `obfuscated` nodes under fresh, unlinked CSPRNG `secp256k1` ghost keypairs (one per
//!    independent root thread, zero `HMAC(root_seed)` link, zero `stet.delegation.v1` record) while
//!    stripping all `stet.trace.v1` biometric/stylometric timing metadata and coarsening timestamps
//!    to UTC day boundaries. `vault_only` nodes remain 100% hard-blocked.
//! 2. **Off-the-Record / Shredable Scratch Mode:**
//!    Toggling `off_the_record = true` on an essay scratchpad blocks all L0–L2 trace/burst/DPO/meme
//!    persistence into immutable tables and blocks `settle_edition` until promoted; `shred_scratchpad`
//!    zeroes and wipes `live_projections`, `v8_trace_batches`, and `v8_bursts` cleanly.
//! 3. **Encrypted SQLCipher Snapshot Backup & Keychain Key Wrapping:**
//!    Uses SQLCipher `VACUUM INTO` to emit verified, compacted `0600` encrypted vault snapshots with
//!    a non-secret SHA-256 `.manifest.json`, plus optional macOS Keychain (`security`) wrapping for
//!    `vault.key`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{params, Connection, OptionalExtension};
use secp256k1::SecretKey;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::store::{Key, StoreError};

use super::identity;
use super::model::{Arrow, Node};
use super::protocol::{export_jsonl_in_conn, ExportJsonlOutcome};
use super::{now_ms, row_to_arrow, row_to_node, schema, signing, Vault, ARROW_COLUMNS};

pub const KEYCHAIN_SENTINEL_PREFIX: &str = "keychain:";
pub const KEYCHAIN_SERVICE: &str = "stet-vault-v8";
const MS_PER_UTC_DAY: i64 = 86_400_000;

/// Interpret a JSON boolean/numeric flag with exact SQLite `COALESCE(json_extract(...), 0) <> 0`
/// fail-closed parity: `null`, `false`, and numeric `0` are false; `true`, non-zero numbers, and
/// unexpected non-null JSON values fail closed as true.
fn json_flag_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n
            .as_i64()
            .map(|v| v != 0)
            .or_else(|| n.as_u64().map(|v| v != 0))
            .or_else(|| n.as_f64().map(|v| v != 0.0 && !v.is_nan()))
            .unwrap_or(true),
        _ => true,
    }
}

/// True when `local_meta_json` enables Off-the-Record scratch mode (`off_the_record` truthy,
/// matching SQLite's `COALESCE(json_extract(..., '$.off_the_record'), 0) <> 0`).
pub(crate) fn is_off_the_record_local_meta(raw_json: &str) -> bool {
    serde_json::from_str::<Value>(raw_json)
        .ok()
        .and_then(|v| v.get("off_the_record").map(json_flag_truthy))
        .unwrap_or(false)
}

/// True when `local_meta_json` marks a scratchpad permanently shredded (`shredded` truthy).
pub(crate) fn is_shredded_local_meta(raw_json: &str) -> bool {
    serde_json::from_str::<Value>(raw_json)
        .ok()
        .and_then(|v| v.get("shredded").map(json_flag_truthy))
        .unwrap_or(false)
}

/// Coarsen an epoch-ms timestamp to its UTC day floor (`00:00:00.000Z`) so exact edit timestamps
/// cannot correlate timezone or daily typing schedules on `ephemeral_ghost` exports.
pub fn coarsen_utc_day_ms(ts_ms: i64) -> i64 {
    if ts_ms <= 0 {
        0
    } else {
        ts_ms - ts_ms.rem_euclid(MS_PER_UTC_DAY)
    }
}

const ALLOWED_GHOST_META_KEYS: &[&str] = &[
    "stet_profile",
    "census_id",
    "census_code",
    "census_role",
    "census_prompt_jcs_id",
    "census_option_key",
    "markdown_kind",
    "block_count",
    "ordinal",
    "meme_slug",
];

const ALLOWED_GHOST_SETTLED_FROM_KEYS: &[&str] = &["edition", "quoted"];

/// Retain ONLY a strict allowlist of non-identifying protocol metadata keys (plus non-identifying
/// `settled_from` fields `edition` and `quoted`), dropping all biometric, stylometric, provenance,
/// session, host, and local-lineage metadata before signing an `obfuscated` record under an
/// unlinked `ephemeral_ghost` keypair.
pub fn strip_stylometric_trace_meta(raw_meta_json: &str) -> String {
    let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(raw_meta_json) else {
        return "{}".to_owned();
    };
    let mut kept = Map::new();
    for key in ALLOWED_GHOST_META_KEYS {
        if let Some(val) = map.remove(*key) {
            kept.insert((*key).to_owned(), val);
        }
    }
    if let Some(Value::Object(mut sf)) = map.remove("settled_from") {
        let mut kept_sf = Map::new();
        for key in ALLOWED_GHOST_SETTLED_FROM_KEYS {
            if let Some(val) = sf.remove(*key) {
                kept_sf.insert((*key).to_owned(), val);
            }
        }
        if !kept_sf.is_empty() {
            kept.insert("settled_from".into(), Value::Object(kept_sf));
        }
    }
    signing::canonicalize_jcs(&Value::Object(kept))
}

fn generate_unlinked_ghost_secret_key() -> Result<SecretKey, StoreError> {
    for _ in 0..8 {
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw)
            .map_err(|e| StoreError::Internal(format!("OS entropy unavailable: {e}")))?;
        if let Ok(sk) = SecretKey::from_secret_bytes(raw) {
            return Ok(sk);
        }
    }
    Err(StoreError::Internal(
        "failed generating valid secp256k1 ephemeral_ghost scalar".into(),
    ))
}

/// Produce trace-stripped, `ephemeral_ghost`-signed `stet-core/v1` JCS lines and objects for all
/// unpruned nodes whose `effective_visibility == 'obfuscated'`.
///
/// `vault_only` nodes (own or inherited) are excluded by `ev.effective_visibility = 'obfuscated'`.
pub(crate) fn export_obfuscated_ghost_records_in_conn(
    conn: &Connection,
) -> Result<(Vec<String>, Vec<Value>, usize), StoreError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT n.id, n.kind, n.author_pubkey, n.author_role, n.parent_id, n.span_start, \
                n.span_end, n.content, n.visibility, n.publish_after, n.meta_json, n.created_at, \
                n.author_sig, n.local_meta_json \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE ev.effective_visibility = 'obfuscated' \
           AND COALESCE(json_extract(n.meta_json, '$.snapshot_role'), '') <> 'l2_burst' \
           AND {} \
         ORDER BY n.created_at, n.id",
        super::retrieval::READABLE_PREDICATE
    ))?;
    let rows = stmt.query_map([], row_to_node)?;
    let mut obf_nodes: Vec<Node> = Vec::new();
    let mut by_id: BTreeMap<String, Node> = BTreeMap::new();
    for row in rows {
        let node = row?;
        by_id.insert(node.id.clone(), node.clone());
        obf_nodes.push(node);
    }
    if obf_nodes.is_empty() {
        return Ok((Vec::new(), Vec::new(), 0));
    }

    // Group obfuscated nodes by root thread (`parent_id` chain inside `by_id`) so distinct
    // pseudonymous threads never share an `ephemeral_ghost` pubkey.
    let resolve_root = |start_id: &str| -> String {
        let mut cur = start_id.to_owned();
        let mut seen = BTreeSet::new();
        while seen.insert(cur.clone()) {
            if let Some(parent) = by_id.get(&cur).and_then(|n| n.parent_id.as_ref()) {
                if by_id.contains_key(parent) {
                    cur = parent.clone();
                    continue;
                }
            }
            break;
        }
        cur
    };

    let mut ghost_keys_by_root: BTreeMap<String, (SecretKey, String)> = BTreeMap::new();
    for n in &obf_nodes {
        let root_id = resolve_root(&n.id);
        if let std::collections::btree_map::Entry::Vacant(entry) = ghost_keys_by_root.entry(root_id)
        {
            let sk = generate_unlinked_ghost_secret_key()?;
            let pk = identity::xonly_hex(&sk);
            entry.insert((sk, pk));
        }
    }

    // Topological ordering: parents in `by_id` before children so `parent_id` remaps cleanly.
    let mut remapped_node_ids: BTreeMap<String, String> = BTreeMap::new();
    let mut remaining: Vec<Node> = obf_nodes;
    let mut lines: Vec<String> = Vec::new();
    let mut records: Vec<Value> = Vec::new();
    let mut emitted_nodes = 0usize;

    while !remaining.is_empty() {
        let mut next_remaining = Vec::new();
        let mut progressed = false;
        for n in remaining {
            let parent_in_set = n.parent_id.as_ref().filter(|pid| by_id.contains_key(*pid));
            if let Some(pid) = parent_in_set {
                if !remapped_node_ids.contains_key(pid) {
                    next_remaining.push(n);
                    continue;
                }
            }
            let root_id = resolve_root(&n.id);
            let (ghost_sk, ghost_pk) = &ghost_keys_by_root[&root_id];
            let new_parent = parent_in_set
                .and_then(|pid| remapped_node_ids.get(pid))
                .map(String::as_str);
            let stripped_meta = strip_stylometric_trace_meta(&n.meta_json);
            let coarse_ts = coarsen_utc_day_ms(n.created_at);

            let mut obj = signing::unsigned_node_payload(
                n.kind,
                ghost_pk,
                n.author_role,
                new_parent,
                n.span_start.zip(n.span_end),
                &n.content,
                &stripped_meta,
                coarse_ts,
            );
            let digest = signing::domain_content_id(signing::DOMAIN_NODE_V1, &obj);
            let ghost_node_id = hex::encode(digest);
            let sig = hex::encode(identity::sign_bip340(ghost_sk, &digest));
            if let Value::Object(ref mut map) = obj {
                map.insert("id".into(), Value::String(ghost_node_id.clone()));
                map.insert("sig".into(), Value::String(sig));
            }
            remapped_node_ids.insert(n.id.clone(), ghost_node_id);
            lines.push(signing::canonicalize_jcs(&obj));
            records.push(obj);
            emitted_nodes += 1;
            progressed = true;
        }
        if !progressed {
            // Cycle guard: break any hypothetical parent loop by dropping parent_id.
            for mut orphan in next_remaining {
                orphan.parent_id = None;
                let root_id = orphan.id.clone();
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    ghost_keys_by_root.entry(root_id.clone())
                {
                    let sk = generate_unlinked_ghost_secret_key()?;
                    let pk = identity::xonly_hex(&sk);
                    entry.insert((sk, pk));
                }
                let (ghost_sk, ghost_pk) = &ghost_keys_by_root[&root_id];
                let stripped_meta = strip_stylometric_trace_meta(&orphan.meta_json);
                let coarse_ts = coarsen_utc_day_ms(orphan.created_at);
                let mut obj = signing::unsigned_node_payload(
                    orphan.kind,
                    ghost_pk,
                    orphan.author_role,
                    None,
                    orphan.span_start.zip(orphan.span_end),
                    &orphan.content,
                    &stripped_meta,
                    coarse_ts,
                );
                let digest = signing::domain_content_id(signing::DOMAIN_NODE_V1, &obj);
                let ghost_node_id = hex::encode(digest);
                let sig = hex::encode(identity::sign_bip340(ghost_sk, &digest));
                if let Value::Object(ref mut map) = obj {
                    map.insert("id".into(), Value::String(ghost_node_id.clone()));
                    map.insert("sig".into(), Value::String(sig));
                }
                remapped_node_ids.insert(orphan.id.clone(), ghost_node_id);
                lines.push(signing::canonicalize_jcs(&obj));
                records.push(obj);
                emitted_nodes += 1;
            }
            break;
        }
        remaining = next_remaining;
    }

    // Re-sign internal arrows whose endpoints both lie inside the ghost-exported obfuscated set
    // and belong to the same root thread (so cross-thread links never correlate two ghost keys).
    let candidate_arrows: Vec<Arrow> = {
        let mut astmt = conn.prepare(&format!(
            "SELECT {ARROW_COLUMNS} FROM arrows \
             WHERE status <> 'pruned' AND valid_until IS NULL \
             ORDER BY created_at, id"
        ))?;
        let rows = astmt.query_map([], row_to_arrow)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for a in candidate_arrows {
        let (Some(new_src), Some(new_dst)) = (
            remapped_node_ids.get(&a.source_id),
            remapped_node_ids.get(&a.target_id),
        ) else {
            continue;
        };
        let root_src = resolve_root(&a.source_id);
        let root_dst = resolve_root(&a.target_id);
        if root_src != root_dst {
            continue;
        }
        let (ghost_sk, ghost_pk) = &ghost_keys_by_root[&root_src];
        let stripped_meta = strip_stylometric_trace_meta(&a.meta_json);
        let coarse_vf = coarsen_utc_day_ms(a.valid_from);
        let coarse_ts = coarsen_utc_day_ms(a.created_at);
        let mut obj = signing::unsigned_arrow_payload(
            new_src,
            new_dst,
            a.role,
            &a.arrow_type,
            ghost_pk,
            coarse_vf,
            &stripped_meta,
            coarse_ts,
        );
        let digest = signing::domain_content_id(signing::DOMAIN_ARROW_V1, &obj);
        let ghost_arrow_id = hex::encode(digest);
        let sig = hex::encode(identity::sign_bip340(ghost_sk, &digest));
        if let Value::Object(ref mut map) = obj {
            map.insert("id".into(), Value::String(ghost_arrow_id));
            map.insert("sig".into(), Value::String(sig));
        }
        lines.push(signing::canonicalize_jcs(&obj));
        records.push(obj);
    }

    Ok((lines, records, emitted_nodes))
}

// ---- Off-the-Record Scratchpad & Encrypted Snapshot Backup DTOs ---------------------------

/// Request to toggle Off-the-Record scratch mode on an essay (`set_off_the_record`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetOffTheRecordRequest {
    pub doc_id: String,
    pub enabled: bool,
}

/// Outcome of `set_off_the_record`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetOffTheRecordOutcome {
    pub doc_id: String,
    pub off_the_record: bool,
    pub purged_trace_batches: usize,
}

/// Request to cryptographically shred an Off-the-Record essay scratchpad (`shred_scratchpad`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShredScratchpadRequest {
    pub doc_id: String,
}

/// Outcome of `shred_scratchpad`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShredScratchpadOutcome {
    pub doc_id: String,
    pub wiped_blocks: usize,
    pub wiped_trace_batches: usize,
    pub shredded: bool,
}

/// Non-secret verification manifest written next to an encrypted SQLCipher backup (`<db>.manifest.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifest {
    pub schema: String,
    pub schema_version: i64,
    pub snapshot_filename: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub node_count: i64,
    pub arrow_count: i64,
    pub created_at: i64,
}

/// Request to create a compacted, verified encrypted SQLCipher backup (`backup_vault`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupVaultRequest {
    pub dest_path: String,
    #[serde(default)]
    pub overwrite: bool,
}

/// Outcome of `backup_vault`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupVaultOutcome {
    pub snapshot_path: String,
    pub manifest_path: String,
    pub manifest: BackupManifest,
}

/// Outcome of `restore_encrypted_snapshot`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreVaultOutcome {
    pub restored_from: String,
    pub target_db_path: String,
    pub sha256: String,
    pub node_count: i64,
    pub arrow_count: i64,
}

/// Keychain status report for `vault.key`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeychainStatus {
    pub key_file: String,
    pub wrapped_in_keychain: bool,
    pub service: Option<String>,
    pub account: Option<String>,
}

fn sha256_file_hex(path: &Path) -> Result<(String, u64), StoreError> {
    let bytes = fs::read(path).map_err(|e| {
        StoreError::Internal(format!("failed reading snapshot {}: {e}", path.display()))
    })?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Ok((hex::encode(hasher.finalize()), bytes.len() as u64))
}

fn manifest_path_for(db_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.manifest.json", db_path.display()))
}

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_temp_suffix() -> String {
    let pid = std::process::id();
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{pid}.{seq}")
}

fn canonical_path_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let parent_dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(canon_parent) = fs::canonicalize(parent_dir) {
            return canon_parent.join(name);
        }
    }
    path.to_path_buf()
}

struct TempFileGuard {
    path: Option<PathBuf>,
    also_wal_shm: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf, also_wal_shm: bool) -> Self {
        Self {
            path: Some(path),
            also_wal_shm,
        }
    }

    fn remove_wal_shm(&self) {
        if let Some(ref p) = self.path {
            let _ = fs::remove_file(PathBuf::from(format!("{}-wal", p.display())));
            let _ = fs::remove_file(PathBuf::from(format!("{}-shm", p.display())));
        }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(ref p) = self.path {
            if self.also_wal_shm {
                let _ = fs::remove_file(PathBuf::from(format!("{}-wal", p.display())));
                let _ = fs::remove_file(PathBuf::from(format!("{}-shm", p.display())));
            }
            let _ = fs::remove_file(p);
        }
    }
}

impl Vault {
    /// Export `.stet.jsonl` for `public` (and optionally `staged`) records, optionally appending
    /// trace-stripped, unlinked `ephemeral_ghost`-signed records for `obfuscated` nodes.
    pub fn export_jsonl_full(
        &self,
        include_staged: bool,
        include_obfuscated_ghosts: bool,
    ) -> Result<ExportJsonlOutcome, StoreError> {
        self.writer.read(move |conn| {
            let mut base = export_jsonl_in_conn(conn, include_staged)?;
            if !include_obfuscated_ghosts {
                return Ok(base);
            }
            let (ghost_lines, ghost_records, ghost_node_count) =
                export_obfuscated_ghost_records_in_conn(conn)?;
            if ghost_lines.is_empty() {
                return Ok(base);
            }
            let joined_ghost = ghost_lines.join("\n");
            if base.jsonl.is_empty() {
                base.jsonl = joined_ghost;
            } else {
                base.jsonl.push('\n');
                base.jsonl.push_str(&joined_ghost);
            }
            base.record_count += ghost_records.len();
            base.public_node_count += ghost_node_count;
            base.records.extend(ghost_records);
            Ok(base)
        })
    }

    /// Export ONLY `obfuscated` nodes as trace-stripped, unlinked `ephemeral_ghost` `.stet.jsonl` records.
    pub fn export_obfuscated_ghosts(&self) -> Result<ExportJsonlOutcome, StoreError> {
        self.writer.read(move |conn| {
            let (ghost_lines, ghost_records, ghost_node_count) =
                export_obfuscated_ghost_records_in_conn(conn)?;
            Ok(ExportJsonlOutcome {
                author_pubkey: "ephemeral_ghost".into(),
                record_count: ghost_records.len(),
                public_node_count: ghost_node_count,
                jsonl: ghost_lines.join("\n"),
                records: ghost_records,
            })
        })
    }

    /// Toggle Off-the-Record scratch mode on `doc_id`. When enabled, all raw L0–L2 trace/burst
    /// persistence into immutable tables is suppressed and any uncommitted `v8_trace_batches` /
    /// `v8_bursts` rows for `doc_id` are purged immediately.
    pub fn set_off_the_record(
        &self,
        request: SetOffTheRecordRequest,
    ) -> Result<SetOffTheRecordOutcome, StoreError> {
        let doc_id = request.doc_id.trim().to_owned();
        if doc_id.is_empty() {
            return Err(StoreError::InvalidInput("doc_id must not be empty".into()));
        }
        let enabled = request.enabled;
        self.writer.write_value(move |tx| {
            let local_raw: Option<String> = tx
                .query_row(
                    "SELECT local_meta_json FROM nodes WHERE id = ?1",
                    params![doc_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(local_raw) = local_raw else {
                return Err(StoreError::PostNotFound(doc_id));
            };
            if is_shredded_local_meta(&local_raw) {
                return Err(StoreError::InvalidInput(
                    "cannot toggle Off-the-Record on a shredded scratchpad".into(),
                ));
            }
            let mut map = match serde_json::from_str::<Value>(&local_raw) {
                Ok(Value::Object(m)) => m,
                _ => Map::new(),
            };
            if enabled {
                map.insert("off_the_record".into(), Value::Bool(true));
            } else {
                map.remove("off_the_record");
            }
            let next_local = serde_json::to_string(&Value::Object(map))
                .map_err(|e| StoreError::Internal(e.to_string()))?;
            tx.execute(
                "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                params![next_local, doc_id],
            )?;
            let mut purged = 0usize;
            if enabled {
                purged += tx.execute(
                    "DELETE FROM v8_trace_batches WHERE doc_id = ?1",
                    params![doc_id],
                )?;
                let _ = tx.execute("DELETE FROM v8_bursts WHERE doc_id = ?1", params![doc_id])?;
                tx.execute(
                    "UPDATE nodes SET visibility = 'vault_only' WHERE id = ?1",
                    params![doc_id],
                )?;
                super::schema::propagate_effective_visibility_upward_in_tx(tx, &doc_id, 4)?;
                super::memome::silence_crawler_findings_for_private_anchors_in_tx(tx)?;
                tx.execute(
                    "UPDATE live_projections SET visibility = 'vault_only' WHERE doc_id = ?1",
                    params![doc_id],
                )?;
            }
            Ok(SetOffTheRecordOutcome {
                doc_id,
                off_the_record: enabled,
                purged_trace_batches: purged,
            })
        })
    }

    /// Shred an essay scratchpad: zeroes and removes all `live_projections`, `v8_trace_batches`,
    /// and `v8_bursts` rows for `doc_id`, marks the container pruned + `vault_only`, and scrubs
    /// freed SQLite pages.
    pub fn shred_scratchpad(
        &self,
        request: ShredScratchpadRequest,
    ) -> Result<ShredScratchpadOutcome, StoreError> {
        let doc_id = request.doc_id.trim().to_owned();
        if doc_id.is_empty() {
            return Err(StoreError::InvalidInput("doc_id must not be empty".into()));
        }
        let outcome = self.writer.write_value(move |tx| {
            let exists: Option<i64> = tx
                .query_row("SELECT 1 FROM nodes WHERE id = ?1", params![doc_id], |r| {
                    r.get(0)
                })
                .optional()?;
            if exists.is_none() {
                return Err(StoreError::PostNotFound(doc_id));
            }
            let _ = tx.execute_batch("PRAGMA secure_delete = ON;");
            tx.execute(
                "UPDATE live_projections SET content = '', head_hash = '', automerge_doc = NULL \
                 WHERE doc_id = ?1",
                params![doc_id],
            )?;
            let wiped_blocks = tx.execute(
                "DELETE FROM live_projections WHERE doc_id = ?1",
                params![doc_id],
            )?;
            let wiped_trace_batches = tx.execute(
                "DELETE FROM v8_trace_batches WHERE doc_id = ?1",
                params![doc_id],
            )?;
            let _ = tx.execute("DELETE FROM v8_bursts WHERE doc_id = ?1", params![doc_id])?;
            let shredded_meta = json!({
                "ui_state": "pruned",
                "essay": false,
                "pinned": false,
                "off_the_record": false,
                "shredded": true,
                "title": "[Shredded scratchpad]",
            })
            .to_string();
            tx.execute(
                "UPDATE nodes SET visibility = 'vault_only', local_meta_json = ?1 WHERE id = ?2",
                params![shredded_meta, doc_id],
            )?;
            super::schema::propagate_effective_visibility_upward_in_tx(tx, &doc_id, 4)?;
            super::memome::silence_crawler_findings_for_private_anchors_in_tx(tx)?;
            Ok(ShredScratchpadOutcome {
                doc_id,
                wiped_blocks,
                wiped_trace_batches,
                shredded: true,
            })
        })?;
        // Compact free pages outside the transaction so deleted scratchpad pages do not linger.
        let _ = self.writer.read(|conn| {
            let _ = conn.execute_batch("VACUUM;");
            Ok(())
        });
        Ok(outcome)
    }

    /// Create a compacted, 100% SQLCipher-encrypted snapshot backup via `VACUUM INTO` together
    /// with a non-secret SHA-256 verification manifest (`<dest_path>.manifest.json`).
    pub fn backup_encrypted_snapshot(
        &self,
        request: BackupVaultRequest,
    ) -> Result<BackupVaultOutcome, StoreError> {
        let raw_dest = request.dest_path.trim();
        if raw_dest.is_empty() {
            return Err(StoreError::InvalidInput(
                "dest_path must not be empty".into(),
            ));
        }
        let dest_input = PathBuf::from(raw_dest);
        let dest_db = if dest_input.is_dir() {
            dest_input.join("vault-backup.db")
        } else {
            dest_input
        };
        if let Some(parent) = dest_db.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| {
                    StoreError::Internal(format!(
                        "cannot create backup directory {}: {e}",
                        parent.display()
                    ))
                })?;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
        let live_db_path: Option<PathBuf> = self.writer.read(|conn| {
            let mut stmt = conn.prepare("PRAGMA database_list")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(1)?, row.get::<_, String>(2)?))
            })?;
            for row in rows {
                let (name, file) = row?;
                if name == "main" && !file.is_empty() {
                    return Ok(Some(PathBuf::from(file)));
                }
            }
            Ok(None)
        })?;
        if let Some(live_path) = live_db_path {
            if canonical_path_best_effort(&live_path) == canonical_path_best_effort(&dest_db) {
                return Err(StoreError::InvalidInput(format!(
                    "backup destination {} must not point to the live open vault",
                    dest_db.display()
                )));
            }
        }
        if dest_db.exists() && !request.overwrite {
            return Err(StoreError::InvalidInput(format!(
                "backup destination {} already exists (pass overwrite=true to replace)",
                dest_db.display()
            )));
        }
        let manifest_path = manifest_path_for(&dest_db);
        let suffix = next_temp_suffix();
        let tmp_db = PathBuf::from(format!("{}.backup-tmp.{suffix}", dest_db.display()));
        let tmp_manifest = PathBuf::from(format!("{}.tmp.{suffix}", manifest_path.display()));
        let _ = fs::remove_file(&tmp_db);
        let _ = fs::remove_file(&tmp_manifest);
        let mut tmp_db_guard = TempFileGuard::new(tmp_db.clone(), true);
        let mut tmp_manifest_guard = TempFileGuard::new(tmp_manifest.clone(), false);

        let tmp_db_str = tmp_db.to_string_lossy().into_owned();
        let (node_count, arrow_count) = self.writer.read(move |conn| {
            conn.execute("VACUUM INTO ?1", params![tmp_db_str])?;
            let n_cnt: i64 = conn.query_row("SELECT count(*) FROM nodes", [], |r| r.get(0))?;
            let a_cnt: i64 = conn.query_row("SELECT count(*) FROM arrows", [], |r| r.get(0))?;
            Ok((n_cnt, a_cnt))
        })?;
        fs::set_permissions(&tmp_db, fs::Permissions::from_mode(0o600)).map_err(|e| {
            StoreError::Internal(format!(
                "failed setting 0600 permissions on backup temp file {}: {e}",
                tmp_db.display()
            ))
        })?;
        let (sha256, size_bytes) = sha256_file_hex(&tmp_db)?;
        let snapshot_filename = dest_db
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_else(|| "vault-backup.db".into());
        let manifest = BackupManifest {
            schema: "stet.backup.manifest.v1".into(),
            schema_version: schema::SCHEMA_VERSION_V8,
            snapshot_filename,
            sha256,
            size_bytes,
            node_count,
            arrow_count,
            created_at: now_ms(),
        };
        let manifest_json = serde_json::to_string_pretty(&manifest)
            .map_err(|e| StoreError::Internal(e.to_string()))?;
        let mut mfile = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp_manifest)
            .map_err(|e| {
                StoreError::Internal(format!(
                    "cannot write backup manifest {}: {e}",
                    tmp_manifest.display()
                ))
            })?;
        mfile
            .write_all(format!("{manifest_json}\n").as_bytes())
            .and_then(|_| mfile.flush())
            .map_err(|e| StoreError::Internal(format!("flush backup manifest: {e}")))?;
        drop(mfile);
        fs::set_permissions(&tmp_manifest, fs::Permissions::from_mode(0o600)).map_err(|e| {
            StoreError::Internal(format!(
                "failed setting 0600 permissions on backup manifest {}: {e}",
                tmp_manifest.display()
            ))
        })?;

        fs::rename(&tmp_db, &dest_db).map_err(|e| {
            StoreError::Internal(format!(
                "failed renaming backup snapshot into {}: {e}",
                dest_db.display()
            ))
        })?;
        tmp_db_guard.disarm();
        fs::rename(&tmp_manifest, &manifest_path).map_err(|e| {
            StoreError::Internal(format!(
                "failed renaming backup manifest into {}: {e}",
                manifest_path.display()
            ))
        })?;
        tmp_manifest_guard.disarm();

        Ok(BackupVaultOutcome {
            snapshot_path: dest_db.display().to_string(),
            manifest_path: manifest_path.display().to_string(),
            manifest,
        })
    }
}

/// Verify an encrypted SQLCipher snapshot (checking its `.manifest.json` SHA-256 when present and
/// proving decryption + v8 schema integrity under `key`) and atomically restore it to `target_db`.
pub fn restore_encrypted_snapshot(
    snapshot_path: &Path,
    target_db: &Path,
    key: Key,
    overwrite: bool,
) -> Result<RestoreVaultOutcome, StoreError> {
    if !snapshot_path.is_file() {
        return Err(StoreError::InvalidInput(format!(
            "snapshot file {} does not exist",
            snapshot_path.display()
        )));
    }
    if target_db.exists() && !overwrite {
        return Err(StoreError::InvalidInput(format!(
            "target vault {} already exists (pass --overwrite to replace)",
            target_db.display()
        )));
    }
    let sock_dir = target_db
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if UnixStream::connect(sock_dir.join("vault.sock")).is_ok() {
        return Err(StoreError::InvalidInput(
            "a live stet-vaultd daemon is serving this vault; stop the daemon before restoring"
                .into(),
        ));
    }
    let (actual_sha256, _) = sha256_file_hex(snapshot_path)?;
    let manifest_path = manifest_path_for(snapshot_path);
    if manifest_path.is_file() {
        let raw = fs::read_to_string(&manifest_path).map_err(|e| {
            StoreError::Internal(format!(
                "failed reading manifest {}: {e}",
                manifest_path.display()
            ))
        })?;
        let manifest: BackupManifest = serde_json::from_str(&raw)
            .map_err(|e| StoreError::InvalidInput(format!("invalid backup manifest JSON: {e}")))?;
        if !manifest.sha256.eq_ignore_ascii_case(&actual_sha256) {
            return Err(StoreError::InvalidInput(format!(
                "backup SHA-256 mismatch: expected {}, got {}",
                manifest.sha256, actual_sha256
            )));
        }
    }

    if let Some(parent) = target_db.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                StoreError::Internal(format!(
                    "cannot create target directory {}: {e}",
                    parent.display()
                ))
            })?;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let tmp_target = PathBuf::from(format!(
        "{}.restore-tmp.{}",
        target_db.display(),
        next_temp_suffix()
    ));
    let _ = fs::remove_file(&tmp_target);
    let mut staged_guard = TempFileGuard::new(tmp_target.clone(), true);

    fs::copy(snapshot_path, &tmp_target).map_err(|e| {
        StoreError::Internal(format!(
            "failed staging restore snapshot to {}: {e}",
            tmp_target.display()
        ))
    })?;
    fs::set_permissions(&tmp_target, fs::Permissions::from_mode(0o600)).map_err(|e| {
        StoreError::Internal(format!(
            "failed setting 0600 permissions on staged restore snapshot {}: {e}",
            tmp_target.display()
        ))
    })?;

    // Prove the staged copy unlocks and passes full v8 schema verification WITHOUT mutating
    // `snapshot_path` or touching `target_db`!
    let (node_count, arrow_count) = {
        let verified_vault = Vault::open(&tmp_target, key)?;
        let counts = verified_vault.writer.read(|conn| {
            let n_cnt: i64 = conn.query_row("SELECT count(*) FROM nodes", [], |r| r.get(0))?;
            let a_cnt: i64 = conn.query_row("SELECT count(*) FROM arrows", [], |r| r.get(0))?;
            Ok((n_cnt, a_cnt))
        })?;
        verified_vault.close()?;
        counts
    };
    staged_guard.remove_wal_shm();

    // Remove any stale WAL/SHM siblings on target_db right before the atomic rename.
    let wal = PathBuf::from(format!("{}-wal", target_db.display()));
    let shm = PathBuf::from(format!("{}-shm", target_db.display()));
    let _ = fs::remove_file(&wal);
    let _ = fs::remove_file(&shm);
    fs::rename(&tmp_target, target_db).map_err(|e| {
        StoreError::Internal(format!(
            "failed renaming restored vault into {}: {e}",
            target_db.display()
        ))
    })?;
    staged_guard.disarm();

    Ok(RestoreVaultOutcome {
        restored_from: snapshot_path.display().to_string(),
        target_db_path: target_db.display().to_string(),
        sha256: actual_sha256,
        node_count,
        arrow_count,
    })
}

// ---- Optional macOS Keychain Key Wrapping (`keychain:stet-vault-v8:<account>`) ------------

pub fn parse_keychain_sentinel(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix(KEYCHAIN_SENTINEL_PREFIX)?;
    let (service, account) = rest.split_once(':')?;
    let s = service.trim();
    let a = account.trim();
    if s.is_empty() || a.is_empty() {
        return None;
    }
    Some((s.to_owned(), a.to_owned()))
}

pub fn keychain_status_for_key_file(key_file: &Path) -> Result<KeychainStatus, String> {
    let raw = fs::read_to_string(key_file)
        .map_err(|e| format!("cannot read vault key file {}: {e}", key_file.display()))?;
    if let Some((service, account)) = parse_keychain_sentinel(&raw) {
        Ok(KeychainStatus {
            key_file: key_file.display().to_string(),
            wrapped_in_keychain: true,
            service: Some(service),
            account: Some(account),
        })
    } else {
        Ok(KeychainStatus {
            key_file: key_file.display().to_string(),
            wrapped_in_keychain: false,
            service: None,
            account: None,
        })
    }
}

pub fn read_key_from_macos_keychain(service: &str, account: &str) -> Result<String, String> {
    if !cfg!(target_os = "macos") {
        return Err("macOS Keychain integration is only supported on macOS".into());
    }
    let output = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-a", account, "-w"])
        .output()
        .map_err(|e| format!("failed invoking /usr/bin/security: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(format!(
            "macOS Keychain lookup failed for service `{service}` account `{account}`: {stderr}"
        ));
    }
    let hex_key = String::from_utf8_lossy(&output.stdout)
        .trim()
        .to_ascii_lowercase();
    Key::from_hex(&hex_key)
        .map_err(|e| format!("Keychain entry does not contain a valid 64-hex vault key: {e}"))?;
    Ok(hex_key)
}

fn validate_security_interactive_arg(raw: &str, field: &str) -> Result<(), String> {
    if raw
        .bytes()
        .any(|b| matches!(b, b'\n' | b'\r' | b'\0' | b'"' | b'\\'))
    {
        return Err(format!(
            "macOS Keychain {field} contains unsupported control, quote, or backslash character"
        ));
    }
    Ok(())
}

/// Move a plaintext `0600` `vault.key` hex into the macOS login Keychain and replace `vault.key`
/// with a non-secret `keychain:stet-vault-v8:<canonical_path>` sentinel stub.
pub fn wrap_key_file_in_macos_keychain(key_file: &Path) -> Result<KeychainStatus, String> {
    if !cfg!(target_os = "macos") {
        return Err("macOS Keychain wrapping is only supported on macOS".into());
    }
    let raw = fs::read_to_string(key_file)
        .map_err(|e| format!("cannot read vault key file {}: {e}", key_file.display()))?;
    if let Some((service, account)) = parse_keychain_sentinel(&raw) {
        let _ = read_key_from_macos_keychain(&service, &account)?;
        return Ok(KeychainStatus {
            key_file: key_file.display().to_string(),
            wrapped_in_keychain: true,
            service: Some(service),
            account: Some(account),
        });
    }
    let normalized = raw.trim().to_ascii_lowercase();
    Key::from_hex(&normalized)
        .map_err(|e| format!("invalid vault key in {}: {e}", key_file.display()))?;
    let canonical = fs::canonicalize(key_file).unwrap_or_else(|_| key_file.to_path_buf());
    let account = canonical.display().to_string();

    validate_security_interactive_arg(KEYCHAIN_SERVICE, "service")?;
    validate_security_interactive_arg(&account, "account")?;

    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed invoking /usr/bin/security: {e}"))?;

    let write_res = {
        let cmd_line = format!(
            "add-generic-password -U -s \"{KEYCHAIN_SERVICE}\" -a \"{account}\" -w \"{normalized}\"\n"
        );
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(cmd_line.as_bytes())
                .and_then(|_| stdin.flush())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "missing stdin pipe for /usr/bin/security",
            ))
        }
    };
    // Always reap the child even if writing stdin failed.
    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for /usr/bin/security: {e}"))?;
    if let Err(e) = write_res {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(format!(
            "failed writing vault key command to /usr/bin/security stdin: {e} ({stderr})"
        ));
    }
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(format!(
            "failed storing vault key in macOS Keychain: {stderr}"
        ));
    }
    // Verify round-trip read from Keychain before overwriting `vault.key` on disk!
    let verified = read_key_from_macos_keychain(KEYCHAIN_SERVICE, &account)?;
    if verified != normalized {
        return Err("Keychain read-back mismatch; left vault.key untouched".into());
    }
    let sentinel = format!("{KEYCHAIN_SENTINEL_PREFIX}{KEYCHAIN_SERVICE}:{account}\n");
    fs::write(key_file, sentinel.as_bytes()).map_err(|e| {
        format!(
            "failed writing keychain sentinel to {}: {e}",
            key_file.display()
        )
    })?;
    let _ = fs::set_permissions(key_file, fs::Permissions::from_mode(0o600));

    Ok(KeychainStatus {
        key_file: key_file.display().to_string(),
        wrapped_in_keychain: true,
        service: Some(KEYCHAIN_SERVICE.to_owned()),
        account: Some(account),
    })
}

/// Restore a Keychain-wrapped `vault.key` sentinel back to a local `0600` hex file.
pub fn unwrap_key_file_from_macos_keychain(key_file: &Path) -> Result<KeychainStatus, String> {
    let raw = fs::read_to_string(key_file)
        .map_err(|e| format!("cannot read vault key file {}: {e}", key_file.display()))?;
    let Some((service, account)) = parse_keychain_sentinel(&raw) else {
        return Ok(KeychainStatus {
            key_file: key_file.display().to_string(),
            wrapped_in_keychain: false,
            service: None,
            account: None,
        });
    };
    let hex_key = read_key_from_macos_keychain(&service, &account)?;
    fs::write(key_file, format!("{hex_key}\n").as_bytes())
        .map_err(|e| format!("failed restoring key to {}: {e}", key_file.display()))?;
    let _ = fs::set_permissions(key_file, fs::Permissions::from_mode(0o600));
    Ok(KeychainStatus {
        key_file: key_file.display().to_string(),
        wrapped_in_keychain: false,
        service: None,
        account: None,
    })
}
