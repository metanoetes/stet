//! Thin `#[tauri::command]` wrappers over `store`. Desktop feature only.
//!
//! S5 adds the real surface (append_changes / load_doc taking raw-byte bodies, ack events). Until then
//! the single command below only proves the IPC boundary is wired and that migrations are compiled in.

use crate::store::migrate;

// S5: replace with typed append/load commands; BLOBs travel as `tauri::ipc::Request` raw bodies.
#[tauri::command]
pub fn schema_version() -> usize {
    migrate::latest_version()
}
