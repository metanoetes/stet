//! BIP39 mnemonic and NIP-06 key derivation (`m/44'/1237'/<account>'/0/0`). Pure: no fs, no keychain,
//! no tauri. The only randomness is `new_entropy`.
//!
//! Zeroizing, honestly: secrets leave this module only in `Zeroizing` wrappers, and `bip39::Mnemonic`
//! wipes itself on drop (its `zeroize` feature). Two things are outside our control and are not
//! pretended away: (1) by-value returns of fixed arrays (`to_seed`, `to_entropy_array`) can leave
//! stack copies, which we overwrite where we hold them but cannot chase through the callee; (2) the
//! intermediate `m`, `m/44'`, ... keys inside `bip32 0.6.0` with the `secp256k1-ffi` backend are
//! `secp256k1::SecretKey` values, which have no wipe-on-drop (the k256 backend would).

use std::fmt::Write as _;
use std::str::FromStr;

use bip32::{DerivationPath, ExtendedPrivateKey};
use bip39::{Language, Mnemonic};
use rand::RngCore;
use zeroize::{Zeroize, Zeroizing};

pub type Seed = Zeroizing<[u8; 64]>;

#[derive(Debug, thiserror::Error)]
pub enum KeysError {
    #[error("not a valid 24-word BIP39 recovery phrase")]
    BadMnemonic,
    #[error("key derivation failed")]
    Derivation,
}

/// One NIP-06 account: the plaintext x-only pubkey and the private key in a zeroizing wrapper.
/// Not `Clone`, not `Serialize`; `Debug` shows the pubkey only.
pub struct Account {
    /// BIP-340 x-only public key. Safe to store and to stamp onto changes.
    pub pubkey: [u8; 32],
    /// The 32-byte secret scalar. Derive it, use it, drop it.
    pub secret: Zeroizing<[u8; 32]>,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Account {{ pubkey: {}, secret: <redacted> }}", hex(&self.pubkey))
    }
}

/// 32 bytes from the OS CSPRNG: the entropy of a 24-word mnemonic.
pub fn new_entropy() -> Zeroizing<[u8; 32]> {
    let mut e = Zeroizing::new([0u8; 32]);
    rand::rngs::OsRng.fill_bytes(&mut *e);
    e
}

/// The 24 BIP39 words for `entropy`, space separated. The only `String` made is the returned
/// `Zeroizing<String>`, allocated at full size up front so it never reallocates (and so never leaves
/// a stale copy behind).
pub fn mnemonic_from_entropy(entropy: &[u8; 32]) -> Result<Zeroizing<String>, KeysError> {
    let m = Mnemonic::from_entropy_in(Language::English, entropy).map_err(|_| KeysError::BadMnemonic)?;
    // 24 words, at most 8 letters each, 23 spaces.
    let mut out = Zeroizing::new(String::with_capacity(24 * 8 + 23));
    write!(out, "{m}").map_err(|_| KeysError::BadMnemonic)?;
    Ok(out)
}

fn parse(mnemonic: &str) -> Result<Mnemonic, KeysError> {
    Mnemonic::parse_in(Language::English, mnemonic).map_err(|_| KeysError::BadMnemonic)
}

/// Recovery path: the 32 bytes of entropy behind a 24-word phrase (checksum verified).
/// Phrases of any other length are refused: this app only ever mints 24.
pub fn entropy_from_mnemonic(mnemonic: &str) -> Result<Zeroizing<[u8; 32]>, KeysError> {
    let m = parse(mnemonic)?;
    let (mut arr, len) = m.to_entropy_array();
    let mut out = Zeroizing::new([0u8; 32]);
    if len != 32 {
        arr.zeroize();
        return Err(KeysError::BadMnemonic);
    }
    out.copy_from_slice(&arr[..32]);
    arr.zeroize();
    Ok(out)
}

/// 64-byte BIP39 seed from any valid BIP39 phrase (12 to 24 words, so the published 12-word NIP-06
/// vector works). The passphrase is empty in this app; the parameter exists for the test vector.
pub fn seed_from_mnemonic(mnemonic: &str, passphrase: &str) -> Result<Seed, KeysError> {
    let m = parse(mnemonic)?;
    let mut seed = Zeroizing::new([0u8; 64]);
    let mut tmp = m.to_seed(passphrase);
    seed.copy_from_slice(&tmp);
    tmp.zeroize();
    Ok(seed)
}

/// The seed straight from entropy, skipping any `String` form of the mnemonic.
pub fn seed_from_entropy(entropy: &[u8; 32], passphrase: &str) -> Result<Seed, KeysError> {
    let m = Mnemonic::from_entropy_in(Language::English, entropy).map_err(|_| KeysError::BadMnemonic)?;
    let mut seed = Zeroizing::new([0u8; 64]);
    let mut tmp = m.to_seed(passphrase);
    seed.copy_from_slice(&tmp);
    tmp.zeroize();
    Ok(seed)
}

/// The key at `m/44'/1237'/{account}'/0/0`.
pub fn nip06_account(seed: &Seed, account: u32) -> Result<Account, KeysError> {
    let path = DerivationPath::from_str(&format!("m/44'/1237'/{account}'/0/0")).map_err(|_| KeysError::Derivation)?;
    let xprv = ExtendedPrivateKey::<secp256k1::SecretKey>::derive_from_path(&seed[..], &path)
        .map_err(|_| KeysError::Derivation)?;
    let sk = xprv.private_key();
    let (xonly, _parity) = sk.x_only_public_key();
    Ok(Account { pubkey: xonly.to_byte_array(), secret: Zeroizing::new(sk.to_secret_bytes()) })
}

/// The author's key: account 0.
pub fn human_key(seed: &Seed) -> Result<Account, KeysError> {
    nip06_account(seed, 0)
}

/// An agent's key: account `n >= 1`. Account 0 is the human's and is refused here.
pub fn agent_key(seed: &Seed, n: u32) -> Result<Account, KeysError> {
    if n == 0 {
        return Err(KeysError::Derivation);
    }
    nip06_account(seed, n)
}

pub fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

#[cfg(test)]
include!("keys_tests.rs");
