// Included into `keychain` by `include!`. Guardrail G2, enforced mechanically.
//
// Tokens are built with `concat!` so this file does not contain the strings it scans for.

use std::path::{Path, PathBuf};

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let p = entry.unwrap().path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn keychain_is_only_reachable_from_the_runtime() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rs_files(&src, &mut files);
    assert!(files.len() > 5, "scan found too few files: {files:?}");

    let real_adapter = concat!("Keyring", "Store");
    let crate_call = concat!("keyring", "::");
    let mut offenders = Vec::new();
    for f in &files {
        let rel = f.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        let text = std::fs::read_to_string(f).unwrap();

        // `keyring` itself: only keychain.rs may call it.
        if rel != "keychain.rs" && text.contains(crate_call) {
            offenders.push(format!("{rel}: calls the keyring crate"));
        }
        // The real adapter may be named only by its home and by the desktop runtime (S5 wires it).
        let runtime = rel == "keychain.rs" || rel == "desktop.rs" || rel.starts_with("commands/");
        if !runtime && text.contains(real_adapter) {
            offenders.push(format!("{rel}: names the real keychain adapter"));
        }
    }
    assert!(offenders.is_empty(), "G2 violation: {offenders:?}");
}

#[test]
fn ephemeral_store_roundtrips_and_reports_absence() {
    let ks = EphemeralStore::new();
    assert_eq!(ks.load_kek("r").unwrap(), None);
    ks.store_kek("r", &[7; 32]).unwrap();
    assert_eq!(ks.load_kek("r").unwrap(), Some(vec![7; 32]));
    assert_eq!(ks.len(), 1);
    assert!(ks.delete_kek("r").unwrap(), "deleting an existing item reports true");
    assert!(!ks.delete_kek("r").unwrap(), "deleting an absent item reports false, not an error");
    assert_eq!(ks.load_kek("r").unwrap(), None);
    assert_eq!(ks.len(), 0);
}

#[test]
fn model_keys_live_under_stet_model_config_id_and_never_echo_the_key() {
    const KEY: &str = "sk-tes...-FAKE-0123456789";
    let ks = EphemeralStore::new();

    // The reference scheme: `stet.model.<config_id>`, one per slot, nothing else accepted.
    assert_eq!(model_key_ref("background").unwrap(), format!("stet.model.background"));
    assert_eq!(model_key_ref("agent").unwrap(), "stet.model.agent");
    assert_eq!(model_key_ref("background").unwrap(), format!("{MODEL_KEY_PREFIX}background"));
    for bad in ["other", "", "Background", "background ", "stet.model.background"] {
        assert_eq!(model_key_ref(bad), Err(ModelKeyError::UnknownConfigId(bad.to_string())), "{bad:?}");
    }

    // Before any key: absent, and nothing to load.
    assert!(!model_key_present(&ks, "background").unwrap());
    assert_eq!(load_model_key(&ks, "background").unwrap(), None);

    // Set, then the keychain holds exactly that reference and the status flips for that slot only.
    set_model_key(&ks, "background", KEY).unwrap();
    assert_eq!(ks.references(), ["stet.model.background"]);
    assert!(model_key_present(&ks, "background").unwrap());
    assert!(!model_key_present(&ks, "agent").unwrap(), "slots never share a key");
    let loaded = load_model_key(&ks, "background").unwrap().expect("present");
    assert_eq!(loaded.as_str(), KEY);

    // The ONLY thing the webview learns is a bool: the wire form is `{"present":true}`, nothing else fits.
    let status = crate::store::wire::KeyStatusOut { present: model_key_present(&ks, "background").unwrap() };
    assert_eq!(serde_json::to_string(&status).unwrap(), r#"{"present":true}"#);
    assert_eq!(serde_json::to_string(&crate::store::wire::KeyStatusOut { present: false }).unwrap(), r#"{"present":false}"#);
    // `model_key_status` cannot be made to echo the key: there is no field for it, and a DTO with one more field
    // does not deserialise (deny_unknown_fields), so the renderer's type can never grow one by accident.
    assert!(serde_json::from_str::<crate::store::wire::KeyStatusOut>(r#"{"present":true,"key":"x"}"#).is_err());

    // Malformed keys are refused and nothing is stored.
    let too_long = "x".repeat(MAX_MODEL_KEY_CHARS + 1);
    for bad in ["", "a\nb", "a\tb", too_long.as_str()] {
        assert_eq!(set_model_key(&ks, "agent", bad), Err(ModelKeyError::InvalidKey), "{bad:?}");
    }
    assert!(!model_key_present(&ks, "agent").unwrap());

    // Clear: true when something went, false when nothing was there.
    assert!(clear_model_key(&ks, "background").unwrap());
    assert!(!clear_model_key(&ks, "background").unwrap());
    assert!(!model_key_present(&ks, "background").unwrap());
    assert_eq!(ks.len(), 0);

    // An unknown slot touches nothing.
    assert!(set_model_key(&ks, "nope", KEY).is_err());
    assert!(model_key_present(&ks, "nope").is_err());
    assert!(clear_model_key(&ks, "nope").is_err());
    assert!(load_model_key(&ks, "nope").is_err());
    assert_eq!(ks.len(), 0);
}

/// Accepts a write and loses it: the read-back in `set_model_key` must catch this.
struct ForgetfulStore;

impl KeyStore for ForgetfulStore {
    fn load_kek(&self, _reference: &str) -> Result<Option<Vec<u8>>, KeychainError> {
        Ok(None)
    }
    fn store_kek(&self, _reference: &str, _kek: &[u8]) -> Result<(), KeychainError> {
        Ok(())
    }
    fn delete_kek(&self, _reference: &str) -> Result<bool, KeychainError> {
        Ok(false)
    }
}

#[test]
fn model_key_errors_never_carry_key_material_and_a_lost_write_is_reported() {
    const KEY: &str = "sk-tes...-FAKE-0123456789";
    let ks = EphemeralStore::new();
    set_model_key(&ks, "background", KEY).unwrap();

    let errors = [
        model_key_ref("other").unwrap_err(),
        set_model_key(&ks, "agent", &format!("{KEY}\n")).unwrap_err(),
        set_model_key(&ks, "other", KEY).unwrap_err(),
        model_key_present(&ks, "other").unwrap_err(),
        clear_model_key(&ks, "other").unwrap_err(),
        load_model_key(&ks, "other").unwrap_err(),
        set_model_key(&ForgetfulStore, "agent", KEY).unwrap_err(),
    ];
    assert_eq!(errors[6], ModelKeyError::NotPersisted);
    for e in &errors {
        assert!(!format!("{e:?}").contains(KEY), "Debug: {e:?}");
        assert!(!e.to_string().contains(KEY), "Display: {e}");
    }
    // The builder's key limit and the keychain helper's are the same number.
    assert_eq!(MAX_MODEL_KEY_CHARS, crate::core::models::MAX_KEY_CHARS);
}
