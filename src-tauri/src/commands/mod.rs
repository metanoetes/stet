//! Thin `#[tauri::command]` wrappers over `store::vault::Vault`. Desktop feature only.
//!
//! Guardrail G2 + S2 note: `commands/` is the ONLY place in the codebase that constructs `KeyringStore`
//! and derives the runtime SQLCipher `store::Key` from it. Automated tests never enter this module.
//!
//! Chicken-and-egg why `DB_KEY_REF` (`"stet.db.v1"`) MUST be distinct from `keychain::SEED_KEK_REF`
//! (`"stet.seed.v1"`): the sealed BIP-39 identity seed lives *inside* the `key_seed` table of the
//! SQLCipher-encrypted SQLite file (`stet.db`). Because the database must be decrypted before `key_seed`
//! can be read, the SQLCipher key cannot be derived from the seed; it is an independent 32-byte raw key
//! stored under its own keychain account.

use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use rand::RngCore;
use tauri::ipc::{InvokeBody, Request, Response};
use tauri::State;
use zeroize::Zeroizing;

use crate::keychain::{KeyStore, KeyringStore};
use crate::store::vault::{AckRx, Vault};
use crate::store::wire::{
    encode_doc_frame, hex_encode, validate_burst_range, validate_doc_id, AckOut, ApiError, BurstDto, ChangeMetaIn,
    EventsBatchIn, IdentityOut,
};
use crate::store::{Key, StoreError};
use crate::workers::l2::{L2Worker, DEFAULT_TICK_INTERVAL};

/// Keychain reference for the 32-byte SQLCipher database key (distinct from `SEED_KEK_REF = "stet.seed.v1"`).
pub const DB_KEY_REF: &str = "stet.db.v1";

const META_HEADER: &str = "x-stet-meta";

struct RuntimeVault {
    // Declared before `vault` so the L2 worker thread stops before `Vault`'s `WriteQueue` drops.
    _l2: L2Worker,
    vault: Vault,
}

/// Managed state held for the life of the desktop process. If the vault failed to open (wrong key, missing
/// keychain entry for an existing DB, corrupted file), the error is retained here so the window still boots
/// and `identity_status` reports `undecryptable` or `quarantined` to the status badge instead of crashing.
pub struct VaultState(Result<RuntimeVault, ApiError>);

impl VaultState {
    pub fn open_at(db_path: &Path) -> Self {
        VaultState(open_runtime_vault(db_path))
    }

    pub fn failed(err: ApiError) -> Self {
        VaultState(Err(err))
    }

    fn vault(&self) -> Result<&Vault, ApiError> {
        self.0.as_ref().map(|rt| &rt.vault).map_err(Clone::clone)
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn load_or_create_db_key(ks: &dyn KeyStore, db_exists: bool) -> Result<Key, ApiError> {
    match ks.load_kek(DB_KEY_REF) {
        Ok(Some(raw)) => {
            let zeroed = Zeroizing::new(raw);
            Key::from_slice(&zeroed).map_err(|_| ApiError::new("undecryptable", "keychain item stet.db.v1 is not 32 bytes"))
        }
        Ok(None) if db_exists => Err(ApiError::new(
            "undecryptable",
            "database exists on disk but keychain item stet.db.v1 is missing",
        )),
        Ok(None) => {
            let mut fresh = Zeroizing::new([0u8; 32]);
            rand::rngs::OsRng.fill_bytes(&mut *fresh);
            ks.store_kek(DB_KEY_REF, &*fresh)
                .map_err(|e| ApiError::new("quarantined", e.to_string()))?;
            // Confirm the keychain actually persisted the key before creating an encrypted DB under it.
            let readback = ks
                .load_kek(DB_KEY_REF)
                .map_err(|e| ApiError::new("quarantined", e.to_string()))?
                .map(Zeroizing::new);
            if readback.as_ref().map(|v| v.as_slice()) != Some(fresh.as_slice()) {
                return Err(ApiError::new(
                    "quarantined",
                    "keychain did not persist stet.db.v1; refusing to create an unrecoverable vault",
                ));
            }
            Ok(Key::from_bytes(*fresh))
        }
        Err(e) => Err(ApiError::new("quarantined", e.to_string())),
    }
}

fn open_runtime_vault(db_path: &Path) -> Result<RuntimeVault, ApiError> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| ApiError::new("quarantined", e.to_string()))?;
    }
    let ks = KeyringStore::new();
    let key = load_or_create_db_key(&ks, db_path.exists())?;
    let mut fresh_doc = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut fresh_doc);
    let vault = Vault::open(db_path, key, &ks, now_ms(), fresh_doc).map_err(|e| ApiError::from_vault_open(&e))?;
    let l2 = vault
        .spawn_l2_worker(DEFAULT_TICK_INTERVAL, Arc::new(now_ms))
        .map_err(|e| ApiError::from_open(&e))?;
    Ok(RuntimeVault { _l2: l2, vault })
}

async fn await_ack(rx: AckRx) -> Result<AckOut, ApiError> {
    match rx.await {
        Ok(Ok(ack)) => Ok(AckOut { commit_seq: ack.commit_seq() }),
        Ok(Err(e)) => Err(ApiError::from_write(&e)),
        Err(_) => Err(ApiError::from_write(&StoreError::QueueClosed)),
    }
}

#[tauri::command]
pub async fn append_change(state: State<'_, VaultState>, req: Request<'_>) -> Result<AckOut, ApiError> {
    let rx = {
        let vault = state.vault()?;
        let bytes = match req.body() {
            InvokeBody::Raw(b) => b.clone(),
            InvokeBody::Json(_) => return Err(ApiError::new("invalid", "append_change requires a raw byte body")),
        };
        let header = req
            .headers()
            .get(META_HEADER)
            .ok_or_else(|| ApiError::new("invalid", "missing x-stet-meta header"))?
            .to_str()
            .map_err(|e| ApiError::new("invalid", e.to_string()))?;
        let meta: ChangeMetaIn = serde_json::from_str(header).map_err(|e| ApiError::new("invalid", e.to_string()))?;
        vault.append_change(meta, bytes)?
    };
    await_ack(rx).await
}

#[tauri::command]
pub async fn append_events(state: State<'_, VaultState>, batch: EventsBatchIn) -> Result<AckOut, ApiError> {
    let rx = state.vault()?.append_events(batch)?;
    await_ack(rx).await
}

#[tauri::command]
pub fn load_doc(state: State<'_, VaultState>, doc_id: String) -> Result<Response, ApiError> {
    validate_doc_id(&doc_id)?;
    let loaded = state.vault()?.load_doc(&doc_id).map_err(|e| ApiError::from_open(&e))?;
    Ok(Response::new(encode_doc_frame(loaded.snapshot.as_deref(), &loaded.changes)))
}

#[tauri::command]
pub fn identity_status(state: State<'_, VaultState>) -> Result<IdentityOut, ApiError> {
    let vault = state.vault()?;
    let id = vault.identity();
    Ok(IdentityOut {
        human_pubkey: hex_encode(&id.human_pubkey),
        agent_pubkey: hex_encode(&id.agent_pubkey),
        default_doc_id: vault.default_doc_id().to_string(),
    })
}

#[tauri::command]
pub fn l2_bursts(
    state: State<'_, VaultState>,
    doc_id: String,
    from_tx: Option<i64>,
    to_tx: Option<i64>,
) -> Result<Vec<BurstDto>, ApiError> {
    validate_burst_range(&doc_id, from_tx, to_tx)?;
    state.vault()?.l2_bursts(&doc_id, from_tx, to_tx).map_err(|e| ApiError::from_open(&e))
}

// Guardrail G1: wire to Settings/Export ONLY when Settings exists. Deliberately NOT registered in
// `desktop.rs`'s `invoke_handler`, so the webview cannot reach the recovery phrase in Phase 1.
#[allow(dead_code)]
#[tauri::command]
pub fn export_recovery_phrase() -> Result<String, String> {
    Err("recovery-phrase export is Settings-only and not wired in Phase 1 (G1)".to_string())
}
