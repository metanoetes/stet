//! The OS-keychain port. This file is the only place in the Rust code that touches `keyring`.
//!
//! Guardrail G2: the keychain is a runtime adapter behind `KeyStore`, never a test dependency.
//! - `KeyringStore` is the real adapter. No test instantiates it; `keychain_tests.rs` scans the
//!   source tree and fails if a test (or anything outside the runtime) names it or calls `keyring`.
//! - `EphemeralStore` is an in-memory fake that exists only under `#[cfg(test)]`, so a non-test
//!   build cannot reference it at all.
//!
//! Phase 3 adds the model-key scheme on top of the same trait: provider API keys are filed under
//! `stet.model.<config_id>` (`model_key_ref`), one per slot, and the helpers below are the only code that touches
//! them. `model_key_present` answers a bool; `load_model_key` is for the process about to use the key and must
//! never be routed to the webview.

use zeroize::Zeroizing;

/// Keychain service name; the account is the `keychain_ref` string from `key_seed`.
pub const SERVICE: &str = "us.chiasm.stet";

/// `key_seed.keychain_ref` for the seed KEK.
pub const SEED_KEK_REF: &str = "stet.seed.v1";

/// Prefix of the keychain accounts holding provider API keys (Phase 3): `stet.model.<config_id>`, one per slot.
pub const MODEL_KEY_PREFIX: &str = "stet.model.";

/// The keychain reference for a model slot's API key. The only place the scheme is spelled out.
///
/// The reference names the slot, never the provider (a slot keeps its key when the author switches provider
/// families) and never anything derived from the key itself.
pub fn model_key_ref(config_id: &str) -> Result<String, ModelKeyError> {
    match config_id {
        "background" | "agent" => Ok(format!("{MODEL_KEY_PREFIX}{config_id}")),
        other => Err(ModelKeyError::UnknownConfigId(other.to_string())),
    }
}

/// Failures of the model-key helpers. Message only: never key material.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelKeyError {
    #[error("unknown model config id {0:?} (expected 'background' or 'agent')")]
    UnknownConfigId(String),
    #[error("the API key is not usable (empty, too long, or contains control characters)")]
    InvalidKey,
    #[error("the keychain did not return the key it was just given; refusing to report it as stored")]
    NotPersisted,
    #[error(transparent)]
    Backend(#[from] KeychainError),
}

/// Store a provider API key under `stet.model.<config_id>`, confirming the keychain hands it back before
/// reporting success. The key is borrowed, never copied into anything that outlives the call, and never
/// returned. Ollama slots need no key, but storing one is not an error (the builder simply ignores it).
pub fn set_model_key(ks: &dyn KeyStore, config_id: &str, key: &str) -> Result<(), ModelKeyError> {
    let reference = model_key_ref(config_id)?;
    if key.is_empty() || key.len() > MAX_MODEL_KEY_CHARS || key.chars().any(char::is_control) {
        return Err(ModelKeyError::InvalidKey);
    }
    ks.store_kek(&reference, key.as_bytes())?;
    let back = ks.load_kek(&reference)?;
    if back.as_deref() != Some(key.as_bytes()) {
        return Err(ModelKeyError::NotPersisted);
    }
    Ok(())
}

/// Whether a key exists for the slot. This is the ONLY thing the webview ever learns about a model key: a bool.
pub fn model_key_present(ks: &dyn KeyStore, config_id: &str) -> Result<bool, ModelKeyError> {
    let reference = model_key_ref(config_id)?;
    Ok(ks.load_kek(&reference)?.is_some_and(|k| !k.is_empty()))
}

/// Remove the slot's key. `Ok(true)` when something was deleted, `Ok(false)` when none existed.
pub fn clear_model_key(ks: &dyn KeyStore, config_id: &str) -> Result<bool, ModelKeyError> {
    let reference = model_key_ref(config_id)?;
    Ok(ks.delete_kek(&reference)?)
}

/// The key for a slot, for the process that is about to use it (`commands::model_test_connection`, the Layer 3
/// worker). Zeroized on drop. Nothing may hand this to the webview.
pub fn load_model_key(ks: &dyn KeyStore, config_id: &str) -> Result<Option<Zeroizing<String>>, ModelKeyError> {
    let reference = model_key_ref(config_id)?;
    match ks.load_kek(&reference)? {
        Some(bytes) if !bytes.is_empty() => {
            let text = String::from_utf8(bytes).map_err(|_| ModelKeyError::InvalidKey)?;
            Ok(Some(Zeroizing::new(text)))
        }
        _ => Ok(None),
    }
}

/// Mirrors `core::models::MAX_KEY_CHARS`; the two are checked against each other by test.
const MAX_MODEL_KEY_CHARS: usize = 4_096;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeychainError {
    /// Message only, never key material: `keyring` errors carry the service/account, not the secret.
    #[error("keychain: {0}")]
    Backend(String),
}

/// Load, store and delete secrets by reference name. `load_kek` returns `Ok(None)` when no item exists and
/// `delete_kek` returns whether an item was removed. Despite the name, the same three operations carry the
/// 32-byte KEKs and the provider API keys (`stet.model.*`).
pub trait KeyStore: Send + Sync {
    fn load_kek(&self, reference: &str) -> Result<Option<Vec<u8>>, KeychainError>;
    fn store_kek(&self, reference: &str, kek: &[u8]) -> Result<(), KeychainError>;
    fn delete_kek(&self, reference: &str) -> Result<bool, KeychainError>;
}

/// The real adapter: the macOS Keychain / Windows Credential Manager / Secret Service.
/// Compiled only with the `keychain` feature (on in `desktop`), so `cargo test` never contains it.
#[cfg(feature = "keychain")]
pub struct KeyringStore;

#[cfg(feature = "keychain")]
impl KeyringStore {
    pub fn new() -> Self {
        KeyringStore
    }

    fn entry(reference: &str) -> Result<keyring::Entry, KeychainError> {
        keyring::Entry::new(SERVICE, reference).map_err(|e| KeychainError::Backend(e.to_string()))
    }
}

#[cfg(feature = "keychain")]
impl Default for KeyringStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "keychain")]
impl KeyStore for KeyringStore {
    fn load_kek(&self, reference: &str) -> Result<Option<Vec<u8>>, KeychainError> {
        match Self::entry(reference)?.get_secret() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(KeychainError::Backend(e.to_string())),
        }
    }

    fn store_kek(&self, reference: &str, kek: &[u8]) -> Result<(), KeychainError> {
        Self::entry(reference)?.set_secret(kek).map_err(|e| KeychainError::Backend(e.to_string()))
    }

    fn delete_kek(&self, reference: &str) -> Result<bool, KeychainError> {
        match Self::entry(reference)?.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(e) => Err(KeychainError::Backend(e.to_string())),
        }
    }
}

/// In-memory fake. `#[cfg(test)]` only: a non-test build cannot name this type.
#[cfg(test)]
pub struct EphemeralStore {
    items: std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>,
}

#[cfg(test)]
impl EphemeralStore {
    pub fn new() -> Self {
        EphemeralStore { items: Default::default() }
    }

    pub fn len(&self) -> usize {
        self.items.lock().unwrap().len()
    }

    /// The references filed in this store, sorted. Never the values.
    pub fn references(&self) -> Vec<String> {
        let mut refs: Vec<String> = self.items.lock().unwrap().keys().cloned().collect();
        refs.sort();
        refs
    }
}

#[cfg(test)]
impl KeyStore for EphemeralStore {
    fn load_kek(&self, reference: &str) -> Result<Option<Vec<u8>>, KeychainError> {
        Ok(self.items.lock().unwrap().get(reference).cloned())
    }

    fn store_kek(&self, reference: &str, kek: &[u8]) -> Result<(), KeychainError> {
        self.items.lock().unwrap().insert(reference.to_string(), kek.to_vec());
        Ok(())
    }

    fn delete_kek(&self, reference: &str) -> Result<bool, KeychainError> {
        Ok(self.items.lock().unwrap().remove(reference).is_some())
    }
}

#[cfg(test)]
include!("keychain_tests.rs");
