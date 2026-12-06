//! Vault catalog: named local vaults, no tauri dependency. The catalog
//! is plaintext by design so the picker can list vaults without
//! unlocking anything; the journals stay encrypted.

use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const LEGACY_ID: &str = "legacy";
pub const LEGACY_NAME: &str = "Journal";
const NAME_MAX: usize = 80;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VaultEntry {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Catalog {
    pub vaults: Vec<VaultEntry>,
}

pub fn catalog_path(dir: &Path) -> PathBuf {
    dir.join("vaults.json")
}

/// Journal file for a vault id. Legacy lives at the top level; new
/// vaults live under `<dir>/vaults/<id>/journal.jsonl`.
pub fn vault_journal_path(dir: &Path, id: &str) -> PathBuf {
    if id == LEGACY_ID {
        dir.join("journal.jsonl")
    } else {
        dir.join("vaults").join(id).join("journal.jsonl")
    }
}

pub fn load_catalog(dir: &Path) -> io::Result<Catalog> {
    let p = catalog_path(dir);
    if !p.exists() {
        return Ok(Catalog::default());
    }
    let text = fs::read_to_string(&p)?;
    let cat: Catalog = serde_json::from_str(&text).map_err(|e| {
        io::Error::new(io::ErrorKind::InvalidData, format!("bad vaults.json: {e}"))
    })?;
    Ok(cat)
}

pub fn save_catalog(dir: &Path, cat: &Catalog) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let p = catalog_path(dir);
    let text = serde_json::to_string(cat)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut tmp = p.clone();
    tmp.set_extension("json.tmp");
    fs::write(&tmp, text.as_bytes())?;
    fs::rename(&tmp, &p)?;
    Ok(())
}

/// List all vaults. An existing top-level `journal.jsonl` that is not
/// yet in the catalog is persisted as `{ id: "legacy", name: "Journal" }`
/// on first list.
pub fn list_vaults(dir: &Path) -> io::Result<Vec<VaultEntry>> {
    let mut cat = load_catalog(dir)?;
    let mut changed = false;
    if dir.join("journal.jsonl").exists() && !cat.vaults.iter().any(|v| v.id == LEGACY_ID) {
        cat.vaults.push(VaultEntry {
            id: LEGACY_ID.to_string(),
            name: LEGACY_NAME.to_string(),
        });
        changed = true;
    }
    if changed {
        save_catalog(dir, &cat)?;
    }
    Ok(cat.vaults)
}

/// Validate a vault name: trimmed, non-empty, at most 80 chars,
/// unique case-insensitively against the existing catalog.
pub fn validate_name(name: &str, existing: &[VaultEntry]) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Name must not be empty.".to_string());
    }
    if trimmed.chars().count() > NAME_MAX {
        return Err(format!("Name must be at most {NAME_MAX} characters."));
    }
    let lower = trimmed.to_lowercase();
    if existing.iter().any(|v| v.name.to_lowercase() == lower) {
        return Err(format!("A vault named “{trimmed}” already exists."));
    }
    Ok(trimmed.to_string())
}

/// 16 lowercase hex chars from OsRng, never colliding with the
/// reserved `legacy` id or existing ids.
pub fn new_id(existing: &[VaultEntry]) -> String {
    loop {
        let mut b = [0u8; 8];
        rand::rngs::OsRng.fill_bytes(&mut b);
        let id: String = b.iter().map(|x| format!("{x:02x}")).collect();
        if id != LEGACY_ID && !existing.iter().any(|v| v.id == id) {
            return id;
        }
    }
}

/// Create a new catalog entry and its on-disk directory. The journal
/// file itself is created later by `Journal::init`.
pub fn create_entry(dir: &Path, name: &str) -> Result<VaultEntry, String> {
    let existing = list_vaults(dir).map_err(|e| e.to_string())?;
    let name = validate_name(name, &existing)?;
    let id = new_id(&existing);
    let entry = VaultEntry { id, name };
    let jdir = vault_journal_path(dir, &entry.id)
        .parent()
        .map(|p| p.to_path_buf())
        .ok_or_else(|| "bad vault path".to_string())?;
    fs::create_dir_all(&jdir).map_err(|e| e.to_string())?;
    let mut cat = Catalog { vaults: existing };
    cat.vaults.push(entry.clone());
    save_catalog(dir, &cat).map_err(|e| e.to_string())?;
    Ok(entry)
}

/// Drop a catalog entry and its directory. Used to roll back a create
/// whose Journal::init failed, so a name is never burned without a vault.
pub fn remove_entry(dir: &Path, id: &str) -> Result<(), String> {
    if id == LEGACY_ID {
        return Err("cannot remove the legacy journal this way".to_string());
    }
    let mut cat = load_catalog(dir).map_err(|e| e.to_string())?;
    let before = cat.vaults.len();
    cat.vaults.retain(|v| v.id != id);
    if cat.vaults.len() == before {
        return Err("unknown vault".to_string());
    }
    save_catalog(dir, &cat).map_err(|e| e.to_string())?;
    let jdir = vault_journal_path(dir, id)
        .parent()
        .map(|p| p.to_path_buf())
        .ok_or_else(|| "bad vault path".to_string())?;
    let _ = fs::remove_dir_all(&jdir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_named_vaults_list_and_have_distinct_files() {
        let dir = tempfile::tempdir().unwrap();
        let a = create_entry(dir.path(), "Essays").unwrap();
        let b = create_entry(dir.path(), "Novel").unwrap();
        let list = list_vaults(dir.path()).unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.iter().any(|v| v.id == a.id && v.name == "Essays"));
        assert!(list.iter().any(|v| v.id == b.id && v.name == "Novel"));
        let pa = vault_journal_path(dir.path(), &a.id);
        let pb = vault_journal_path(dir.path(), &b.id);
        assert_ne!(pa, pb);
        assert!(pa.parent().unwrap().exists());
        assert!(pb.parent().unwrap().exists());
    }

    #[test]
    fn duplicate_name_case_insensitive_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        create_entry(dir.path(), "Essays").unwrap();
        let err = create_entry(dir.path(), "essays").unwrap_err();
        assert!(err.contains("already exists"), "err was: {err}");
        assert_eq!(list_vaults(dir.path()).unwrap().len(), 1);
    }

    #[test]
    fn empty_name_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(create_entry(dir.path(), "").is_err());
        assert!(create_entry(dir.path(), "   ").is_err());
        assert!(list_vaults(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn legacy_journal_appears_as_journal_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("journal.jsonl"), "STET1 x\n").unwrap();
        let list = list_vaults(dir.path()).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, LEGACY_ID);
        assert_eq!(list[0].name, "Journal");
        assert_eq!(vault_journal_path(dir.path(), LEGACY_ID), dir.path().join("journal.jsonl"));
        // Persisted: a second load sees it even if the scan were gone.
        let cat = load_catalog(dir.path()).unwrap();
        assert!(cat.vaults.iter().any(|v| v.id == LEGACY_ID));
        // The legacy name is taken.
        let err = create_entry(dir.path(), "journal").unwrap_err();
        assert!(err.contains("already exists"));
    }

    #[test]
    fn long_name_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let long = "x".repeat(81);
        assert!(create_entry(dir.path(), &long).is_err());
    }

    #[test]
    fn create_then_catalog_open_path_exists() {
        let dir = tempfile::tempdir().unwrap();
        let entry = create_entry(dir.path(), "Diary").unwrap();
        let list = list_vaults(dir.path()).unwrap();
        let found = list.iter().find(|v| v.id == entry.id).unwrap();
        assert_eq!(found.name, "Diary");
        assert!(vault_journal_path(dir.path(), &entry.id).starts_with(dir.path().join("vaults")));
    }

    #[test]
    fn remove_entry_rolls_back_name_and_dir() {
        let dir = tempfile::tempdir().unwrap();
        let a = create_entry(dir.path(), "Essays").unwrap();
        remove_entry(dir.path(), &a.id).unwrap();
        assert!(list_vaults(dir.path()).unwrap().is_empty());
        assert!(!vault_journal_path(dir.path(), &a.id).parent().unwrap().exists());
        // Name is free again.
        let b = create_entry(dir.path(), "Essays").unwrap();
        assert_ne!(a.id, b.id);
    }
}
