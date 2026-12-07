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
use crate::store::ghost::{LineageForNodeOut, LineageMilestoneOut, ParagraphMarkOut};
use crate::store::taste::{TasteProfileOut, TasteWriteOut};
use crate::store::proposals::{ProposalOut, ThreadOut};
use crate::workers::agent::{
    run_pass, run_whole_work, AgentConfig, AgentEnv, DocSnapshot, KeyFn as AgentKeyFn, PassOut, Session, SessionView, SweepOut, SweepRequest,
};
use crate::workers::propose::{
    recompute, request_proposal, KeyFn as ProposeKeyFn, ProposeEnv, ProposeError, ProposeRequest, RecomputeRequest,
};
use crate::core::recipes::{Mode, Recipe};
use crate::store::wire::{AgentSnapshotIn, NewProposalIn, ProposalRequestIn, RecomputeIn, ResolveProposalIn};
use crate::store::wire::{
    encode_doc_frame, hex_encode, parse_doc_scope, parse_reset_target, parse_rule_scope, parse_trait_state,
    validate_burst_range, validate_config_id, validate_doc_id, validate_node_id, validate_row_id, AckOut, ApiError, BurstDto, ChangeMetaIn,
    EventsBatchIn, IdentityOut, KeyStatusOut, ModelConfigDto, ModelConfigIn, ModelKeyIn, TestConnectionOut,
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
    /// What the author chose this session: each document's mode and muted recipes. In memory, never in the CRDT, and
    /// gone with the process (cooldowns are *not* here: they are read back from rows).
    session: Arc<Session>,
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

impl VaultState {
    /// Everything the MCP bridge needs, or the error that stopped the vault opening. Called once, at startup: the bridge
    /// outlives every command, so it owns duplicable handles rather than borrowing the state.
    pub fn bridge(&self, token: String) -> Result<crate::bridge::Bridge, ApiError> {
        use crate::store::tools::ToolError;
        let rt = self.runtime()?;
        let access = rt.vault.store_access().map_err(|e| ApiError::from_open(&e))?;
        let (path, key) = (access.path.clone(), access.key.duplicate());
        let writer = access.writer.clone();
        let agent_pubkey = rt.vault.agent_pubkey();
        let session = Arc::clone(&rt.session);
        Ok(crate::bridge::Bridge {
            token,
            open: Box::new(move || crate::store::open::open_reader(&path, &key)),
            write: Box::new(move |job| {
                // The refusal has to survive the writer's error type: the job stashes it and fails the transaction so
                // nothing commits, and the caller reads the stash rather than the (deliberately opaque) store error.
                let refused: Arc<std::sync::Mutex<Option<crate::store::tools::Refusal>>> = Arc::new(std::sync::Mutex::new(None));
                let stash = Arc::clone(&refused);
                let rx = writer.enqueue(Box::new(move |tx| match job(tx) {
                    Ok(()) => Ok(()),
                    Err(ToolError::Refused(r)) => {
                        *stash.lock().unwrap() = Some(r);
                        Err(crate::core::proposals::ProposalError::Invalid("the card was refused").into())
                    }
                    Err(ToolError::Store(e)) => Err(e),
                }));
                match rx.blocking_recv() {
                    Ok(Ok(_)) => Ok(crate::bridge::WriteOutcome::Committed),
                    Ok(Err(e)) => match refused.lock().unwrap().take() {
                        Some(r) => Ok(crate::bridge::WriteOutcome::Refused(r)),
                        None => Err(e),
                    },
                    Err(_) => Err(crate::store::StoreError::QueueClosed),
                }
            }),
            session,
            clock: Arc::new(now_ms),
            mint: Arc::new(mint_id),
            agent_pubkey,
        })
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
    Ok(RuntimeVault { _l2: l2, vault, ks, http: Arc::new(HttpTransport::new()), session: Session::new(now_ms()) })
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
// Ghost View (Phase 3 slice C): three reads. Nothing here can write: each opens a `query_only` reader through the
// vault, takes no key, makes no model call, and never touches the write queue.

/// One paragraph's story: its `l3_lineage` rows and those of every paragraph in its walk (split-from, merged-into),
/// with what became of each. A paragraph the document does not have answers empty, not an error.
#[tauri::command]
pub fn lineage_for_node(state: State<'_, VaultState>, doc_id: String, node_id: String) -> Result<LineageForNodeOut, ApiError> {
    validate_doc_id(&doc_id)?;
    validate_node_id(&node_id)?;
    state.vault()?.lineage_for_node(&doc_id, &node_id).map_err(|e| ApiError::from_open(&e))
}

/// The timeline's milestones, `tx_first` order. No lineage text.
#[tauri::command]
pub fn lineage_index(state: State<'_, VaultState>, doc_id: String) -> Result<Vec<LineageMilestoneOut>, ApiError> {
    validate_doc_id(&doc_id)?;
    state.vault()?.lineage_index(&doc_id).map_err(|e| ApiError::from_open(&e))
}

/// Which paragraphs have history at all (count + latest classification): the gutter's marks.
#[tauri::command]
pub fn lineage_paragraph_map(state: State<'_, VaultState>, doc_id: String) -> Result<Vec<ParagraphMarkOut>, ApiError> {
    validate_doc_id(&doc_id)?;
    state.vault()?.lineage_paragraph_map(&doc_id).map_err(|e| ApiError::from_open(&e))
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
// The Author Taste Profile (Phase 3 slice B2)
//
// Typed in, typed out, no key material anywhere (nothing here touches the keychain or the network). Every write
// answers `{ changed, commitSeq }`: an idempotent or refused call writes NOTHING and says `changed: false`. Nothing
// deletes: a reset is a watermark, a mute is a state, a retired rule keeps its row (`store::taste` is held to that by
// a test). The Tauri layer only parses strings into the core's enums and moves the answer back out.

/// `None` = the vault decided there was nothing to write, so no commit exists to wait for.
async fn await_taste(rx: Option<AckRx>) -> Result<TasteWriteOut, ApiError> {
    match rx {
        None => Ok(TasteWriteOut { changed: false, commit_seq: None }),
        Some(rx) => {
            let ack = await_ack(rx).await?;
            Ok(TasteWriteOut { changed: true, commit_seq: Some(ack.commit_seq) })
        }
    }
}

/// Everything the panel (and, in slice C, Ghost View and the context preview) reads, for one document. Read-only.
#[tauri::command]
pub fn taste_profile(vault: State<'_, VaultState>, doc_id: String) -> Result<TasteProfileOut, ApiError> {
    validate_doc_id(&doc_id)?;
    vault.vault()?.taste_profile(&doc_id, now_ms()).map_err(|e| ApiError::from_open(&e))
}

/// Pin / unpin / mute / unmute: `state` is the state the trait should end in (`active` undoes a pin or a mute).
#[tauri::command]
pub async fn taste_set_trait_state(
    vault: State<'_, VaultState>,
    doc_id: String,
    trait_id: i64,
    state: String,
) -> Result<TasteWriteOut, ApiError> {
    validate_doc_id(&doc_id)?;
    validate_row_id("trait_id", trait_id)?;
    let target = parse_trait_state(&state)?;
    let rx = vault.vault()?.taste_set_trait_state(&doc_id, trait_id, target, now_ms()).map_err(|e| ApiError::from_write(&e))?;
    await_taste(rx).await
}

/// Add an Author Rule. `scope` is explicit (`global` | `document`) because a rule that silently followed the document's
/// scope would be a surprise write.
#[tauri::command]
pub async fn taste_add_rule(
    vault: State<'_, VaultState>,
    doc_id: String,
    scope: String,
    text: String,
    priority: i64,
) -> Result<TasteWriteOut, ApiError> {
    validate_doc_id(&doc_id)?;
    let scope = parse_rule_scope(&scope)?;
    let rx = vault.vault()?.taste_add_rule(&doc_id, scope, &text, priority, now_ms()).map_err(|e| ApiError::from_write(&e))?;
    await_taste(Some(rx)).await
}

/// Soft retire: `retired_ms` is set and the row stays.
#[tauri::command]
pub async fn taste_retire_rule(vault: State<'_, VaultState>, rule_id: i64) -> Result<TasteWriteOut, ApiError> {
    validate_row_id("rule_id", rule_id)?;
    let rx = vault.vault()?.taste_retire_rule(rule_id, now_ms()).map_err(|e| ApiError::from_write(&e))?;
    await_taste(rx).await
}

/// Reset the profile by moving a watermark. `scope` = `global` (no `doc_id`) or `document` (with one). Deletes nothing:
/// the edit history, bursts, lineage and every Ghost View evidence pointer are untouched.
#[tauri::command]
pub async fn taste_reset(vault: State<'_, VaultState>, scope: String, doc_id: Option<String>) -> Result<TasteWriteOut, ApiError> {
    let target = parse_reset_target(&scope, doc_id.as_deref())?;
    let rx = vault.vault()?.taste_reset(target, now_ms()).map_err(|e| ApiError::from_write(&e))?;
    await_taste(Some(rx)).await
}

/// `docs.taste_scope`: `global` | `document_only` | `excluded`. Works before the document's first keystroke.
#[tauri::command]
pub async fn doc_set_taste_scope(vault: State<'_, VaultState>, doc_id: String, scope: String) -> Result<TasteWriteOut, ApiError> {
    validate_doc_id(&doc_id)?;
    let scope = parse_doc_scope(&scope)?;
    let rx = vault.vault()?.doc_set_taste_scope(&doc_id, scope, now_ms()).map_err(|e| ApiError::from_write(&e))?;
    await_taste(rx).await
}

/// The author's promise that a document stays inside the app (`0007`). Idempotent: `changed: false` writes nothing.
#[tauri::command]
pub async fn doc_set_vault_only(vault: State<'_, VaultState>, doc_id: String, vault_only: bool) -> Result<TasteWriteOut, ApiError> {
    validate_doc_id(&doc_id)?;
    let rx = vault.vault()?.doc_set_vault_only(&doc_id, vault_only, now_ms()).map_err(|e| ApiError::from_write(&e))?;
    await_taste(rx).await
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

// ---------------------------------------------------------------------------------------------------------------------
// The margin (Phase 4 slice A): proposals and threads
//
// Nothing here can write the document: the only command that appends an Automerge change is `append_change`, and the
// webview alone calls it. A proposal is a row; `proposal_resolve` records the webview's already-applied, human-authored
// change (checked against stored rows; see `store::proposals`). A refused request answers code `refused`, which the
// storage badge ignores. The model-backed commands run on the blocking pool with the one shared transport.

/// One sentence for both model-backed doors, so the author reads the same promise wherever they hit it.
const VAULT_ONLY: &str = "This document is vault-only: nothing in it is sent to a model or an agent.";

fn mint_id(prefix: &str) -> String {
    const B32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut bytes = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let tail: String = bytes.iter().map(|b| B32[(b & 31) as usize] as char).collect();
    format!("{prefix}{tail}")
}

/// What a margin write answers when the new id matters to the caller.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MarginWriteOut {
    pub id: String,
    pub commit_seq: u64,
}

async fn margin_ack(rx: AckRx, id: String) -> Result<MarginWriteOut, ApiError> {
    let ack = await_ack(rx).await?;
    Ok(MarginWriteOut { id, commit_seq: ack.commit_seq })
}

fn propose_error(e: &ProposeError) -> ApiError {
    match e {
        // "AI is off" and "no key" are Settings facts, not storage ones: the margin shows the words.
        ProposeError::Disabled | ProposeError::MissingKey | ProposeError::Config(_) => ApiError::new("model", e.to_string()),
        ProposeError::Model(m) => ApiError::from_model(m),
        ProposeError::Reply(p) => ApiError::new("refused", p.to_string()),
        ProposeError::Store(s) => ApiError::from_write(s),
    }
}

fn propose_env(rt: &RuntimeVault) -> Result<ProposeEnv, ApiError> {
    let access = rt.vault.store_access().map_err(|e| ApiError::from_open(&e))?;
    let ks = rt.ks.clone();
    let keys: ProposeKeyFn = Arc::new(move |id: ConfigId| keychain::load_model_key(ks.as_ref(), id.as_str()).ok().flatten());
    Ok(ProposeEnv::new(access, rt.http.clone(), keys, rt.vault.identity().agent_pubkey))
}

#[tauri::command]
pub fn proposal_list(state: State<'_, VaultState>, doc_id: String) -> Result<Vec<ProposalOut>, ApiError> {
    validate_doc_id(&doc_id)?;
    state.vault()?.proposals(&doc_id).map_err(|e| ApiError::from_open(&e))
}

#[tauri::command]
pub fn thread_list(state: State<'_, VaultState>, doc_id: String) -> Result<Vec<ThreadOut>, ApiError> {
    validate_doc_id(&doc_id)?;
    state.vault()?.threads(&doc_id).map_err(|e| ApiError::from_open(&e))
}

/// Store a proposal whose text the caller already has (the agent's tool call in slice 4B). No model call.
#[tauri::command]
pub async fn proposal_create(state: State<'_, VaultState>, req: NewProposalIn) -> Result<MarginWriteOut, ApiError> {
    let id = mint_id("p_");
    let rx = state.vault()?.proposal_create(id.clone(), req, now_ms())?;
    margin_ack(rx, id).await
}

/// Ask the Main Writing Agent about one paragraph. With no `threadId`, the instruction opens a thread first (the
/// margin comment that gets an answer), and the proposal belongs to it.
#[tauri::command]
pub async fn proposal_request(state: State<'_, VaultState>, req: ProposalRequestIn) -> Result<ProposalOut, ApiError> {
    req.validate()?;
    if req.instruction.trim().is_empty() {
        return Err(ApiError::new("invalid", "say what you want done to the paragraph"));
    }
    let rt = state.runtime()?;
    // The document's promise, before any thread row or model call: nothing in a vault-only document leaves the app.
    if rt.vault.doc_is_vault_only(&req.doc_id).map_err(|e| ApiError::from_open(&e))? {
        return Err(ApiError::new("refused", VAULT_ONLY));
    }
    let thread_id = match req.thread_id.clone() {
        Some(t) => t,
        None => {
            let t = mint_id("t_");
            let rx = rt.vault.thread_create(t.clone(), mint_id("m_"), req.doc_id.clone(), req.node_id.clone(), req.instruction.clone(), now_ms())?;
            await_ack(rx).await?;
            t
        }
    };
    let env = propose_env(rt)?;
    let proposal_id = mint_id("p_");
    run_blocking(move || {
        request_proposal(
            &env,
            &ProposeRequest {
                proposal_id: &proposal_id,
                doc_id: &req.doc_id,
                node_id: &req.node_id,
                thread_id: Some(&thread_id),
                instruction: &req.instruction,
                before_text: &req.before_text,
                base_heads: &req.base_heads,
                context: req.context.as_deref(),
                now_ms: now_ms(),
            },
        )
    })
    .await?
    .map_err(|e| propose_error(&e))
}

/// A **new** proposal for the paragraph as it is now. The stale row is left exactly as it was.
#[tauri::command]
pub async fn proposal_recompute(state: State<'_, VaultState>, req: RecomputeIn) -> Result<ProposalOut, ApiError> {
    req.validate()?;
    if state.vault()?.proposal_is_vault_only(&req.proposal_id).map_err(|e| ApiError::from_open(&e))? {
        return Err(ApiError::new("refused", VAULT_ONLY));
    }
    let env = propose_env(state.runtime()?)?;
    let new_id = mint_id("p_");
    run_blocking(move || {
        recompute(
            &env,
            &RecomputeRequest {
                old_proposal_id: &req.proposal_id,
                new_proposal_id: &new_id,
                node_id: &req.node_id,
                before_text: &req.before_text,
                base_heads: &req.base_heads,
                context: req.context.as_deref(),
                now_ms: now_ms(),
            },
        )
    })
    .await?
    .map_err(|e| propose_error(&e))
}

/// Accept / Modify / Dismiss. For Accept and Modify the webview has already applied and persisted the human's change.
#[tauri::command]
pub async fn proposal_resolve(state: State<'_, VaultState>, req: ResolveProposalIn) -> Result<AckOut, ApiError> {
    let rx = state.vault()?.proposal_resolve(req, now_ms())?;
    await_ack(rx).await
}

#[tauri::command]
pub async fn thread_create(state: State<'_, VaultState>, doc_id: String, node_id: String, body: String) -> Result<MarginWriteOut, ApiError> {
    let id = mint_id("t_");
    let rx = state.vault()?.thread_create(id.clone(), mint_id("m_"), doc_id, node_id, body, now_ms())?;
    margin_ack(rx, id).await
}

#[tauri::command]
pub async fn thread_reply(
    state: State<'_, VaultState>,
    thread_id: String,
    body: String,
    parents: Option<Vec<String>>,
    kind: Option<String>,
) -> Result<MarginWriteOut, ApiError> {
    let id = mint_id("m_");
    let rx = state.vault()?.thread_reply(id.clone(), thread_id, body, parents.unwrap_or_default(), kind, now_ms())?;
    margin_ack(rx, id).await
}

/// `open` | `resolved`.
#[tauri::command]
pub async fn thread_set_status(state: State<'_, VaultState>, thread_id: String, status: String) -> Result<AckOut, ApiError> {
    let rx = state.vault()?.thread_set_status(thread_id, status)?;
    await_ack(rx).await
}

/// Re-anchor a thread to another live paragraph: how the author puts a comment on the other half of a split.
#[tauri::command]
pub async fn thread_move(state: State<'_, VaultState>, thread_id: String, node_id: String) -> Result<AckOut, ApiError> {
    let rx = state.vault()?.thread_move(thread_id, node_id)?;
    await_ack(rx).await
}

// ---------------------------------------------------------------------------------------------------------------------
// The margin agent (Phase 4 slice B): modes, passes, Whole-Work Upgrade
//
// The webview owns the document and Rust cannot read a paragraph (D1), so every pass carries the paragraphs and heads the
// webview read in the same turn. The agent's output is a proposal ROW; nothing here can write the document. A pass is
// one bounded, synchronous decision run on the blocking pool; the first thing it does is look the mode up in a table
// (`core::recipes::allowed_recipes`), and the agent slot (`config_id = 'agent'`) is the only model it ever calls.

fn agent_env(rt: &RuntimeVault) -> Result<AgentEnv, ApiError> {
    let access = rt.vault.store_access().map_err(|e| ApiError::from_open(&e))?;
    let ks = rt.ks.clone();
    let keys: AgentKeyFn = Arc::new(move |id: ConfigId| keychain::load_model_key(ks.as_ref(), id.as_str()).ok().flatten());
    Ok(AgentEnv {
        access,
        transport: rt.http.clone(),
        keys,
        agent_pubkey: rt.vault.identity().agent_pubkey,
        clock: Arc::new(now_ms),
        mint_id: Arc::new(|| mint_id("p_")),
        session: rt.session.clone(),
        config: AgentConfig { burst: rt.vault.l2_config().clone(), ..AgentConfig::default() },
    })
}

fn parse_mode(s: &str) -> Result<Mode, ApiError> {
    Mode::from_str(s).ok_or_else(|| ApiError::new("invalid", "mode must be 'summoned', 'active_drafting' or 'active_revising'"))
}

/// The document's mode and muted recipes for this session (`summoned` and none until the author says otherwise).
#[tauri::command]
pub fn agent_session(state: State<'_, VaultState>, doc_id: String) -> Result<SessionView, ApiError> {
    validate_doc_id(&doc_id)?;
    Ok(state.runtime()?.session.view(&doc_id))
}

/// Takes effect on the next pass: a pass already running keeps the mode it started with.
#[tauri::command]
pub fn agent_set_mode(state: State<'_, VaultState>, doc_id: String, mode: String) -> Result<SessionView, ApiError> {
    validate_doc_id(&doc_id)?;
    let mode = parse_mode(&mode)?;
    let rt = state.runtime()?;
    rt.session.set_mode(&doc_id, mode);
    Ok(rt.session.view(&doc_id))
}

/// The one-click mute on a card: this recipe stays quiet for this document for the session, in every mode.
#[tauri::command]
pub fn agent_set_recipe_muted(state: State<'_, VaultState>, doc_id: String, recipe: String, muted: bool) -> Result<SessionView, ApiError> {
    validate_doc_id(&doc_id)?;
    let recipe = Recipe::from_str(&recipe).ok_or_else(|| ApiError::new("invalid", "unknown recipe"))?;
    let rt = state.runtime()?;
    rt.session.set_muted(&doc_id, recipe, muted);
    Ok(rt.session.view(&doc_id))
}

/// One Active-mode pass: at most one card, usually none. The answer says why nothing happened when nothing did.
#[tauri::command]
pub async fn agent_pass(state: State<'_, VaultState>, req: AgentSnapshotIn) -> Result<PassOut, ApiError> {
    let snapshot = DocSnapshot::from_wire(req)?;
    let env = agent_env(state.runtime()?)?;
    let report = run_blocking(move || run_pass(&env, &snapshot)).await?.map_err(|e| ApiError::from_write(&e))?;
    Ok(PassOut::from(&report))
}

/// Whole-Work Upgrade: manual, Summoned only, walks the paragraphs with `profile`'s recipes, at most five cards.
#[tauri::command]
pub async fn agent_whole_work(state: State<'_, VaultState>, req: AgentSnapshotIn, profile: String) -> Result<SweepOut, ApiError> {
    let profile = parse_mode(&profile)?;
    let snapshot = DocSnapshot::from_wire(req)?;
    let env = agent_env(state.runtime()?)?;
    let report = run_blocking(move || run_whole_work(&env, &SweepRequest { snapshot, profile })).await?.map_err(|e| ApiError::from_write(&e))?;
    Ok(SweepOut::from(&report))
}

/// Stop a running sweep after the turn in flight. Cards already made stay. `false` = nothing was running.
#[tauri::command]
pub fn agent_cancel(state: State<'_, VaultState>, doc_id: String) -> Result<bool, ApiError> {
    validate_doc_id(&doc_id)?;
    Ok(state.runtime()?.session.cancel(&doc_id))
}
