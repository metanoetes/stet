//! Standalone Unix-socket IPC daemon (`code.sock`) for Plane 3 (`stet-code`).
//!
//! Completely independent of `vault.sock` / `stet-vaultd`:
//! - Never touches SQLCipher or `vault.key`.
//! - Runs D3 automated pruning opportunistically on startup and during `code_sync`.
//! - Serializes writes per worktree via per-worktree `Mutex<()>` while allowing concurrent
//!   read-only WAL queries (`code_search`, `code_symbol`) across multiple agents.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::embed::{backfill_code_embeddings, embed_query, CodeEmbedConfig};
use crate::query::{
    code_blast, code_callees, code_callers, code_def, code_refs, code_search, CodeSearchRequest,
    SymbolViewMode,
};
use crate::registry::{
    resolve_default_code_dir, resolve_default_code_socket_path, resolve_worktree_root,
    CodeRegistry, PruneOptions,
};
use crate::scip::import_scip_file;
use crate::sync::{sync_worktree, worktree_language_counts, CodeSyncOptions};
use crate::{now_ms, CodeError};

/// Shared coordinator inside `stet code daemon`.
pub struct CodeDaemonState {
    pub registry: CodeRegistry,
    write_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    embed_config: Mutex<Option<CodeEmbedConfig>>,
}

impl CodeDaemonState {
    pub fn new(registry: CodeRegistry, embed_config: Option<CodeEmbedConfig>) -> Self {
        Self {
            registry,
            write_locks: Mutex::new(HashMap::new()),
            embed_config: Mutex::new(embed_config),
        }
    }

    fn worktree_write_lock(&self, worktree_hash: &str) -> Arc<Mutex<()>> {
        let mut map = self.write_locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(worktree_hash.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    fn resolve_and_ensure_synced(
        &self,
        path: &Path,
    ) -> Result<(PathBuf, String, PathBuf), CodeError> {
        let (root, hash) = resolve_worktree_root(path)?;
        let db_path = self.registry.worktree_db_path(&hash);
        if !db_path.exists() {
            let lock = self.worktree_write_lock(&hash);
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if !db_path.exists() {
                let _ = sync_worktree(
                    &self.registry,
                    &root,
                    &CodeSyncOptions::default(),
                    |_evicted| {},
                )?;
            }
        } else {
            let _ = self.registry.touch_access(&hash, now_ms());
        }
        Ok((root, hash, db_path))
    }

    pub fn dispatch(&self, method: &str, params: Value) -> Result<Value, (&'static str, String)> {
        match method {
            "ping" => Ok(json!({"ok": true, "plane": "code"})),
            "health" => {
                let worktrees = self.registry.list_worktrees().map_err(map_err)?;
                let has_embed = self
                    .embed_config
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some();
                Ok(json!({
                    "ok": true,
                    "plane": "code",
                    "code_dir": self.registry.code_dir.display().to_string(),
                    "indexed_worktrees": worktrees.len(),
                    "code_embed_configured": has_embed,
                }))
            }
            "code_sync" => {
                #[derive(Deserialize)]
                struct Params {
                    #[serde(default)]
                    path: Option<String>,
                    #[serde(default)]
                    full: bool,
                    #[serde(default)]
                    project_slug: Option<String>,
                    #[serde(default)]
                    embed: bool,
                }
                let p: Params = parse_json(params)?;
                let target = resolve_input_path(p.path.as_deref())?;
                let (root, hash) = resolve_worktree_root(&target).map_err(map_err)?;
                let lock = self.worktree_write_lock(&hash);
                let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let report = sync_worktree(
                    &self.registry,
                    &root,
                    &CodeSyncOptions {
                        full: p.full,
                        project_slug: p.project_slug,
                        opportunistic_prune: true,
                    },
                    |_evicted| {},
                )
                .map_err(map_err)?;
                let mut val =
                    serde_json::to_value(&report).map_err(|e| ("internal", e.to_string()))?;
                if p.embed {
                    let maybe_cfg = self
                        .embed_config
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Some(cfg) = maybe_cfg {
                        let embed_report =
                            backfill_code_embeddings(Path::new(&report.db_path), &cfg, None)
                                .map_err(map_err)?;
                        if let Value::Object(ref mut map) = val {
                            map.insert(
                                "embed".into(),
                                serde_json::to_value(&embed_report)
                                    .map_err(|e| ("internal", e.to_string()))?,
                            );
                        }
                    }
                }
                Ok(val)
            }
            "code_status" => {
                #[derive(Deserialize, Default)]
                struct Params {
                    #[serde(default)]
                    path: Option<String>,
                }
                let p: Params = if params.is_null() {
                    Params::default()
                } else {
                    parse_json(params)?
                };
                if let Some(raw_path) = p.path.as_deref() {
                    let target = resolve_input_path(Some(raw_path))?;
                    let (root, hash) = resolve_worktree_root(&target).map_err(map_err)?;
                    let entry = self.registry.get_worktree(&hash).map_err(map_err)?;
                    let langs = entry
                        .as_ref()
                        .filter(|e| Path::new(&e.db_path).exists())
                        .and_then(|e| worktree_language_counts(Path::new(&e.db_path)).ok())
                        .unwrap_or_default();
                    Ok(json!({
                        "worktree_root": root.display().to_string(),
                        "worktree_hash": hash,
                        "indexed": entry.is_some(),
                        "entry": entry,
                        "languages": langs,
                    }))
                } else {
                    let worktrees = self.registry.list_worktrees().map_err(map_err)?;
                    Ok(json!({
                        "code_dir": self.registry.code_dir.display().to_string(),
                        "worktrees": worktrees,
                    }))
                }
            }
            "code_prune" => {
                #[derive(Deserialize, Default)]
                struct Params {
                    #[serde(default)]
                    dry_run: bool,
                    #[serde(default)]
                    all: bool,
                    #[serde(default)]
                    ttl_days: Option<u64>,
                    #[serde(default)]
                    max_bytes: Option<u64>,
                }
                let p: Params = if params.is_null() {
                    Params::default()
                } else {
                    parse_json(params)?
                };
                let mut opts = PruneOptions {
                    dry_run: p.dry_run,
                    force_all: p.all,
                    ..PruneOptions::default()
                };
                if let Some(t) = p.ttl_days {
                    opts.ttl_days = t;
                }
                if let Some(m) = p.max_bytes {
                    opts.max_bytes = m;
                }
                let report = self
                    .registry
                    .prune(&opts, None, |_evicted| {})
                    .map_err(map_err)?;
                serde_json::to_value(report).map_err(|e| ("internal", e.to_string()))
            }
            "code_search" => {
                #[derive(Deserialize)]
                struct Params {
                    query: String,
                    #[serde(default)]
                    path: Option<String>,
                    #[serde(default)]
                    lang: Option<String>,
                    #[serde(default)]
                    kind: Option<String>,
                    #[serde(default)]
                    path_prefix: Option<String>,
                    #[serde(default)]
                    limit: Option<usize>,
                }
                let p: Params = parse_json(params)?;
                let target = resolve_input_path(p.path.as_deref())?;
                let (root, _hash, db_path) =
                    self.resolve_and_ensure_synced(&target).map_err(map_err)?;
                let qvec = {
                    let maybe_cfg = self
                        .embed_config
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    maybe_cfg.and_then(|cfg| embed_query(&cfg, &p.query))
                };
                let res = code_search(
                    &db_path,
                    &CodeSearchRequest {
                        query: p.query,
                        lang: p.lang,
                        kind: p.kind,
                        path_prefix: p.path_prefix,
                        limit: p.limit,
                        query_embedding: qvec,
                    },
                )
                .map_err(map_err)?;
                let mut val = serde_json::to_value(res).map_err(|e| ("internal", e.to_string()))?;
                if let Value::Object(ref mut map) = val {
                    map.insert(
                        "worktree_root".into(),
                        Value::String(root.display().to_string()),
                    );
                }
                Ok(val)
            }
            "code_symbol" => {
                #[derive(Deserialize)]
                struct Params {
                    symbol: String,
                    #[serde(default)]
                    view: Option<String>,
                    #[serde(default)]
                    path: Option<String>,
                    #[serde(default)]
                    path_hint: Option<String>,
                    #[serde(default)]
                    ref_kind: Option<String>,
                    #[serde(default)]
                    depth: Option<usize>,
                    #[serde(default)]
                    limit: Option<usize>,
                }
                let p: Params = parse_json(params)?;
                let mode = match p.view.as_deref() {
                    None => SymbolViewMode::Def,
                    Some(raw) => SymbolViewMode::parse(raw).ok_or_else(|| {
                        (
                            "invalid_params",
                            format!("unknown view `{raw}` (expected def|refs|callers|callees|blast|summary)"),
                        )
                    })?,
                };
                let target = resolve_input_path(p.path.as_deref())?;
                let (root, _hash, db_path) =
                    self.resolve_and_ensure_synced(&target).map_err(map_err)?;
                let depth = p.depth.unwrap_or(2);
                let limit = p.limit.unwrap_or(30);
                let payload = match mode {
                    SymbolViewMode::Def => {
                        let defs = code_def(&db_path, &p.symbol, p.path_hint.as_deref(), limit)
                            .map_err(map_err)?;
                        json!({
                            "worktree_root": root.display().to_string(),
                            "symbol": p.symbol,
                            "view": "def",
                            "definitions": defs,
                        })
                    }
                    SymbolViewMode::Refs => {
                        let refs = code_refs(&db_path, &p.symbol, p.ref_kind.as_deref(), limit)
                            .map_err(map_err)?;
                        json!({
                            "worktree_root": root.display().to_string(),
                            "symbol": p.symbol,
                            "view": "refs",
                            "references": refs,
                        })
                    }
                    SymbolViewMode::Callers => {
                        let callers =
                            code_callers(&db_path, &p.symbol, p.path_hint.as_deref(), depth, limit)
                                .map_err(map_err)?;
                        json!({
                            "worktree_root": root.display().to_string(),
                            "symbol": p.symbol,
                            "view": "callers",
                            "callers": callers,
                        })
                    }
                    SymbolViewMode::Callees => {
                        let callees =
                            code_callees(&db_path, &p.symbol, p.path_hint.as_deref(), depth, limit)
                                .map_err(map_err)?;
                        json!({
                            "worktree_root": root.display().to_string(),
                            "symbol": p.symbol,
                            "view": "callees",
                            "callees": callees,
                        })
                    }
                    SymbolViewMode::Blast => {
                        let blast =
                            code_blast(&db_path, &p.symbol, p.path_hint.as_deref(), depth, limit)
                                .map_err(map_err)?;
                        json!({
                            "worktree_root": root.display().to_string(),
                            "view": "blast",
                            "blast": blast,
                        })
                    }
                    SymbolViewMode::Summary => {
                        let defs = code_def(&db_path, &p.symbol, p.path_hint.as_deref(), 5)
                            .map_err(map_err)?;
                        let callers =
                            code_callers(&db_path, &p.symbol, p.path_hint.as_deref(), 1, 15)
                                .map_err(map_err)?;
                        let callees =
                            code_callees(&db_path, &p.symbol, p.path_hint.as_deref(), 1, 15)
                                .map_err(map_err)?;
                        json!({
                            "worktree_root": root.display().to_string(),
                            "symbol": p.symbol,
                            "view": "summary",
                            "definitions": defs,
                            "callers": callers,
                            "callees": callees,
                        })
                    }
                };
                Ok(payload)
            }
            "code_import_scip" => {
                #[derive(Deserialize)]
                struct Params {
                    scip_file: String,
                    #[serde(default)]
                    path: Option<String>,
                }
                let p: Params = parse_json(params)?;
                let target = resolve_input_path(p.path.as_deref())?;
                let (root, hash) = resolve_worktree_root(&target).map_err(map_err)?;
                let lock = self.worktree_write_lock(&hash);
                let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let report = import_scip_file(&self.registry, &root, Path::new(&p.scip_file))
                    .map_err(map_err)?;
                serde_json::to_value(report).map_err(|e| ("internal", e.to_string()))
            }
            "configure_code_embed" => {
                let cfg: Option<CodeEmbedConfig> = if params.is_null() {
                    None
                } else {
                    Some(parse_json(params)?)
                };
                *self.embed_config.lock().unwrap_or_else(|e| e.into_inner()) = cfg;
                Ok(json!({"ok": true}))
            }
            other => Err(("unknown_method", format!("unknown code method `{other}`"))),
        }
    }
}

fn parse_json<T: serde::de::DeserializeOwned>(val: Value) -> Result<T, (&'static str, String)> {
    serde_json::from_value(val).map_err(|e| ("invalid_params", e.to_string()))
}

fn map_err(err: CodeError) -> (&'static str, String) {
    match err {
        CodeError::InvalidInput(msg) => ("invalid_params", msg),
        CodeError::Embed(msg) => ("embed_error", msg),
        CodeError::Scip(msg) => ("scip_error", msg),
        other => ("internal", other.to_string()),
    }
}

fn resolve_input_path(explicit: Option<&str>) -> Result<PathBuf, (&'static str, String)> {
    match explicit.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => Ok(PathBuf::from(p)),
        None => {
            std::env::current_dir().map_err(|e| ("internal", format!("cannot determine cwd: {e}")))
        }
    }
}

/// Start the Plane 3 Unix-socket daemon (`code.sock`) with optional idle timeout and D3 startup
/// opportunistic pruning.
pub fn run_code_daemon(
    code_dir_override: Option<&Path>,
    socket_override: Option<&Path>,
    idle_timeout: Option<Duration>,
    embed_config: Option<CodeEmbedConfig>,
) -> Result<(), String> {
    let code_dir = code_dir_override
        .map(Path::to_path_buf)
        .unwrap_or_else(resolve_default_code_dir);
    let socket_path = socket_override
        .map(Path::to_path_buf)
        .unwrap_or_else(resolve_default_code_socket_path);
    fs::create_dir_all(&code_dir)
        .map_err(|e| format!("cannot create {}: {e}", code_dir.display()))?;
    let _ = fs::set_permissions(&code_dir, fs::Permissions::from_mode(0o700));
    if let Some(parent) = socket_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
    }

    if socket_path.exists() {
        if UnixStream::connect(&socket_path).is_ok() {
            return Err(format!(
                "stet code daemon already running on {}",
                socket_path.display()
            ));
        }
        let _ = fs::remove_file(&socket_path);
    }

    let registry = CodeRegistry::new(code_dir);
    // Run D3 opportunistic prune on startup cleanly before serving.
    let _ = registry.maybe_opportunistic_prune(None, |_| {});

    let listener = UnixListener::bind(&socket_path)
        .map_err(|e| format!("cannot bind {}: {e}", socket_path.display()))?;
    let _ = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600));
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking failed: {e}"))?;

    let state = Arc::new(CodeDaemonState::new(registry, embed_config));
    let active_clients = Arc::new(AtomicUsize::new(0));
    let last_activity_ms = Arc::new(AtomicU64::new(now_ms().max(0) as u64));
    let started = Instant::now();

    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                last_activity_ms.store(now_ms().max(0) as u64, Ordering::Release);
                active_clients.fetch_add(1, Ordering::AcqRel);
                let st = Arc::clone(&state);
                let act = Arc::clone(&last_activity_ms);
                let active = Arc::clone(&active_clients);
                thread::spawn(move || {
                    struct ActiveGuard {
                        active: Arc<AtomicUsize>,
                        last_activity: Arc<AtomicU64>,
                    }
                    impl Drop for ActiveGuard {
                        fn drop(&mut self) {
                            self.last_activity
                                .store(now_ms().max(0) as u64, Ordering::Release);
                            self.active.fetch_sub(1, Ordering::AcqRel);
                        }
                    }
                    let _guard = ActiveGuard {
                        active,
                        last_activity: Arc::clone(&act),
                    };
                    handle_client(stream, &st, &act);
                });
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                if let Some(timeout) = idle_timeout {
                    if active_clients.load(Ordering::Acquire) == 0 && started.elapsed() >= timeout {
                        let now_u = now_ms().max(0) as u64;
                        let last = last_activity_ms.load(Ordering::Acquire);
                        if now_u.saturating_sub(last) >= timeout.as_millis() as u64 {
                            break;
                        }
                    }
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(25));
            }
        }
    }

    let _ = fs::remove_file(&socket_path);
    Ok(())
}

fn handle_client(stream: UnixStream, state: &CodeDaemonState, last_activity: &AtomicU64) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        last_activity.store(now_ms().max(0) as u64, Ordering::Release);
        let resp = match serde_json::from_str::<Value>(trimmed) {
            Ok(req) => {
                let id = req.get("id").cloned().unwrap_or(Value::Null);
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                match state.dispatch(method, params) {
                    Ok(value) => {
                        last_activity.store(now_ms().max(0) as u64, Ordering::Release);
                        json!({"id": id, "ok": true, "value": value})
                    }
                    Err((code, message)) => {
                        last_activity.store(now_ms().max(0) as u64, Ordering::Release);
                        json!({"id": id, "ok": false, "error": {"code": code, "message": message}})
                    }
                }
            }
            Err(err) => {
                json!({"id": null, "ok": false, "error": {"code": "invalid_params", "message": err.to_string()}})
            }
        };
        if let Ok(mut out) = serde_json::to_string(&resp) {
            out.push('\n');
            if writer.write_all(out.as_bytes()).is_err() || writer.flush().is_err() {
                break;
            }
        }
    }
}
