//! Caller-injected SQLCipher key material.
//!
//! The store never reads an OS keychain, environment variable, or file for its key. Tests and the
//! future DSH host construct a [`Key`] themselves and pass it to `Vault::open`/`open_in_memory`.

use super::error::StoreError;

/// A 32-byte SQLCipher raw key.
///
/// `Debug` is redacted. Bytes are wiped on drop on a best-effort basis (the compiler is not
/// required to preserve that wipe), and the key is never written to logs or error messages.
#[derive(Clone)]
pub struct Key([u8; 32]);

impl Key {
    /// Build a key from exactly 32 bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Key(bytes)
    }

    /// Build a key from a slice, failing with [`StoreError::KeyLength`] if it is not 32 bytes.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, StoreError> {
        let arr: [u8; 32] = bytes.try_into().map_err(|_| StoreError::KeyLength)?;
        Ok(Key(arr))
    }

    /// Build a key from 64 lowercase or uppercase hex characters.
    pub fn from_hex(text: &str) -> Result<Self, StoreError> {
        if text.len() != 64 {
            return Err(StoreError::InvalidKeyHex);
        }
        let bytes = hex::decode(text).map_err(|_| StoreError::InvalidKeyHex)?;
        Self::from_slice(&bytes)
    }

    /// SQLCipher raw-key pragma literal: `x'<64 lowercase hex>'`.
    ///
    /// Kept crate-private so the raw key never appears in a public API string.
    pub(crate) fn pragma_literal(&self) -> String {
        let mut s = String::with_capacity(67);
        s.push_str("x'");
        for byte in self.0 {
            s.push(char::from_digit((byte >> 4) as u32, 16).expect("nibble"));
            s.push(char::from_digit((byte & 0x0f) as u32, 16).expect("nibble"));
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

impl Drop for Key {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}
