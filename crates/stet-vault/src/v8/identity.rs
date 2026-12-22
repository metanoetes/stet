//! Key identity for v8 (proposal §3, "Key identity"): a silent secp256k1 root with a 24-word
//! BIP-39 recovery phrase, deterministic HMAC-derived child actors, and BIP-340 signing.
//!
//! - The phrase and the 64-byte seed exist in exactly one place: the `vault_identity` row inside
//!   the SQLCipher file ([`crate::v8::schema::INTERNAL_DDL`]). There is no OS Keychain call,
//!   no key file, no environment lookup, no log line, and no first-launch UI. The only way out is
//!   [`crate::v8::Vault::export_recovery_phrase`].
//! - First open generates 32 bytes of OS entropy (`getrandom`). Tests inject their own through
//!   [`RootEntropy`] and the `*_with_entropy` open variants, so no test touches OS randomness.
//! - Child keys: `HMAC-SHA256(root_seed, "stet/child/v1\0" || operator || "\0" || role || "\0"
//!   || label || "\0" || smallest-unused-index)`. The index is not a secret; the child's
//!   `operator_key` records the link, and its `key_origin` is `derived_child`.
//! - Every key is stored and compared as the 64-hex x-only public key (BIP-340), so v7's legacy
//!   hashes and v8 keys share one `actors.pubkey` shape while staying distinguishable by
//!   `key_origin`.

use hmac::{Hmac, Mac};
use secp256k1::{schnorr, Keypair, Scalar, SecretKey, XOnlyPublicKey};
use sha2::{Digest, Sha256, Sha512};

use crate::store::StoreError;

use super::model::AuthorRole;

type HmacSha256 = Hmac<Sha256>;
type HmacSha512 = Hmac<Sha512>;

/// Standard Nostr NIP-06 BIP-32 derivation path: `m/44'/1237'/0'/0/0`.
pub const NIP06_DERIVATION_PATH: [u32; 5] =
    [44 | 0x8000_0000, 1237 | 0x8000_0000, 0x8000_0000, 0, 0];

/// 32 bytes of entropy from which the root phrase and seed are derived.
///
/// `Debug` is redacted. Production code obtains one from [`generate_entropy`]; tests build one
/// from fixed bytes.
pub struct RootEntropy([u8; 32]);

impl RootEntropy {
    /// Wrap exactly 32 bytes.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        RootEntropy(bytes)
    }
}

impl From<[u8; 32]> for RootEntropy {
    fn from(bytes: [u8; 32]) -> Self {
        RootEntropy(bytes)
    }
}

impl std::fmt::Debug for RootEntropy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RootEntropy(<redacted>)")
    }
}

/// Draw 32 bytes from the OS CSPRNG. The only use of OS randomness in this module.
pub fn generate_entropy() -> Result<RootEntropy, StoreError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| StoreError::Internal(format!("OS entropy unavailable: {error}")))?;
    Ok(RootEntropy(bytes))
}

/// The root key material derived from one entropy. Holds secrets: no `Debug`.
pub struct RootMaterial {
    /// The 24-word English BIP-39 phrase (empty passphrase).
    pub mnemonic: String,
    /// The 64-byte BIP-39 seed (`PBKDF2-HMAC-SHA512(phrase, "")`).
    pub seed: [u8; 64],
    /// The root secret key.
    pub secret_key: SecretKey,
    /// 64 lowercase hex characters: the x-only public key, used as `actors.pubkey`.
    pub pubkey_hex: String,
}

/// Number of words a root phrase must have.
pub const RECOVERY_PHRASE_WORDS: usize = 24;

/// Derive the root from 32 bytes of entropy: 24-word phrase → 64-byte seed → secp256k1 secret.
///
/// The secret is the first 32 seed bytes; in the vanishingly rare case they are not a valid
/// scalar, the candidate is hashed with SHA-256 until one is. The rule is fixed, so the same
/// entropy always yields the same key.
pub fn derive_root(entropy: &RootEntropy) -> Result<RootMaterial, StoreError> {
    let mnemonic = bip39::Mnemonic::from_entropy(&entropy.0)
        .map_err(|error| StoreError::Internal(format!("BIP-39: {error}")))?;
    let mnemonic = mnemonic.to_string();
    debug_assert_eq!(mnemonic.split(' ').count(), RECOVERY_PHRASE_WORDS);
    let parsed = parse_phrase(&mnemonic)?;
    let seed = parsed.to_seed("");
    let secret_key = root_secret_key(&seed)?;
    let pubkey_hex = xonly_hex(&secret_key);
    Ok(RootMaterial {
        mnemonic,
        seed,
        secret_key,
        pubkey_hex,
    })
}

/// Parse and checksum-verify a recovery phrase.
pub fn parse_phrase(phrase: &str) -> Result<bip39::Mnemonic, StoreError> {
    bip39::Mnemonic::parse(phrase)
        .map_err(|error| StoreError::InvalidInput(format!("invalid recovery phrase: {error}")))
}

/// Derive the root secret for a 64-byte BIP-39 seed via BIP-32 / Nostr NIP-06
/// (`m/44'/1237'/0'/0/0`).
pub fn root_secret_key(seed: &[u8; 64]) -> Result<SecretKey, StoreError> {
    let mut mac = HmacSha512::new_from_slice(b"Bitcoin seed")
        .map_err(|_| StoreError::Internal("BIP-32 master HMAC key rejected".into()))?;
    mac.update(seed);
    let master = mac.finalize().into_bytes();
    let il: [u8; 32] = master[..32]
        .try_into()
        .map_err(|_| StoreError::Internal("BIP-32 master IL slice mismatch".into()))?;
    let mut chain_code: [u8; 32] = master[32..]
        .try_into()
        .map_err(|_| StoreError::Internal("BIP-32 master IR slice mismatch".into()))?;
    let mut secret_key = SecretKey::from_secret_bytes(il)
        .map_err(|_| StoreError::Internal("BIP-32 master scalar out of range".into()))?;

    for index in NIP06_DERIVATION_PATH {
        let mut step_mac = HmacSha512::new_from_slice(&chain_code)
            .map_err(|_| StoreError::Internal("BIP-32 child HMAC key rejected".into()))?;
        if index & 0x8000_0000 != 0 {
            step_mac.update(&[0x00]);
            step_mac.update(&secret_key.to_secret_bytes());
        } else {
            let compressed_pk = Keypair::from_secret_key(&secret_key)
                .public_key()
                .serialize();
            step_mac.update(&compressed_pk);
        }
        step_mac.update(&index.to_be_bytes());
        let out = step_mac.finalize().into_bytes();
        let child_il: [u8; 32] = out[..32]
            .try_into()
            .map_err(|_| StoreError::Internal("BIP-32 child IL slice mismatch".into()))?;
        let child_ir: [u8; 32] = out[32..]
            .try_into()
            .map_err(|_| StoreError::Internal("BIP-32 child IR slice mismatch".into()))?;
        let tweak = Scalar::from_be_bytes(child_il)
            .map_err(|_| StoreError::Internal("BIP-32 child tweak scalar out of range".into()))?;
        secret_key = secret_key
            .add_tweak(&tweak)
            .map_err(|_| StoreError::Internal("BIP-32 child tweaked key invalid".into()))?;
        chain_code = child_ir;
    }

    Ok(secret_key)
}

/// The 64-hex x-only public key of a secret key.
pub fn xonly_hex(secret_key: &SecretKey) -> String {
    hex::encode(secret_key.x_only_public_key().0.to_byte_array())
}

/// Parse a 64-hex x-only public key.
pub fn parse_xonly(pubkey_hex: &str) -> Result<XOnlyPublicKey, StoreError> {
    let bytes = hex::decode(pubkey_hex)
        .map_err(|_| StoreError::InvalidInput("pubkey must be 64 hex characters".into()))?;
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| StoreError::InvalidInput("pubkey must be 32 bytes".into()))?;
    XOnlyPublicKey::from_byte_array(bytes)
        .map_err(|_| StoreError::InvalidInput("pubkey is not a valid x-only point".into()))
}

/// The derivation message for a child key (proposal §3). `index` is decimal ASCII.
fn child_message(operator: &str, role: AuthorRole, label: &str, index: u32) -> Vec<u8> {
    let mut message = Vec::with_capacity(64 + operator.len() + label.len());
    message.extend_from_slice(b"stet/child/v1\0");
    message.extend_from_slice(operator.as_bytes());
    message.push(0);
    message.extend_from_slice(role.as_str().as_bytes());
    message.push(0);
    message.extend_from_slice(label.as_bytes());
    message.push(0);
    message.extend_from_slice(index.to_string().as_bytes());
    message
}

/// Derive child secret `index` under `operator` for `(role, label)`. Pure and deterministic:
/// the same seed and arguments always yield the same key.
pub fn derive_child(
    root_seed: &[u8; 64],
    operator: &str,
    role: AuthorRole,
    label: &str,
    index: u32,
) -> Result<SecretKey, StoreError> {
    let mut mac = HmacSha256::new_from_slice(root_seed)
        .map_err(|_| StoreError::Internal("HMAC key length rejected".into()))?;
    mac.update(&child_message(operator, role, label, index));
    let scalar: [u8; 32] = mac.finalize().into_bytes().into();
    SecretKey::from_secret_bytes(scalar)
        .map_err(|_| StoreError::Internal("derived scalar is invalid".into()))
}

/// The child's 64-hex x-only public key, without exposing the secret.
pub fn derive_child_pubkey_hex(
    root_seed: &[u8; 64],
    operator: &str,
    role: AuthorRole,
    label: &str,
    index: u32,
) -> Result<String, StoreError> {
    Ok(xonly_hex(&derive_child(
        root_seed, operator, role, label, index,
    )?))
}

/// A BIP-340 Schnorr signature over a 32-byte message digest, as 64 bytes. Deterministic
/// (no auxiliary randomness), so the same key and digest always produce the same bytes.
pub fn sign_bip340(secret_key: &SecretKey, message32: &[u8; 32]) -> [u8; 64] {
    let keypair = Keypair::from_secret_key(secret_key);
    schnorr::sign_no_aux_rand(message32, &keypair).to_byte_array()
}

/// Verify a BIP-340 signature against a 64-hex x-only public key. `Ok(false)` means the
/// signature does not verify; `Err` means an argument was malformed.
pub fn verify_bip340(
    pubkey_hex: &str,
    message32: &[u8; 32],
    signature: &[u8; 64],
) -> Result<bool, StoreError> {
    let pubkey = parse_xonly(pubkey_hex)?;
    let signature = schnorr::Signature::from_byte_array(*signature);
    Ok(signature.verify(message32, &pubkey).is_ok())
}

/// SHA-256 of the UTF-8 text, for callers that need a 32-byte digest to sign.
pub fn sha256_digest(text: &[u8]) -> [u8; 32] {
    Sha256::digest(text).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed_of(entropy: [u8; 32]) -> [u8; 64] {
        derive_root(&RootEntropy(entropy)).unwrap().seed
    }

    #[test]
    fn root_is_24_words_and_deterministic() {
        let a = derive_root(&RootEntropy([7u8; 32])).unwrap();
        let b = derive_root(&RootEntropy([7u8; 32])).unwrap();
        assert_eq!(a.mnemonic.split(' ').count(), 24);
        assert_eq!(a.mnemonic, b.mnemonic);
        assert_eq!(a.pubkey_hex, b.pubkey_hex);
        assert_eq!(a.pubkey_hex.len(), 64);
        assert_eq!(a.seed, b.seed);
        let other = derive_root(&RootEntropy([8u8; 32])).unwrap();
        assert_ne!(a.pubkey_hex, other.pubkey_hex);
    }

    #[test]
    fn phrase_round_trips_to_the_same_seed() {
        let root = derive_root(&RootEntropy([1u8; 32])).unwrap();
        assert_eq!(parse_phrase(&root.mnemonic).unwrap().to_seed(""), root.seed);
        assert!(parse_phrase("not a phrase").is_err());
    }

    #[test]
    fn children_are_deterministic_and_distinct() {
        let seed = seed_of([9u8; 32]);
        let op = "a".repeat(64);
        let c0 = derive_child_pubkey_hex(&seed, &op, AuthorRole::Bot, "agent", 0).unwrap();
        let c0_again = derive_child_pubkey_hex(&seed, &op, AuthorRole::Bot, "agent", 0).unwrap();
        let c1 = derive_child_pubkey_hex(&seed, &op, AuthorRole::Bot, "agent", 1).unwrap();
        let other_label = derive_child_pubkey_hex(&seed, &op, AuthorRole::Bot, "other", 0).unwrap();
        let other_seed =
            derive_child_pubkey_hex(&seed_of([10u8; 32]), &op, AuthorRole::Bot, "agent", 0)
                .unwrap();
        assert_eq!(c0, c0_again);
        assert_ne!(c0, c1);
        assert_ne!(c0, other_label);
        assert_ne!(c0, other_seed);
        assert_ne!(c0, xonly_hex(&root_secret_key(&seed).unwrap()));
    }

    #[test]
    fn bip340_sign_and_verify() {
        let root = derive_root(&RootEntropy([3u8; 32])).unwrap();
        let digest = sha256_digest(b"stet");
        let sig = sign_bip340(&root.secret_key, &digest);
        assert_eq!(sig, sign_bip340(&root.secret_key, &digest), "deterministic");
        assert!(verify_bip340(&root.pubkey_hex, &digest, &sig).unwrap());
        let mut wrong = digest;
        wrong[0] ^= 1;
        assert!(!verify_bip340(&root.pubkey_hex, &wrong, &sig).unwrap());
        assert!(parse_xonly("zz").is_err());
    }

    #[test]
    fn nip06_vectors_match_official_12_and_24_word_phrases() {
        let phrase12 =
            "leader monkey parrot ring guide accident before fence cannon height naive bean";
        let seed12 = parse_phrase(phrase12).unwrap().to_seed("");
        let sk12 = root_secret_key(&seed12).unwrap();
        assert_eq!(
            hex::encode(sk12.to_secret_bytes()),
            "7f7ff03d123792d6ac594bfa67bf6d0c0ab55b6b1fdb6249303fe861f1ccba9a"
        );
        assert_eq!(
            xonly_hex(&sk12),
            "17162c921dc4d2518f9a101db33695df1afb56ab82f5ff3e5da6eec3ca5cd917"
        );

        let phrase24 = "what bleak badge arrange retreat wolf trade produce cricket blur garlic valid proud rude strong choose busy staff weather area salt hollow arm fade";
        let seed24 = parse_phrase(phrase24).unwrap().to_seed("");
        let sk24 = root_secret_key(&seed24).unwrap();
        assert_eq!(
            hex::encode(sk24.to_secret_bytes()),
            "c15d739894c81a2fcfd3a2df85a0d2c0dbc47a280d092799f144d73d7ae78add"
        );
        assert_eq!(
            xonly_hex(&sk24),
            "d41b22899549e1f3d335a31002cfd382174006e166d3e658e3a5eecdb6463573"
        );
    }
}
