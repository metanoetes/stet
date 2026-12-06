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
use serde::{Serialize, Serializer};
use tauri::ipc::{InvokeBody, Request, Response};
use tauri::State;
use zeroize::Zeroizing;

use crate::core::models::{ConfigId, CatalogEntry, ModelConfig};
use crate::keychain::{self, KeyStore, KeyringStore};
use crate::net::{self, HttpTransport, DEFAULT_TIMEOUT};
use crate::store::vault::{AckRx, Vault};
use crate::store::wire::{
    encode_doc_frame, hex_encode, validate_burst_range, validate_config_id, validate_doc_id, AckOut, ApiError, BurstDto,
    ChangeMetaIn, EventsBatchIn, IdentityOut, KeyStatusOut, ModelConfigDto, ModelConfigIn, ModelKeyIn, TestConnectionOut,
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
    /// The real keychain, kept for the Settings commands (model keys, recovery export). `commands/` is the only
    /// module that constructs it (guardrail G2).
    ks: Arc<KeyringStore>,
    /// The one HTTP transport, shared by every model call.
    http: Arc<HttpTransport>,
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

    fn runtime(&self) -> Result<&RuntimeVault, ApiError> {
        self.0.as_ref().map_err(Clone::clone)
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
    let ks = Arc::new(KeyringStore::new());
    let key = load_or_create_db_key(ks.as_ref(), db_path.exists())?;
    let mut fresh_doc = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut fresh_doc);
    let vault = Vault::open(db_path, key, ks.as_ref(), now_ms(), fresh_doc).map_err(|e| ApiError::from_vault_open(&e))?;
    let l2 = vault
        .spawn_l2_worker(DEFAULT_TICK_INTERVAL, Arc::new(now_ms))
        .map_err(|e| ApiError::from_open(&e))?;
    Ok(RuntimeVault { _l2: l2, vault, ks, http: Arc::new(HttpTransport::new()) })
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

// ---------------------------------------------------------------------------------------------------------------------
// Settings: model access (Phase 3 slice A)
//
// Every command here answers shapes that cannot hold a key (`ModelConfigDto` carries `keyPresent: bool`,
// `KeyStatusOut` is a bool, `TestConnectionOut` is the transport's redacted words). The key enters exactly one
// command (`model_set_key`) inside a `ModelKeyIn` whose `Debug` redacts and whose `Drop` wipes it, and goes
// straight to the keychain. Network calls run on the blocking pool so the async command never blocks a runtime
// worker; they use the one shared `HttpTransport` and the hard default timeout.

#[tauri::command]
pub fn model_configs(state: State<'_, VaultState>) -> Result<Vec<ModelConfigDto>, ApiError> {
    let rt = state.runtime()?;
    let recs = rt.vault.model_configs().map_err(|e| ApiError::from_open(&e))?;
    recs.into_iter()
        .map(|rec| {
            // Whether a key exists is ASKED of the keychain now, never read from a stored flag.
            let present = keychain::model_key_present(rt.ks.as_ref(), rec.config.config_id.as_str())
                .map_err(|e| ApiError::from_model_key(&e))?;
            Ok(ModelConfigDto::from((rec, present)))
        })
        .collect()
}

#[tauri::command]
pub async fn model_set_config(state: State<'_, VaultState>, cfg: ModelConfigIn) -> Result<AckOut, ApiError> {
    let rx = state.vault()?.set_model_config(cfg)?;
    await_ack(rx).await
}

#[tauri::command]
pub fn model_set_key(state: State<'_, VaultState>, req: ModelKeyIn) -> Result<(), ApiError> {
    let rt = state.runtime()?;
    // `req` (holding the key) is dropped, and wiped, when this function returns.
    keychain::set_model_key(rt.ks.as_ref(), &req.config_id, &req.key).map_err(|e| ApiError::from_model_key(&e))
}

#[tauri::command]
pub fn model_key_status(state: State<'_, VaultState>, config_id: String) -> Result<KeyStatusOut, ApiError> {
    validate_config_id(&config_id)?;
    let rt = state.runtime()?;
    let present = keychain::model_key_present(rt.ks.as_ref(), &config_id).map_err(|e| ApiError::from_model_key(&e))?;
    Ok(KeyStatusOut { present })
}

#[tauri::command]
pub fn model_clear_key(state: State<'_, VaultState>, config_id: String) -> Result<(), ApiError> {
    validate_config_id(&config_id)?;
    let rt = state.runtime()?;
    keychain::clear_model_key(rt.ks.as_ref(), &config_id).map_err(|e| ApiError::from_model_key(&e))?;
    Ok(())
}

#[tauri::command]
pub async fn model_catalog(state: State<'_, VaultState>, base_url: Option<String>) -> Result<Vec<CatalogEntry>, ApiError> {
    let http = state.runtime()?.http.clone();
    run_blocking(move || net::catalog(base_url.as_deref(), http.as_ref(), DEFAULT_TIMEOUT))
        .await
        .and_then(|r| r.map_err(|e| ApiError::from_model(&e)))
}

#[tauri::command]
pub async fn model_test_connection(state: State<'_, VaultState>, config_id: String) -> Result<TestConnectionOut, ApiError> {
    validate_config_id(&config_id)?;
    let rt = state.runtime()?;
    let id = ConfigId::from_sql(&config_id).ok_or_else(|| ApiError::new("invalid", "config_id: expected 'background' or 'agent'"))?;
    let cfg: ModelConfig = rt
        .vault
        .model_configs()
        .map_err(|e| ApiError::from_open(&e))?
        .into_iter()
        .find(|r| r.config.config_id == id)
        .ok_or_else(|| ApiError::new("invalid", format!("no model config row for {config_id}")))?
        .config;
    // The key is loaded here, on the caller's thread, inside a `Zeroizing`, and moved into the blocking task,
    // which drops it when the round trip is over. It is never returned.
    let key = keychain::load_model_key(rt.ks.as_ref(), &config_id).map_err(|e| ApiError::from_model_key(&e))?;
    let http = rt.http.clone();
    let probe = run_blocking(move || net::test_connection(&cfg, key.as_deref().map(|k| k.as_str()), http.as_ref(), DEFAULT_TIMEOUT)).await?;
    Ok(probe)
}

async fn run_blocking<R, F>(f: F) -> Result<R, ApiError>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| ApiError::new("model", format!("the model call could not be scheduled: {e}")))
}

// ---------------------------------------------------------------------------------------------------------------------
// Settings: recovery phrase export (guardrail G1)

/// The phrase, serialized straight through to IPC and zeroized on drop. There is deliberately no `Debug`.
pub struct RecoveryPhraseOut(Zeroizing<String>);

impl Serialize for RecoveryPhraseOut {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0.as_str())
    }
}

/// The ONLY way the mnemonic leaves the process. Reachable from the Settings "Recovery" section behind a
/// confirm (G1); the webview must drop the value the moment that surface is dismissed. Never logged here.
#[tauri::command]
pub fn export_recovery_phrase(state: State<'_, VaultState>) -> Result<RecoveryPhraseOut, ApiError> {
    let rt = state.runtime()?;
    let phrase = rt.vault.export_mnemonic(rt.ks.as_ref()).map_err(|e| ApiError::from_vault_open(&e))?;
    Ok(RecoveryPhraseOut(phrase))
}
