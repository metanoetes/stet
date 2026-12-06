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
}
