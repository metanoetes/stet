use tauri::Manager;

use crate::commands::{self, VaultState};
use crate::store::wire::ApiError;

/// 32 random bytes, hex. A token is not a secret on this machine (the socket is 0600 too): it stops a stale socket from
/// another build or profile answering.
fn mint_bridge_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let state = match app.path().app_data_dir() {
                Ok(dir) => VaultState::open_at(&dir.join("stet.db")),
                Err(e) => VaultState::failed(ApiError::new("quarantined", e.to_string())),
            };
            // The MCP bridge (`docs/HERMES_BRIDGE.md` §7): a socket in the app's own data dir, a token beside it, and a
            // thread that serves the line protocol. Started only when the vault opened, and never restarted: a socket
            // with no vault behind it would answer "the store is closed" forever.
            if let Ok(dir) = app.path().app_data_dir() {
                let token = mint_bridge_token();
                if let Ok(bridge) = state.bridge(token.clone()) {
                    let token_file = dir.join("stet.token");
                    let socket = dir.join("stet.sock");
                    if crate::bridge::write_token(&token_file, &token).is_ok() {
                        let bridge = std::sync::Arc::new(bridge);
                        std::thread::spawn(move || {
                            if let Err(e) = crate::bridge::serve(&socket, bridge) {
                                eprintln!("stet: the MCP bridge stopped: {e}");
                            }
                        });
                    }
                }
            }
            app.manage(state);
            Ok(())
        })
        // Vault/identity/burst commands, plus the Settings surface (Phase 3): model access and the recovery-phrase
        // export (guardrail G1: Settings-only, behind a confirm in the UI; this is its only registered path).
        .invoke_handler(tauri::generate_handler![
            commands::append_change,
            commands::append_events,
            commands::load_doc,
            commands::identity_status,
            commands::l2_bursts,
            commands::lineage_for_node,
            commands::lineage_index,
            commands::lineage_paragraph_map,
            commands::model_configs,
            commands::model_set_config,
            commands::model_set_key,
            commands::model_key_status,
            commands::model_clear_key,
            commands::model_catalog,
            commands::model_test_connection,
            commands::taste_profile,
            commands::taste_set_trait_state,
            commands::taste_add_rule,
            commands::taste_retire_rule,
            commands::taste_reset,
            commands::doc_set_taste_scope,
            commands::doc_set_vault_only,
            commands::proposal_list,
            commands::thread_list,
            commands::proposal_create,
            commands::proposal_request,
            commands::proposal_recompute,
            commands::proposal_resolve,
            commands::thread_create,
            commands::thread_reply,
            commands::thread_set_status,
            commands::thread_move,
            commands::agent_session,
            commands::agent_set_mode,
            commands::agent_set_recipe_muted,
            commands::agent_pass,
            commands::agent_whole_work,
            commands::agent_cancel,
            commands::export_recovery_phrase,
        ])
        .run(tauri::generate_context!())
        .expect("error while running stet");
}
