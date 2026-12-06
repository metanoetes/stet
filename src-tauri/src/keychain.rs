//! The OS-keychain port. This file is the only place in the Rust code that touches `keyring`.
//!
//! Guardrail G2: the keychain is a runtime adapter behind `KeyStore`, never a test dependency.
//! - `KeyringStore` is the real adapter. No test instantiates it; `keychain_tests.rs` scans the
//!   source tree and fails if a test (or anything outside the runtime) names it or calls `keyring`.
//! - `EphemeralStore` is an in-memory fake that exists only under `#[cfg(test)]`, so a non-test
//!   build cannot reference it at all.

/// Keychain service name; the account is the `keychain_ref` string from `key_seed`.
pub const SERVICE: &str = "us.chiasm.stet";

/// `key_seed.keychain_ref` for the seed KEK.
pub const SEED_KEK_REF: &str = "stet.seed.v1";

#[derive(Debug, thiserror::Error)]
pub enum KeychainError {
    /// Message only, never key material: `keyring` errors carry the service/account, not the secret.
    #[error("keychain: {0}")]
    Backend(String),
}

/// Load and store the 32-byte KEK by reference name. `load_kek` returns `Ok(None)` when no item exists.
pub trait KeyStore: Send + Sync {
    fn load_kek(&self, reference: &str) -> Result<Option<Vec<u8>>, KeychainError>;
    fn store_kek(&self, reference: &str, kek: &[u8]) -> Result<(), KeychainError>;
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
}

#[cfg(test)]
include!("keychain_tests.rs");
