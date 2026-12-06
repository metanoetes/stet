// Included into `keys` by `include!` so the tests are addressable as `keys::<name>`.

const VECTOR_MNEMONIC: &str = "leader monkey parrot ring guide accident before fence cannon height naive bean";
const VECTOR_PUBKEY_0: &str = "17162c921dc4d2518f9a101db33695df1afb56ab82f5ff3e5da6eec3ca5cd917";

#[test]
fn nip06_vector_0() {
    let seed = seed_from_mnemonic(VECTOR_MNEMONIC, "").unwrap();
    let acct = human_key(&seed).unwrap();
    assert_eq!(hex(&acct.pubkey), VECTOR_PUBKEY_0);
    // The secret is a real BIP-340 key: the secp256k1 Keypair built from it has the same x-only key.
    let kp = secp256k1::Keypair::from_secret_bytes(*acct.secret).unwrap();
    assert_eq!(kp.x_only_public_key().0.to_byte_array(), acct.pubkey);
}

#[test]
fn agent_derivation_deterministic() {
    let entropy = [0x42u8; 32];
    let seed_a = seed_from_entropy(&entropy, "").unwrap();
    let seed_b = seed_from_entropy(&entropy, "").unwrap();
    let a1 = agent_key(&seed_a, 1).unwrap();
    let a1_again = agent_key(&seed_b, 1).unwrap();
    assert_eq!(a1.pubkey, a1_again.pubkey);
    assert_eq!(*a1.secret, *a1_again.secret);

    let human = human_key(&seed_a).unwrap();
    assert_ne!(a1.pubkey, human.pubkey);
    assert_ne!(*a1.secret, *human.secret);
    assert_ne!(agent_key(&seed_a, 2).unwrap().pubkey, a1.pubkey);
    // Account 0 is the human's; asking for it as an agent is refused.
    assert!(agent_key(&seed_a, 0).is_err());
}

#[test]
fn mnemonic_roundtrip_and_validation() {
    let entropy = new_entropy();
    let words = mnemonic_from_entropy(&entropy).unwrap();
    assert_eq!(words.split(' ').count(), 24);
    assert_eq!(*entropy_from_mnemonic(&words).unwrap(), *entropy);
    assert_eq!(*seed_from_mnemonic(&words, "").unwrap(), *seed_from_entropy(&entropy, "").unwrap());

    // A valid 12-word phrase is not something this app mints or recovers from.
    assert!(entropy_from_mnemonic(VECTOR_MNEMONIC).is_err());
    // 24 x "abandon" has an invalid checksum (the valid all-zero phrase ends in "art").
    assert!(entropy_from_mnemonic(&["abandon"; 24].join(" ")).is_err());
    assert!(entropy_from_mnemonic("not a real phrase").is_err());
}

#[test]
fn account_debug_never_shows_the_secret() {
    let acct = human_key(&seed_from_mnemonic(VECTOR_MNEMONIC, "").unwrap()).unwrap();
    let dbg = format!("{acct:?}");
    assert!(dbg.contains("<redacted>"));
    assert!(!dbg.contains(&hex(&*acct.secret)));
}
