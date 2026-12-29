//! Incremental `.gitignore`-aware worktree code indexer & 2-pass symbol reference linker.
//!
//! Fast path: skips unchanged files by `(mtime_ns, size_bytes)` and `sha256(bytes)`, deletes
//! removed files cleanly (`ON DELETE CASCADE`), updates `symbols`, `refs`, and identifier-split
//! `code_fts`, then runs a deterministic Pass-2 linker preserving any `source_backend = 'scip'`
//! compiler-exact edges.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

use ignore::WalkBuilder;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::extract::{extract_file, sha256_hex, split_identifier_tokens, ExtractedFile, Language};
use crate::registry::{
    read_git_head, resolve_worktree_root, sqlite_bundle_size_bytes, CodeRegistry, PruneReport,
    WorktreeEntry,
};
use crate::schema::open_worktree_rw;
use crate::{now_ms, CodeError};

/// Skip gigantic generated/minified source files (> 2 MiB) so indexing stays sub-second.
const MAX_SOURCE_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CodeSyncOptions {
    /// Wipe and rebuild the worktree index from scratch.
    #[serde(default)]
    pub full: bool,
    /// Optional explicit project slug (recorded in `registry.db`).
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Run opportunistic D3 prune after syncing (default `true`).
    #[serde(default = "default_true")]
    pub opportunistic_prune: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CodeSyncReport {
    pub worktree_root: String,
    pub worktree_hash: String,
    pub db_path: String,
    pub git_head: String,
    pub total_files: usize,
    pub parsed_files: usize,
    pub unchanged_files: usize,
    pub removed_files: usize,
    pub total_symbols: usize,
    pub total_refs: usize,
    pub resolved_refs: usize,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_prune: Option<PruneReport>,
}

fn file_mtime_ns(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn collect_candidate_files(root: &Path) -> Vec<(String, PathBuf, Language)> {
    let mut out = Vec::new();
    let walker = WalkBuilder::new(root)
        .hidden(true)
        .require_git(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        .filter_entry(|entry| {
            let name = entry.file_name().to_str().unwrap_or("");
            !matches!(
                name,
                ".git"
                    | "target"
                    | "node_modules"
                    | ".venv"
                    | "venv"
                    | "__pycache__"
                    | ".mypy_cache"
                    | ".pytest_cache"
                    | "dist"
                    | "build"
                    | ".next"
                    | ".turbo"
            )
        })
        .build();

    for entry in walker.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(lang) = Language::detect(path) else {
            continue;
        };
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if rel_str.is_empty() {
            continue;
        }
        out.push((rel_str, path.to_path_buf(), lang));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Pass 2: Deterministically link unresolved `tree_sitter` `refs` to `symbols.id` with honest
/// confidence (`scoped` for same-file or imported module match; `name_match` for unique global
/// symbol). Preserves `source_backend = 'scip'` (`compiler_exact`) edges untouched.
pub(crate) fn resolve_symbol_edges_in_tx(conn: &Connection) -> Result<usize, CodeError> {
    // Load all symbols keyed by (file_path, name) and globally by bare name.
    let mut by_file_and_name: HashMap<(String, String), Vec<String>> = HashMap::new();
    let mut by_name: HashMap<String, Vec<(String, String)>> = HashMap::new();
    {
        let mut stmt =
            conn.prepare("SELECT id, file_path, name, qualified_name FROM symbols ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (id, fp, name, _qname) = row?;
            by_file_and_name
                .entry((fp.clone(), name.clone()))
                .or_default()
                .push(id.clone());
            by_name.entry(name).or_default().push((id, fp));
        }
    }

    // Load per-file import tokens so cross-file imported targets get `scoped` confidence.
    let mut imports_by_file: HashMap<String, Vec<String>> = HashMap::new();
    {
        let mut stmt =
            conn.prepare("SELECT file_path, target_name FROM refs WHERE kind = 'import'")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (fp, imp) = row?;
            imports_by_file
                .entry(fp)
                .or_default()
                .push(imp.to_ascii_lowercase());
        }
    }

    // Collect `tree_sitter` non-import refs needing resolution.
    let mut pending: Vec<(i64, String, String)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, file_path, target_name FROM refs \
             WHERE source_backend = 'tree_sitter' AND kind <> 'import'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            pending.push(row?);
        }
    }

    let mut update_stmt =
        conn.prepare("UPDATE refs SET target_symbol_id = ?1, confidence = ?2 WHERE id = ?3")?;
    let mut resolved = 0usize;
    for (ref_id, file_path, target_name) in pending {
        let mut matched: Option<(String, &'static str)> = None;

        // 1. Same-file definition -> `scoped`.
        if let Some(local_ids) = by_file_and_name.get(&(file_path.clone(), target_name.clone())) {
            if let Some(first) = local_ids.first() {
                matched = Some((first.clone(), "scoped"));
            }
        }

        // 2. Cross-file candidate matching file's import path/module -> `scoped`.
        if matched.is_none() {
            if let Some(candidates) = by_name.get(&target_name) {
                if candidates.len() == 1 {
                    let (cid, cpath) = &candidates[0];
                    let conf = if file_imports_candidate(&imports_by_file, &file_path, cpath) {
                        "scoped"
                    } else {
                        "name_match"
                    };
                    matched = Some((cid.clone(), conf));
                } else if let Some(imps) = imports_by_file.get(&file_path) {
                    let scoped_hits: Vec<&String> = candidates
                        .iter()
                        .filter(|(_, cpath)| path_matches_imports(cpath, imps))
                        .map(|(cid, _)| cid)
                        .collect();
                    if scoped_hits.len() == 1 {
                        matched = Some((scoped_hits[0].clone(), "scoped"));
                    }
                }
            }
        }

        match matched {
            Some((target_id, conf)) => {
                update_stmt.execute(params![target_id, conf, ref_id])?;
                resolved += 1;
            }
            None => {
                update_stmt.execute(params![Option::<String>::None, "name_match", ref_id])?;
            }
        }
    }

    // Count total resolved refs (including any SCIP `compiler_exact` refs).
    let total_resolved: i64 = conn.query_row(
        "SELECT count(*) FROM refs WHERE target_symbol_id IS NOT NULL",
        [],
        |r| r.get(0),
    )?;
    Ok(resolved.max(total_resolved.max(0) as usize))
}

fn file_imports_candidate(
    imports_by_file: &HashMap<String, Vec<String>>,
    file_path: &str,
    candidate_path: &str,
) -> bool {
    let Some(imps) = imports_by_file.get(file_path) else {
        return false;
    };
    path_matches_imports(candidate_path, imps)
}

fn path_matches_imports(candidate_path: &str, imports: &[String]) -> bool {
    let stem = Path::new(candidate_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if stem.is_empty() || matches!(stem.as_str(), "mod" | "index" | "__init__" | "lib" | "main") {
        // Fall back to parent folder name for `mod.rs` / `index.ts` / `__init__.py`.
        let parent = Path::new(candidate_path)
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if parent.is_empty() {
            return false;
        }
        return imports.iter().any(|imp| imp.contains(&parent));
    }
    imports.iter().any(|imp| imp.contains(&stem))
}

fn infer_project_slug(root: &Path) -> String {
    let pin = root.join(".stet-project");
    if let Ok(text) = fs::read_to_string(&pin) {
        if let Some(first) = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
        {
            return first.to_ascii_lowercase();
        }
    }
    root.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo")
        .to_ascii_lowercase()
}

/// Synchronize one worktree's disposable SQLite WAL index incrementally (or `--full`).
pub fn sync_worktree<F>(
    registry: &CodeRegistry,
    input_path: &Path,
    opts: &CodeSyncOptions,
    on_before_prune_unlink: F,
) -> Result<CodeSyncReport, CodeError>
where
    F: FnMut(&str),
{
    let started = Instant::now();
    let (root, worktree_hash) = resolve_worktree_root(input_path)?;
    let db_path = registry.worktree_db_path(&worktree_hash);

    if opts.full && db_path.exists() {
        crate::registry::unlink_sqlite_bundle(&db_path);
    }

    let mut conn = open_worktree_rw(&db_path)?;
    let candidates = collect_candidate_files(&root);

    // Load previously indexed file metadata for fast `(mtime_ns, size_bytes)` skip.
    let mut existing: HashMap<String, (i64, i64, String)> = HashMap::new();
    {
        let mut stmt =
            conn.prepare("SELECT path, mtime_ns, size_bytes, content_hash FROM files")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (p, m, sz, h) = row?;
            existing.insert(p, (m, sz, h));
        }
    }

    let live_paths: BTreeSet<String> = candidates.iter().map(|(rel, _, _)| rel.clone()).collect();
    let removed_paths: Vec<String> = existing
        .keys()
        .filter(|p| !live_paths.contains(*p))
        .cloned()
        .collect();

    // Parse only files whose `(mtime_ns, size_bytes)` and `content_hash` actually changed.
    struct ParsedUpdate {
        rel_path: String,
        mtime_ns: i64,
        size_bytes: i64,
        content_hash: String,
        lang: &'static str,
        extracted: ExtractedFile,
    }

    let mut updates: Vec<ParsedUpdate> = Vec::new();
    let mut unchanged_files = 0usize;
    let mut mtime_only_touch: Vec<(String, i64, i64)> = Vec::new();

    for (rel_path, abs_path, lang) in &candidates {
        let Ok(meta) = fs::metadata(abs_path) else {
            continue;
        };
        if meta.len() > MAX_SOURCE_FILE_BYTES {
            continue;
        }
        let mtime = file_mtime_ns(&meta);
        let size = meta.len() as i64;
        if let Some((prev_m, prev_sz, prev_hash)) = existing.get(rel_path) {
            if *prev_m == mtime && *prev_sz == size {
                unchanged_files += 1;
                continue;
            }
            let Ok(bytes) = fs::read(abs_path) else {
                continue;
            };
            let hash = sha256_hex(&bytes);
            if hash == *prev_hash {
                unchanged_files += 1;
                mtime_only_touch.push((rel_path.clone(), mtime, size));
                continue;
            }
            let source = String::from_utf8_lossy(&bytes);
            let extracted = extract_file(*lang, rel_path, &source);
            updates.push(ParsedUpdate {
                rel_path: rel_path.clone(),
                mtime_ns: mtime,
                size_bytes: size,
                content_hash: hash,
                lang: lang.as_str(),
                extracted,
            });
        } else {
            let Ok(bytes) = fs::read(abs_path) else {
                continue;
            };
            let hash = sha256_hex(&bytes);
            let source = String::from_utf8_lossy(&bytes);
            let extracted = extract_file(*lang, rel_path, &source);
            updates.push(ParsedUpdate {
                rel_path: rel_path.clone(),
                mtime_ns: mtime,
                size_bytes: size,
                content_hash: hash,
                lang: lang.as_str(),
                extracted,
            });
        }
    }

    let now = now_ms();
    let parsed_files = updates.len();
    let removed_files = removed_paths.len();
    let graph_changed = parsed_files > 0 || removed_files > 0 || opts.full;

    let tx = conn.transaction()?;
    for (p, m, sz) in mtime_only_touch {
        tx.execute(
            "UPDATE files SET mtime_ns = ?1, size_bytes = ?2 WHERE path = ?3",
            params![m, sz, p],
        )?;
    }

    if !removed_paths.is_empty() {
        let mut del_fts = tx.prepare("DELETE FROM code_fts WHERE file_path = ?1")?;
        let mut del_file = tx.prepare("DELETE FROM files WHERE path = ?1")?;
        for rp in &removed_paths {
            del_fts.execute(params![rp])?;
            del_file.execute(params![rp])?;
        }
    }

    if !updates.is_empty() {
        let mut del_fts = tx.prepare("DELETE FROM code_fts WHERE file_path = ?1")?;
        let mut del_ts_refs =
            tx.prepare("DELETE FROM refs WHERE file_path = ?1 AND source_backend = 'tree_sitter'")?;
        let mut del_ts_syms = tx.prepare(
            "DELETE FROM symbols WHERE file_path = ?1 AND source_backend = 'tree_sitter'",
        )?;
        let mut upsert_file = tx.prepare(
            "INSERT INTO files(path, mtime_ns, size_bytes, content_hash, lang, indexed_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(path) DO UPDATE SET \
               mtime_ns = excluded.mtime_ns, \
               size_bytes = excluded.size_bytes, \
               content_hash = excluded.content_hash, \
               lang = excluded.lang, \
               indexed_at = excluded.indexed_at",
        )?;
        let mut ins_sym = tx.prepare(
            "INSERT OR REPLACE INTO symbols \
               (id, file_path, name, qualified_name, kind, parent_id, start_line, end_line, \
                signature, doc_comment, body_hash, source_backend) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'tree_sitter')",
        )?;
        let mut ins_fts = tx.prepare(
            "INSERT INTO code_fts(symbol_id, file_path, name_tokens, signature, doc_comment, body_snippet) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        let mut ins_ref = tx.prepare(
            "INSERT INTO refs \
               (file_path, source_symbol_id, target_name, target_symbol_id, line, col, kind, \
                confidence, source_backend) \
             VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, 'name_match', 'tree_sitter')",
        )?;

        for upd in &updates {
            upsert_file.execute(params![
                upd.rel_path,
                upd.mtime_ns,
                upd.size_bytes,
                upd.content_hash,
                upd.lang,
                now
            ])?;
            del_fts.execute(params![upd.rel_path])?;
            del_ts_refs.execute(params![upd.rel_path])?;
            del_ts_syms.execute(params![upd.rel_path])?;

            for sym in &upd.extracted.symbols {
                ins_sym.execute(params![
                    sym.id,
                    sym.file_path,
                    sym.name,
                    sym.qualified_name,
                    sym.kind.as_str(),
                    sym.parent_id,
                    sym.start_line as i64,
                    sym.end_line as i64,
                    sym.signature,
                    sym.doc_comment,
                    sym.body_hash,
                ])?;
                let tokens =
                    split_identifier_tokens(&format!("{} {}", sym.name, sym.qualified_name));
                ins_fts.execute(params![
                    sym.id,
                    sym.file_path,
                    tokens,
                    sym.signature,
                    sym.doc_comment,
                    sym.body_snippet,
                ])?;
            }

            for r in &upd.extracted.refs {
                ins_ref.execute(params![
                    r.file_path,
                    r.source_symbol_id,
                    r.target_name,
                    r.line as i64,
                    r.col as i64,
                    r.kind.as_str(),
                ])?;
            }
        }
    }

    let resolved_refs = if graph_changed {
        resolve_symbol_edges_in_tx(&tx)?
    } else {
        tx.query_row(
            "SELECT count(*) FROM refs WHERE target_symbol_id IS NOT NULL",
            [],
            |r| r.get::<_, i64>(0),
        )?
        .max(0) as usize
    };

    let git_head = read_git_head(&root);
    let project_slug = opts
        .project_slug
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| infer_project_slug(&root));
    tx.execute(
        "INSERT INTO code_meta(key, value) VALUES ('worktree_root', ?1) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![root.to_string_lossy().as_ref()],
    )?;
    tx.execute(
        "INSERT INTO code_meta(key, value) VALUES ('git_head', ?1) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![git_head],
    )?;
    tx.execute(
        "INSERT INTO code_meta(key, value) VALUES ('project_slug', ?1) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![project_slug],
    )?;

    let total_files: usize = tx
        .query_row("SELECT count(*) FROM files", [], |r| r.get::<_, i64>(0))?
        .max(0) as usize;
    let total_symbols: usize = tx
        .query_row("SELECT count(*) FROM symbols", [], |r| r.get::<_, i64>(0))?
        .max(0) as usize;
    let total_refs: usize = tx
        .query_row("SELECT count(*) FROM refs", [], |r| r.get::<_, i64>(0))?
        .max(0) as usize;

    tx.commit()?;
    drop(conn);

    let size_bytes = sqlite_bundle_size_bytes(&db_path);
    registry.upsert_worktree(&WorktreeEntry {
        worktree_hash: worktree_hash.clone(),
        canonical_root: root.to_string_lossy().into_owned(),
        project_slug,
        git_head: git_head.clone(),
        db_path: db_path.to_string_lossy().into_owned(),
        file_count: total_files,
        symbol_count: total_symbols,
        size_bytes,
        last_synced_at: now,
        last_accessed_at: now,
    })?;

    let auto_prune = if opts.opportunistic_prune {
        registry
            .maybe_opportunistic_prune(Some(&worktree_hash), on_before_prune_unlink)
            .ok()
            .flatten()
    } else {
        None
    };

    Ok(CodeSyncReport {
        worktree_root: root.to_string_lossy().into_owned(),
        worktree_hash,
        db_path: db_path.to_string_lossy().into_owned(),
        git_head,
        total_files,
        parsed_files,
        unchanged_files,
        removed_files,
        total_symbols,
        total_refs,
        resolved_refs,
        duration_ms: started.elapsed().as_millis() as u64,
        auto_prune,
    })
}

/// Summary of indexed counts by language for `stet code status`.
pub fn worktree_language_counts(db_path: &Path) -> Result<BTreeMap<String, usize>, CodeError> {
    let conn = crate::schema::open_worktree_ro(db_path)?;
    let mut stmt = conn.prepare("SELECT lang, count(*) FROM files GROUP BY lang ORDER BY lang")?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?.max(0) as usize))
    })?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (lang, count) = row?;
        out.insert(lang, count);
    }
    Ok(out)
}
