//! Pure logic: no tauri, no network, no clock. Callers pass in time (`now_ms`).
//! No rng either, with three named exceptions, all in the identity path: `keys::new_entropy()` (the
//! seed), the 24-byte nonce inside `seal::seal`, and `seal::Key32::random()` (the KEK).
//! `identity` is the one service here that also takes a `Connection` and a `KeyStore`; `keys`,
//! `seal`, `burst`, `lineage` (the Layer 3 prompt builder and strict reply parser) and `models` (the provider
//! request builders / reply parsers) are pure.

pub mod burst;
pub mod identity;
pub mod keys;
pub mod lineage;
pub mod models;
pub mod recipes;
pub mod proposals;
pub mod seal;
pub mod taste;

/// `docs.doc_id`: 16 random bytes as 32 lowercase hex chars. The caller supplies the bytes.
pub fn doc_id_from_bytes(bytes: [u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(32);
    for b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doc_id_is_32_lowercase_hex() {
        assert_eq!(doc_id_from_bytes([0xab; 16]), "ab".repeat(16));
        let seq: [u8; 16] = std::array::from_fn(|i| i as u8);
        assert_eq!(doc_id_from_bytes(seq), "000102030405060708090a0b0c0d0e0f");
    }
}
