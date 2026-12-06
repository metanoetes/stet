//! Tauri 2 host glue. Compiled only under the `desktop` feature so the
//! default `cargo test` build never pulls in tauri/wry/gtk.

use serde::Serialize;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{AppHandle, Manager, State};

use crate::journal::{Journal, TraceEvent};
use crate::vaults::{self, VaultEntry};

/// Ack payload: `{ ackedSeq }` (camelCase on the wire).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ack {
    pub acked_seq: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultList {
    pub vaults: Vec<VaultEntry>,
}

pub struct JournalState {
    pub app_dir: PathBuf,
    /// The single currently unlocked vault, if any. Never two keys.
    pub journal: Mutex<Option<Journal>>,
}

#[tauri::command]
fn vault_list(state: State<JournalState>) -> Result<VaultList, String> {
    Ok(VaultList {
        vaults: vaults::list_vaults(&state.app_dir).map_err(|e| e.to_string())?,
    })
}

#[tauri::command]
fn vault_create(
    name: String,
    password: String,
    state: State<JournalState>,
) -> Result<VaultEntry, String> {
    let mut cur = state.journal.lock().unwrap();
    // One vault at a time: drop the previous key first.
    if let Some(j) = cur.as_ref() {
        j.lock();
    }
    *cur = None;
    if password.is_empty() {
        return Err("password must not be empty".to_string());
    }
    let entry = vaults::create_entry(&state.app_dir, &name)?;
    let path = vaults::vault_journal_path(&state.app_dir, &entry.id);
    let j = Journal::new(path);
    if let Err(e) = j.init(&password) {
        let _ = vaults::remove_entry(&state.app_dir, &entry.id);
        return Err(e.to_string());
    }
    // init stores the data key: this vault is now the current one.
    *cur = Some(j);
    Ok(entry)
}

#[tauri::command]
fn vault_open(
    id: String,
    password: String,
    state: State<JournalState>,
) -> Result<crate::journal::LoadResult, String> {
    let list = vaults::list_vaults(&state.app_dir).map_err(|e| e.to_string())?;
    let entry = list
        .iter()
        .find(|v| v.id == id)
        .ok_or_else(|| "unknown vault".to_string())?;
    let path = vaults::vault_journal_path(&state.app_dir, &entry.id);
    // Drop any previous key before deriving a new one.
    {
        let mut cur = state.journal.lock().unwrap();
        if let Some(prev) = cur.as_ref() {
            prev.lock();
        }
        *cur = None;
    }
    let j = Journal::new(path);
    let r = j
        .unlock(&password)
        .map_err(|e| e.to_string())?;
    if r.locked || r.undecryptable {
        // Bad passphrase or corrupt header: do NOT install.
        return Ok(r);
    }
    let mut cur = state.journal.lock().unwrap();
    *cur = Some(j);
    Ok(r)
}

#[tauri::command]
fn vault_lock(state: State<JournalState>) -> Result<(), String> {
    let mut cur = state.journal.lock().unwrap();
    if let Some(j) = cur.as_ref() {
        j.lock();
    }
    *cur = None;
    Ok(())
}

#[tauri::command]
fn journal_append(ev: TraceEvent, state: State<JournalState>) -> Result<Ack, String> {
    let cur = state.journal.lock().unwrap();
    let j = cur.as_ref().ok_or_else(|| "no vault open".to_string())?;
    j.append(&ev).map_err(|e| e.to_string())?;
    Ok(Ack { acked_seq: ev.seq })
}

#[tauri::command]
fn journal_load(state: State<JournalState>) -> Result<crate::journal::LoadResult, String> {
    let cur = state.journal.lock().unwrap();
    let j = cur.as_ref().ok_or_else(|| "no vault open".to_string())?;
    j.load().map_err(|e| e.to_string())
}

fn app_dir(app: &AppHandle) -> PathBuf {
    match app.path().app_data_dir() {
        Ok(dir) => {
            let _ = std::fs::create_dir_all(&dir);
            dir
        }
        Err(_) => {
            let dir = std::env::temp_dir().join("stet-dev");
            let _ = std::fs::create_dir_all(&dir);
            dir
        }
    }
}

pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let dir = app_dir(app.handle());
            app.manage(JournalState {
                app_dir: dir,
                journal: Mutex::new(None),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            vault_list,
            vault_create,
            vault_open,
            vault_lock,
            journal_append,
            journal_load
        ])
        .run(tauri::generate_context!())
        .expect("error while running stet tauri host");
}
