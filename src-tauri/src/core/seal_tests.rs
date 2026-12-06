// Included into `seal` by `include!` so the test is addressable as `seal::roundtrip_and_aad_binding`.
// Pure: ephemeral keys only, no keychain (guardrail G2).

#[test]
fn roundtrip_and_aad_binding() {
    let kek = Key32::random();
    let entropy = [0x5a; 32];
    let human = [0x11; 32];
    let sealed = seal(&kek, &entropy, &human).unwrap();

    // 32 bytes of ciphertext plus the 16-byte tag; and the plaintext is not sitting in it.
    assert_eq!(sealed.ciphertext.len(), 48);
    assert_ne!(&sealed.ciphertext[..32], &entropy[..]);

    // Round-trips.
    assert_eq!(*open(&kek, &sealed, &human).unwrap(), entropy);

    // A different human pubkey in the AAD must fail, not return garbage.
    let other = [0x12; 32];
    assert!(matches!(open(&kek, &sealed, &other), Err(SealError::Open)));

    // A different KEK fails.
    assert!(matches!(open(&Key32::random(), &sealed, &human), Err(SealError::Open)));

    // A flipped ciphertext bit fails.
    let mut tampered = sealed.clone();
    tampered.ciphertext[0] ^= 1;
    assert!(matches!(open(&kek, &tampered, &human), Err(SealError::Open)));

    // A flipped nonce bit fails.
    let mut tampered = sealed.clone();
    tampered.nonce[0] ^= 1;
    assert!(matches!(open(&kek, &tampered, &human), Err(SealError::Open)));

    // Fresh nonce per call: sealing the same input twice gives different outputs.
    let again = seal(&kek, &entropy, &human).unwrap();
    assert_ne!(again.nonce, sealed.nonce);
    assert_ne!(again.ciphertext, sealed.ciphertext);
}
