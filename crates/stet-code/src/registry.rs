//! Central per-worktree registry (`~/.stet/code/registry.db`) and D3 automated pruning:
//! 1. Dead worktrees (canonical root no longer exists on disk) -> immediate unlink
//! 2. Dormant TTL eviction (`STET_CODE_PRUNE_TTL_DAYS`, default 30 days)
//! 3. LRU total disk cap (`STET_CODE_MAX_BYTES`, default 512 MiB)
//! 4. Orphan `.db` file sweep for unregistered files inside `~/.stet/code/`

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::extract::sha256_hex;
use crate::schema::open_registry_rw;
use crate::{now_ms, CodeError};

/// Default TTL for idle worktree code DBs before automatic eviction (30 days).
pub const DEFAULT_PRUNE_TTL_DAYS: u64 = 30;
/// Default aggregate disk budget across `~/.stet/code/*.db` before LRU eviction (512 MiB).
pub const DEFAULT_MAX_BYTES: u64 = 512 * 1024 * 1024;
/// Minimum interval between opportunistic background prunes during `code_sync` (1 hour).
pub const OPPORTUNISTIC_PRUNE_INTERVAL_MS: i64 = 3_600_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeEntry {
    pub worktree_hash: String,
    pub canonical_root: String,
    pub project_slug: String,
    pub git_head: String,
    pub db_path: String,
    pub file_count: usize,
    pub symbol_count: usize,
    pub size_bytes: u64,
    pub last_synced_at: i64,
    pub last_accessed_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneOptions {
    pub ttl_days: u64,
    pub max_bytes: u64,
    pub dry_run: bool,
    pub force_all: bool,
}

impl Default for PruneOptions {
    fn default() -> Self {
        let ttl_days = env::var("STET_CODE_PRUNE_TTL_DAYS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_PRUNE_TTL_DAYS);
        let max_bytes = env::var("STET_CODE_MAX_BYTES")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_MAX_BYTES);
        Self {
            ttl_days,
            max_bytes,
            dry_run: false,
            force_all: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrunedWorktreeItem {
    pub worktree_hash: String,
    pub canonical_root: String,
    pub db_path: String,
    pub reason: String,
    pub reclaimed_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneReport {
    pub dry_run: bool,
    pub evicted: Vec<PrunedWorktreeItem>,
    pub orphan_files_removed: Vec<String>,
    pub total_reclaimed_bytes: u64,
    pub remaining_worktrees: usize,
    pub remaining_bytes: u64,
}

/// Resolve the default Plane 3 code cache root directory (`~/.stet/code`).
pub fn resolve_default_code_dir() -> PathBuf {
    if let Ok(explicit) = env::var("STET_CODE_DIR") {
        if !explicit.trim().is_empty() {
            return PathBuf::from(explicit.trim());
        }
    }
    if let Ok(stet_home) = env::var("STET_HOME") {
        if !stet_home.trim().is_empty() {
            return PathBuf::from(stet_home.trim()).join("code");
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".stet").join("code")
}

/// Resolve the default `code.sock` IPC path.
pub fn resolve_default_code_socket_path() -> PathBuf {
    if let Ok(explicit) = env::var("STET_CODE_IPC_SOCKET") {
        if !explicit.trim().is_empty() {
            return PathBuf::from(explicit.trim());
        }
    }
    resolve_default_code_dir().join("code.sock")
}

/// Canonicalize a repo/worktree directory (walking upward to the nearest `.git` or `.stet-project`
/// root if `input` is a subdirectory) and return `(canonical_root, worktree_hash)`.
pub fn resolve_worktree_root(input: &Path) -> Result<(PathBuf, String), CodeError> {
    let canonical_start = fs::canonicalize(input).map_err(|e| {
        CodeError::InvalidInput(format!("cannot resolve path `{}`: {e}", input.display()))
    })?;
    let start_dir = if canonical_start.is_file() {
        canonical_start
            .parent()
            .ok_or_else(|| CodeError::InvalidInput("file has no parent directory".into()))?
            .to_path_buf()
    } else {
        canonical_start
    };

    let mut cur: &Path = &start_dir;
    let mut found_root: Option<PathBuf> = None;
    loop {
        if cur.join(".git").exists() || cur.join(".stet-project").is_file() {
            found_root = Some(cur.to_path_buf());
            break;
        }
        match cur.parent() {
            Some(p) if p != cur => cur = p,
            _ => break,
        }
    }
    let root = found_root.unwrap_or(start_dir);
    let root_str = root.to_string_lossy();
    let hash = sha256_hex(root_str.as_bytes());
    Ok((root, hash))
}

/// Best-effort read of git HEAD hash or ref without spawning a subprocess.
pub fn read_git_head(worktree_root: &Path) -> String {
    let git_path = worktree_root.join(".git");
    let git_dir = if git_path.is_dir() {
        git_path
    } else if git_path.is_file() {
        let Ok(raw) = fs::read_to_string(&git_path) else {
            return String::new();
        };
        let Some(gd) = raw.trim().strip_prefix("gitdir:") else {
            return String::new();
        };
        let p = PathBuf::from(gd.trim());
        if p.is_absolute() {
            p
        } else {
            worktree_root.join(p)
        }
    } else {
        return String::new();
    };

    let Ok(head) = fs::read_to_string(git_dir.join("HEAD")) else {
        return String::new();
    };
    let trimmed = head.trim();
    if let Some(ref_path) = trimmed.strip_prefix("ref:") {
        let ref_rel = ref_path.trim();
        let direct = git_dir.join(ref_rel);
        if let Ok(sha) = fs::read_to_string(&direct) {
            return sha.trim().to_owned();
        }
        if let Ok(common_rel) = fs::read_to_string(git_dir.join("commondir")) {
            let common_ref = git_dir.join(common_rel.trim()).join(ref_rel);
            if let Ok(sha) = fs::read_to_string(&common_ref) {
                return sha.trim().to_owned();
            }
        }
        return ref_rel.to_owned();
    }
    trimmed.to_owned()
}

/// Measure disk size of a SQLite DB plus its `-wal` and `-shm` sidecar files.
pub fn sqlite_bundle_size_bytes(db_path: &Path) -> u64 {
    let mut total = 0u64;
    for suffix in ["", "-wal", "-shm"] {
        let p = if suffix.is_empty() {
            db_path.to_path_buf()
        } else {
            PathBuf::from(format!("{}{suffix}", db_path.display()))
        };
        if let Ok(meta) = fs::metadata(&p) {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// Unlink a SQLite DB and its `-wal`/`-shm` sidecars cleanly.
pub fn unlink_sqlite_bundle(db_path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let p = if suffix.is_empty() {
            db_path.to_path_buf()
        } else {
            PathBuf::from(format!("{}{suffix}", db_path.display()))
        };
        let _ = fs::remove_file(&p);
    }
}

/// Central manager for `~/.stet/code/registry.db` and per-worktree DB paths.
#[derive(Clone, Debug)]
pub struct CodeRegistry {
    pub code_dir: PathBuf,
    pub registry_db_path: PathBuf,
}

impl CodeRegistry {
    pub fn new(code_dir: PathBuf) -> Self {
        let registry_db_path = code_dir.join("registry.db");
        Self {
            code_dir,
            registry_db_path,
        }
    }

    pub fn default_location() -> Self {
        Self::new(resolve_default_code_dir())
    }

    pub fn worktree_db_path(&self, worktree_hash: &str) -> PathBuf {
        self.code_dir.join(format!("{worktree_hash}.db"))
    }

    pub fn upsert_worktree(&self, entry: &WorktreeEntry) -> Result<(), CodeError> {
        let conn = open_registry_rw(&self.registry_db_path)?;
        conn.execute(
            "INSERT INTO worktrees \
               (worktree_hash, canonical_root, project_slug, git_head, db_path, \
                file_count, symbol_count, size_bytes, last_synced_at, last_accessed_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
             ON CONFLICT(worktree_hash) DO UPDATE SET \
               canonical_root = excluded.canonical_root, \
               project_slug = excluded.project_slug, \
               git_head = excluded.git_head, \
               db_path = excluded.db_path, \
               file_count = excluded.file_count, \
               symbol_count = excluded.symbol_count, \
               size_bytes = excluded.size_bytes, \
               last_synced_at = excluded.last_synced_at, \
               last_accessed_at = excluded.last_accessed_at",
            params![
                entry.worktree_hash,
                entry.canonical_root,
                entry.project_slug,
                entry.git_head,
                entry.db_path,
                entry.file_count as i64,
                entry.symbol_count as i64,
                entry.size_bytes as i64,
                entry.last_synced_at,
                entry.last_accessed_at,
            ],
        )?;
        Ok(())
    }

    pub fn touch_access(&self, worktree_hash: &str, accessed_at: i64) -> Result<(), CodeError> {
        if !self.registry_db_path.exists() {
            return Ok(());
        }
        let conn = open_registry_rw(&self.registry_db_path)?;
        conn.execute(
            "UPDATE worktrees SET last_accessed_at = ?1 WHERE worktree_hash = ?2",
            params![accessed_at, worktree_hash],
        )?;
        Ok(())
    }

    pub fn get_worktree(&self, worktree_hash: &str) -> Result<Option<WorktreeEntry>, CodeError> {
        if !self.registry_db_path.exists() {
            return Ok(None);
        }
        let conn = open_registry_rw(&self.registry_db_path)?;
        let row = conn
            .query_row(
                "SELECT worktree_hash, canonical_root, project_slug, git_head, db_path, \
                        file_count, symbol_count, size_bytes, last_synced_at, last_accessed_at \
                 FROM worktrees WHERE worktree_hash = ?1",
                params![worktree_hash],
                |r| {
                    Ok(WorktreeEntry {
                        worktree_hash: r.get(0)?,
                        canonical_root: r.get(1)?,
                        project_slug: r.get(2)?,
                        git_head: r.get(3)?,
                        db_path: r.get(4)?,
                        file_count: r.get::<_, i64>(5)?.max(0) as usize,
                        symbol_count: r.get::<_, i64>(6)?.max(0) as usize,
                        size_bytes: r.get::<_, i64>(7)?.max(0) as u64,
                        last_synced_at: r.get(8)?,
                        last_accessed_at: r.get(9)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_worktrees(&self) -> Result<Vec<WorktreeEntry>, CodeError> {
        if !self.registry_db_path.exists() {
            return Ok(Vec::new());
        }
        let conn = open_registry_rw(&self.registry_db_path)?;
        let mut stmt = conn.prepare(
            "SELECT worktree_hash, canonical_root, project_slug, git_head, db_path, \
                    file_count, symbol_count, size_bytes, last_synced_at, last_accessed_at \
             FROM worktrees ORDER BY last_accessed_at DESC, canonical_root ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(WorktreeEntry {
                worktree_hash: r.get(0)?,
                canonical_root: r.get(1)?,
                project_slug: r.get(2)?,
                git_head: r.get(3)?,
                db_path: r.get(4)?,
                file_count: r.get::<_, i64>(5)?.max(0) as usize,
                symbol_count: r.get::<_, i64>(6)?.max(0) as usize,
                size_bytes: r.get::<_, i64>(7)?.max(0) as u64,
                last_synced_at: r.get(8)?,
                last_accessed_at: r.get(9)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Run opportunistic prune at most once per [`OPPORTUNISTIC_PRUNE_INTERVAL_MS`] (1 hour),
    /// protecting `active_hash` from eviction during its own sync.
    pub fn maybe_opportunistic_prune<F>(
        &self,
        active_hash: Option<&str>,
        on_before_unlink: F,
    ) -> Result<Option<PruneReport>, CodeError>
    where
        F: FnMut(&str),
    {
        if !self.registry_db_path.exists() {
            return Ok(None);
        }
        let now = now_ms();
        let conn = open_registry_rw(&self.registry_db_path)?;
        let last_prune: i64 = conn
            .query_row(
                "SELECT value FROM registry_meta WHERE key = 'last_prune_at'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        if now.saturating_sub(last_prune) < OPPORTUNISTIC_PRUNE_INTERVAL_MS {
            return Ok(None);
        }
        drop(conn);
        let report = self.prune_at(now, &PruneOptions::default(), active_hash, on_before_unlink)?;
        Ok(Some(report))
    }

    /// Run D3 pruning immediately using `now_ms()`.
    pub fn prune<F>(
        &self,
        opts: &PruneOptions,
        active_hash: Option<&str>,
        on_before_unlink: F,
    ) -> Result<PruneReport, CodeError>
    where
        F: FnMut(&str),
    {
        self.prune_at(now_ms(), opts, active_hash, on_before_unlink)
    }

    /// Deterministic clock-injectable pruning pass (used by tests and production).
    pub fn prune_at<F>(
        &self,
        now: i64,
        opts: &PruneOptions,
        active_hash: Option<&str>,
        mut on_before_unlink: F,
    ) -> Result<PruneReport, CodeError>
    where
        F: FnMut(&str),
    {
        fs::create_dir_all(&self.code_dir)?;
        let conn = open_registry_rw(&self.registry_db_path)?;
        let mut entries = self.list_worktrees()?;
        let ttl_ms: i64 = (opts.ttl_days as i64).saturating_mul(86_400_000);

        let mut evicted: Vec<PrunedWorktreeItem> = Vec::new();
        let mut evicted_hashes: BTreeSet<String> = BTreeSet::new();

        // Refresh live disk sizes.
        for e in &mut entries {
            e.size_bytes = sqlite_bundle_size_bytes(Path::new(&e.db_path));
        }

        // 1. Force-all, dead worktrees, and TTL-expired worktrees.
        for e in &entries {
            if active_hash == Some(e.worktree_hash.as_str()) && !opts.force_all {
                continue;
            }
            let reason = if opts.force_all {
                Some("force_all")
            } else if !Path::new(&e.canonical_root).exists() {
                Some("dead_worktree")
            } else if opts.ttl_days > 0
                && e.last_accessed_at > 0
                && now.saturating_sub(e.last_accessed_at) > ttl_ms
            {
                Some("ttl_expired")
            } else {
                None
            };
            if let Some(reason) = reason {
                evicted_hashes.insert(e.worktree_hash.clone());
                evicted.push(PrunedWorktreeItem {
                    worktree_hash: e.worktree_hash.clone(),
                    canonical_root: e.canonical_root.clone(),
                    db_path: e.db_path.clone(),
                    reason: reason.to_owned(),
                    reclaimed_bytes: e.size_bytes,
                });
            }
        }

        // 2. LRU eviction when aggregate disk size exceeds `opts.max_bytes`.
        let mut survivors: Vec<&WorktreeEntry> = entries
            .iter()
            .filter(|e| !evicted_hashes.contains(&e.worktree_hash))
            .collect();
        let mut total_bytes: u64 = survivors.iter().map(|e| e.size_bytes).sum();
        if opts.max_bytes > 0 && total_bytes > opts.max_bytes {
            // Sort oldest-accessed first.
            survivors.sort_by(|a, b| {
                a.last_accessed_at
                    .cmp(&b.last_accessed_at)
                    .then_with(|| a.worktree_hash.cmp(&b.worktree_hash))
            });
            for e in survivors {
                if total_bytes <= opts.max_bytes {
                    break;
                }
                if active_hash == Some(e.worktree_hash.as_str()) {
                    continue;
                }
                total_bytes = total_bytes.saturating_sub(e.size_bytes);
                evicted_hashes.insert(e.worktree_hash.clone());
                evicted.push(PrunedWorktreeItem {
                    worktree_hash: e.worktree_hash.clone(),
                    canonical_root: e.canonical_root.clone(),
                    db_path: e.db_path.clone(),
                    reason: "lru_disk_cap".to_owned(),
                    reclaimed_bytes: e.size_bytes,
                });
            }
        }

        // Execute deletions for evicted worktrees.
        let mut total_reclaimed: u64 = 0;
        for item in &evicted {
            total_reclaimed = total_reclaimed.saturating_add(item.reclaimed_bytes);
            if !opts.dry_run {
                on_before_unlink(&item.worktree_hash);
                unlink_sqlite_bundle(Path::new(&item.db_path));
                conn.execute(
                    "DELETE FROM worktrees WHERE worktree_hash = ?1",
                    params![item.worktree_hash],
                )?;
            }
        }

        // 3. Sweep unregistered orphan `.db` files in `code_dir`.
        let registered_db_names: BTreeSet<String> = entries
            .iter()
            .filter(|e| !evicted_hashes.contains(&e.worktree_hash))
            .filter_map(|e| {
                Path::new(&e.db_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_owned)
            })
            .collect();
        let mut orphan_files_removed = Vec::new();
        if let Ok(dir_entries) = fs::read_dir(&self.code_dir) {
            for entry in dir_entries.flatten() {
                let p = entry.path();
                let Some(fname) = p.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if fname == "registry.db"
                    || fname == "registry.db-wal"
                    || fname == "registry.db-shm"
                    || !fname.ends_with(".db")
                {
                    continue;
                }
                if !registered_db_names.contains(fname) {
                    let sz = sqlite_bundle_size_bytes(&p);
                    total_reclaimed = total_reclaimed.saturating_add(sz);
                    orphan_files_removed.push(p.display().to_string());
                    if !opts.dry_run {
                        unlink_sqlite_bundle(&p);
                    }
                }
            }
        }

        if !opts.dry_run {
            conn.execute(
                "INSERT INTO registry_meta(key, value) VALUES ('last_prune_at', ?1) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![now.to_string()],
            )?;
        }

        let remaining: Vec<&WorktreeEntry> = entries
            .iter()
            .filter(|e| !evicted_hashes.contains(&e.worktree_hash))
            .collect();
        let remaining_bytes: u64 = remaining.iter().map(|e| e.size_bytes).sum();

        Ok(PruneReport {
            dry_run: opts.dry_run,
            evicted,
            orphan_files_removed,
            total_reclaimed_bytes: total_reclaimed,
            remaining_worktrees: remaining.len(),
            remaining_bytes,
        })
    }
}
