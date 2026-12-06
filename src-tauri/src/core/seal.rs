//! Seals the 32-byte seed entropy under a 32-byte KEK with XChaCha20-Poly1305.
//!
//! AAD is `b"stet/seed/v1" || human_xonly_pubkey`, so a sealed row cannot be moved to another vault
//! or swapped between identities: opening with any other pubkey fails authentication.
//!
//! Pure: no fs, no keychain, no tauri. The only randomness is the 24-byte nonce in `seal` and the
//! KEK generator `Key32::random`.

use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    XChaCha20Poly1305, XNonce,
};
use rand::RngCore;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// Domain separator, the first half of the AAD.
pub const AAD_DOMAIN: &[u8] = b"stet/seed/v1";

#[derive(Debug, thiserror::Error)]
pub enum SealError {
    #[error("key encryption key must be exactly 32 bytes")]
    KeyLength,
    #[error("encryption failed")]
    Seal,
    #[error("could not open the sealed seed: wrong key, wrong identity (AAD), or corrupted data")]
    Open,
    #[error("sealed seed decrypted to the wrong length")]
    PlaintextLength,
}

/// A 32-byte key encryption key. Wiped on drop; `Debug` is redacted.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct Key32([u8; 32]);

impl Key32 {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Key32(bytes)
    }

    pub fn from_slice(bytes: &[u8]) -> Result<Self, SealError> {
        let arr: [u8; 32] = bytes.try_into().map_err(|_| SealError::KeyLength)?;
        Ok(Key32(arr))
    }

    /// Fresh KEK from the OS CSPRNG. Not persisted by this module.
    pub fn random() -> Self {
        let mut k = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut k);
        Key32(k)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl std::fmt::Debug for Key32 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key32(<redacted>)")
    }
}

/// What `key_seed.nonce` and `key_seed.sealed` hold. Safe to persist in plaintext columns.
#[derive(Clone, PartialEq, Eq)]
pub struct Sealed {
    pub nonce: [u8; 24],
    /// 32-byte ciphertext followed by the 16-byte Poly1305 tag.
    pub ciphertext: Vec<u8>,
}

impl std::fmt::Debug for Sealed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sealed({} bytes)", self.ciphertext.len())
    }
}

fn aad(human_xonly: &[u8; 32]) -> [u8; 12 + 32] {
    let mut out = [0u8; 12 + 32];
    out[..12].copy_from_slice(AAD_DOMAIN);
    out[12..].copy_from_slice(human_xonly);
    out
}

fn cipher(kek: &Key32) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new(&(*kek.as_bytes()).into())
}

/// Encrypt `entropy` under `kek`, binding it to `human_xonly`. A fresh random nonce every call.
pub fn seal(kek: &Key32, entropy: &[u8; 32], human_xonly: &[u8; 32]) -> Result<Sealed, SealError> {
    let mut nonce = [0u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let ciphertext = cipher(kek)
        .encrypt(&XNonce::from(nonce), Payload { msg: entropy, aad: &aad(human_xonly) })
        .map_err(|_| SealError::Seal)?;
    Ok(Sealed { nonce, ciphertext })
}

/// Decrypt. Any mismatch in key, nonce, ciphertext or AAD is `SealError::Open`; never garbage.
pub fn open(
    kek: &Key32,
    sealed: &Sealed,
    human_xonly: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>, SealError> {
    let plain = Zeroizing::new(
        cipher(kek)
            .decrypt(
                &XNonce::from(sealed.nonce),
                Payload { msg: &sealed.ciphertext, aad: &aad(human_xonly) },
            )
            .map_err(|_| SealError::Open)?,
    );
    let mut out = Zeroizing::new([0u8; 32]);
    if plain.len() != 32 {
        return Err(SealError::PlaintextLength);
    }
    out.copy_from_slice(&plain);
    Ok(out)
}

#[cfg(test)]
include!("seal_tests.rs");
