//! Pure logic: no tauri, no fs, no network, no clock, no rng.
//! Callers pass in entropy and time. Keys, sealing and burst chunking land here in later slices.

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
