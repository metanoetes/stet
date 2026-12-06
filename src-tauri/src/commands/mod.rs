//! Thin `#[tauri::command]` wrappers over `store`. Desktop feature only.
//!
//! S5 adds the real surface (append_changes / load_doc taking raw-byte bodies, ack events). Until then
//! the single command below only proves the IPC boundary is wired and that migrations are compiled in.

use crate::store::migrate;

// S5: wire to Settings only (G1). Deliberately NOT registered in `desktop.rs`'s `invoke_handler`, so the
// webview cannot reach it yet. S5 gives it the vault connection and the real keychain adapter and
// calls `core::identity::export_mnemonic`; nothing else in the app may ask for the recovery phrase.
#[allow(dead_code)]
#[tauri::command]
pub fn export_recovery_phrase() -> Result<String, String> {
    Err("recovery-phrase export is not wired yet (S5)".to_string())
}

// S5: replace with typed append/load commands; BLOBs travel as `tauri::ipc::Request` raw bodies.
#[tauri::command]
pub fn schema_version() -> usize {
    migrate::latest_version()
}
