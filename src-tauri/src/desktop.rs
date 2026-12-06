use tauri::Manager;

use crate::commands::{self, VaultState};
use crate::store::wire::ApiError;

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let state = match app.path().app_data_dir() {
                Ok(dir) => VaultState::open_at(&dir.join("stet.db")),
                Err(e) => VaultState::failed(ApiError::new("quarantined", e.to_string())),
            };
            app.manage(state);
            Ok(())
        })
        // Guardrail G1: only vault/identity/burst commands are exposed; `export_recovery_phrase` stays out.
        .invoke_handler(tauri::generate_handler![
            commands::append_change,
            commands::append_events,
            commands::load_doc,
            commands::identity_status,
            commands::l2_bursts,
        ])
        .run(tauri::generate_context!())
        .expect("error while running stet");
}
