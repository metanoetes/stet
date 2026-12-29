//! `stet code` — Plane 3 Disposable Code Intelligence CLI (`daemon`, `sync`, `status`, `prune`,
//! `search`, `def`, `refs`, `callers`, `callees`, `blast`, `context`, `embed`, `import-scip`).
//!
//! Operates strictly on disposable per-worktree WAL SQLite DBs under `~/.stet/code/` (never
//! inserting AST rows into `vault.db`). `stet code context` performs a read-only cross-plane join
//! against Plane 2 (`project_decisions_for_code`).

use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use stet_code::daemon::run_code_daemon;
use stet_code::embed::{backfill_code_embeddings, embed_query, CodeEmbedConfig};
use stet_code::query::{
    code_blast, code_callees, code_callers, code_def, code_refs, code_search, CodeSearchRequest,
};
use stet_code::registry::{
    resolve_default_code_dir, resolve_default_code_socket_path, resolve_worktree_root,
    CodeRegistry, PruneOptions,
};
use stet_code::scip::import_scip_file;
use stet_code::sync::{sync_worktree, worktree_language_counts, CodeSyncOptions};

use stet_vault::v8::daemon::{open_configured_vault, resolve_vault_runtime_config};
use stet_vault::v8::{
    discover_project_slug_from_dir, ProjectCodeDecisionsRequest, ProjectCodeDecisionsResponse,
};

use crate::{emit_json, try_daemon_rpc};

fn print_code_help() {
    println!(
        "Usage:\n  \
           stet code daemon [--code-dir <dir>] [--socket <path>] [--idle-timeout-ms <ms>]\n  \
           stet code sync [--path <dir>] [--full] [--embed] [--project <slug>]\n  \
           stet code status [--path <dir>]\n  \
           stet code prune [--dry-run] [--all] [--ttl-days <N>] [--max-bytes <N>]\n  \
           stet code search <query> [--path <dir>] [--lang <l>] [--kind <k>] [--path-prefix <p>] [--limit <N>]\n  \
           stet code def|refs|callers|callees|blast <symbol> [--path <dir>] [--path-hint <f>] [--ref-kind <k>] [--depth <N>] [--limit <N>]\n  \
           stet code context <symbol> [--path <dir>] [--project <slug>]\n  \
           stet code embed [--path <dir>] [--model <m>] [--endpoint <url>] [--api-key-env <VAR>] [--limit <N>]\n  \
           stet code import-scip <index.scip> [--path <dir>]"
    );
}

fn resolve_target_dir(explicit: Option<&str>) -> Result<PathBuf, String> {
    match explicit.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => Ok(PathBuf::from(p)),
        None => env::current_dir().map_err(|e| format!("cannot determine cwd: {e}")),
    }
}

/// Best-effort lookup of Plane 3 `code_embed` routing from `vault.sock` or environment variables
/// (`STET_CODE_EMBED_URL` + `STET_CODE_EMBED_MODEL` + `STET_CODE_EMBED_API_KEY_ENV`), never
/// touching `vault.key` or raw secrets.
pub fn resolve_code_embed_config(vault_override: Option<&Path>) -> Option<CodeEmbedConfig> {
    if let (Ok(url), Ok(model)) = (
        env::var("STET_CODE_EMBED_URL"),
        env::var("STET_CODE_EMBED_MODEL"),
    ) {
        if !url.trim().is_empty() && !model.trim().is_empty() {
            let key_env = env::var("STET_CODE_EMBED_API_KEY_ENV")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            return Some(CodeEmbedConfig {
                model: model.trim().to_owned(),
                endpoint: url.trim().to_owned(),
                api_key_env: key_env,
            });
        }
    }
    // Fall back to querying `get_model_routing` over a live `vault.sock` (zero key access).
    if let Ok(cfg) = resolve_vault_runtime_config(vault_override, None, false) {
        if let Some(Ok(val)) =
            try_daemon_rpc::<Value>(&cfg.socket_path, "get_model_routing", json!({}))
        {
            if let Some(slot) = val.pointer("/effective/code_embed") {
                if slot.get("enabled").and_then(Value::as_bool) == Some(true) {
                    let route = slot
                        .get("route")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let endpoint = slot
                        .get("endpoint")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let key_env = slot
                        .get("api_key_env")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty());
                    if !route.is_empty() && !endpoint.is_empty() {
                        return Some(CodeEmbedConfig {
                            model: route.to_owned(),
                            endpoint: endpoint.to_owned(),
                            api_key_env: key_env,
                        });
                    }
                }
            }
        }
    }
    None
}

pub fn run_code_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_code_help();
        return Ok(());
    }
    match args[0].as_str() {
        "daemon" => run_daemon_subcmd(vault_override, &args[1..]),
        "sync" => run_sync_subcmd(vault_override, json_out, &args[1..]),
        "status" => run_status_subcmd(json_out, &args[1..]),
        "prune" => run_prune_subcmd(json_out, &args[1..]),
        "search" => run_search_subcmd(vault_override, json_out, &args[1..]),
        view @ ("def" | "refs" | "callers" | "callees" | "blast") => {
            run_symbol_subcmd(view, json_out, &args[1..])
        }
        "context" => run_context_subcmd(vault_override, json_out, &args[1..]),
        "embed" => run_embed_subcmd(vault_override, json_out, &args[1..]),
        "import-scip" => run_import_scip_subcmd(json_out, &args[1..]),
        other => Err(format!(
            "unknown `stet code` subcommand `{other}` (run `stet code --help`)"
        )),
    }
}

fn run_daemon_subcmd(vault_override: Option<&Path>, args: &[String]) -> Result<(), String> {
    let mut code_dir: Option<PathBuf> = None;
    let mut socket: Option<PathBuf> = None;
    let mut idle_ms: Option<u64> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_code_help();
                return Ok(());
            }
            "--code-dir" => {
                code_dir = Some(PathBuf::from(
                    args.get(i + 1).ok_or("--code-dir requires a path")?,
                ));
                i += 2;
            }
            "--socket" => {
                socket = Some(PathBuf::from(
                    args.get(i + 1).ok_or("--socket requires a path")?,
                ));
                i += 2;
            }
            "--idle-timeout-ms" => {
                let raw = args
                    .get(i + 1)
                    .ok_or("--idle-timeout-ms requires milliseconds")?;
                idle_ms = Some(
                    raw.parse::<u64>()
                        .map_err(|_| "--idle-timeout-ms must be an unsigned integer".to_owned())?,
                );
                i += 2;
            }
            other => return Err(format!("unknown flag `{other}`")),
        }
    }
    let idle = idle_ms.filter(|&ms| ms > 0).map(Duration::from_millis);
    let embed_cfg = resolve_code_embed_config(vault_override);
    run_code_daemon(code_dir.as_deref(), socket.as_deref(), idle, embed_cfg)
}

fn run_sync_subcmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut path_arg: Option<String> = None;
    let mut full = false;
    let mut embed = false;
    let mut project_slug: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_code_help();
                return Ok(());
            }
            "--path" => {
                path_arg = Some(args.get(i + 1).ok_or("--path requires a dir")?.clone());
                i += 2;
            }
            "--full" => {
                full = true;
                i += 1;
            }
            "--embed" => {
                embed = true;
                i += 1;
            }
            "--project" => {
                project_slug = Some(args.get(i + 1).ok_or("--project requires a slug")?.clone());
                i += 2;
            }
            raw if raw.starts_with('-') => return Err(format!("unknown flag `{raw}`")),
            raw => {
                path_arg = Some(raw.to_owned());
                i += 1;
            }
        }
    }
    let target = resolve_target_dir(path_arg.as_deref())?;
    let sock = resolve_default_code_socket_path();
    let val: Value = match try_daemon_rpc(
        &sock,
        "code_sync",
        json!({
            "path": target.display().to_string(),
            "full": full,
            "embed": embed,
            "project_slug": project_slug,
        }),
    ) {
        Some(res) => res?,
        None => {
            let registry = CodeRegistry::new(resolve_default_code_dir());
            let report = sync_worktree(
                &registry,
                &target,
                &CodeSyncOptions {
                    full,
                    project_slug,
                    opportunistic_prune: true,
                },
                |_| {},
            )
            .map_err(|e| e.to_string())?;
            let mut out = serde_json::to_value(&report).map_err(|e| e.to_string())?;
            if embed {
                if let Some(cfg) = resolve_code_embed_config(vault_override) {
                    let emb = backfill_code_embeddings(Path::new(&report.db_path), &cfg, None)
                        .map_err(|e| e.to_string())?;
                    if let Value::Object(ref mut m) = out {
                        m.insert(
                            "embed".into(),
                            serde_json::to_value(&emb).map_err(|e| e.to_string())?,
                        );
                    }
                }
            }
            out
        }
    };
    if json_out {
        emit_json(&val)
    } else {
        println!(
            "Synced {} (files={}, parsed={}, removed={}, symbols={}, refs={}, resolved={}, {}ms)",
            val["worktree_root"].as_str().unwrap_or(""),
            val["total_files"].as_u64().unwrap_or(0),
            val["parsed_files"].as_u64().unwrap_or(0),
            val["removed_files"].as_u64().unwrap_or(0),
            val["total_symbols"].as_u64().unwrap_or(0),
            val["total_refs"].as_u64().unwrap_or(0),
            val["resolved_refs"].as_u64().unwrap_or(0),
            val["duration_ms"].as_u64().unwrap_or(0),
        );
        Ok(())
    }
}

fn run_status_subcmd(json_out: bool, args: &[String]) -> Result<(), String> {
    let mut path_arg: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--path" => {
                path_arg = Some(args.get(i + 1).ok_or("--path requires a dir")?.clone());
                i += 2;
            }
            raw if raw.starts_with('-') => return Err(format!("unknown flag `{raw}`")),
            raw => {
                path_arg = Some(raw.to_owned());
                i += 1;
            }
        }
    }
    let registry = CodeRegistry::new(resolve_default_code_dir());
    let val = if let Some(raw_p) = path_arg {
        let target = resolve_target_dir(Some(&raw_p))?;
        let (root, hash) = resolve_worktree_root(&target).map_err(|e| e.to_string())?;
        let entry = registry.get_worktree(&hash).map_err(|e| e.to_string())?;
        let langs = entry
            .as_ref()
            .filter(|e| Path::new(&e.db_path).exists())
            .and_then(|e| worktree_language_counts(Path::new(&e.db_path)).ok())
            .unwrap_or_default();
        json!({
            "worktree_root": root.display().to_string(),
            "worktree_hash": hash,
            "indexed": entry.is_some(),
            "entry": entry,
            "languages": langs,
        })
    } else {
        let worktrees = registry.list_worktrees().map_err(|e| e.to_string())?;
        json!({
            "code_dir": registry.code_dir.display().to_string(),
            "worktrees": worktrees,
        })
    };
    if json_out {
        emit_json(&val)
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".into())
        );
        Ok(())
    }
}

fn run_prune_subcmd(json_out: bool, args: &[String]) -> Result<(), String> {
    let mut opts = PruneOptions::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dry-run" => {
                opts.dry_run = true;
                i += 1;
            }
            "--all" => {
                opts.force_all = true;
                i += 1;
            }
            "--ttl-days" => {
                let raw = args.get(i + 1).ok_or("--ttl-days requires an integer")?;
                opts.ttl_days = raw
                    .parse::<u64>()
                    .map_err(|_| "--ttl-days must be an integer".to_owned())?;
                i += 2;
            }
            "--max-bytes" => {
                let raw = args.get(i + 1).ok_or("--max-bytes requires an integer")?;
                opts.max_bytes = raw
                    .parse::<u64>()
                    .map_err(|_| "--max-bytes must be an integer".to_owned())?;
                i += 2;
            }
            other => return Err(format!("unknown flag `{other}`")),
        }
    }
    let sock = resolve_default_code_socket_path();
    let val: Value = match try_daemon_rpc(
        &sock,
        "code_prune",
        json!({
            "dry_run": opts.dry_run,
            "all": opts.force_all,
            "ttl_days": opts.ttl_days,
            "max_bytes": opts.max_bytes,
        }),
    ) {
        Some(res) => res?,
        None => {
            let registry = CodeRegistry::new(resolve_default_code_dir());
            let rep = registry
                .prune(&opts, None, |_| {})
                .map_err(|e| e.to_string())?;
            serde_json::to_value(&rep).map_err(|e| e.to_string())?
        }
    };
    if json_out {
        emit_json(&val)
    } else {
        println!(
            "Code prune (dry_run={}): evicted={}, orphans={}, reclaimed={}B, remaining={}",
            val["dry_run"].as_bool().unwrap_or(false),
            val["evicted"].as_array().map(Vec::len).unwrap_or(0),
            val["orphan_files_removed"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(0),
            val["total_reclaimed_bytes"].as_u64().unwrap_or(0),
            val["remaining_worktrees"].as_u64().unwrap_or(0),
        );
        Ok(())
    }
}

fn ensure_local_db(path: &Path) -> Result<(PathBuf, PathBuf), String> {
    let registry = CodeRegistry::new(resolve_default_code_dir());
    let (root, hash) = resolve_worktree_root(path).map_err(|e| e.to_string())?;
    let db = registry.worktree_db_path(&hash);
    if !db.exists() {
        sync_worktree(&registry, &root, &CodeSyncOptions::default(), |_| {})
            .map_err(|e| e.to_string())?;
    }
    Ok((root, db))
}

fn run_search_subcmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut path_arg: Option<String> = None;
    let mut lang: Option<String> = None;
    let mut kind: Option<String> = None;
    let mut path_prefix: Option<String> = None;
    let mut limit: Option<usize> = None;
    let mut q_parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--path" => {
                path_arg = Some(args.get(i + 1).ok_or("--path requires a dir")?.clone());
                i += 2;
            }
            "--lang" => {
                lang = Some(args.get(i + 1).ok_or("--lang requires a value")?.clone());
                i += 2;
            }
            "--kind" => {
                kind = Some(args.get(i + 1).ok_or("--kind requires a value")?.clone());
                i += 2;
            }
            "--path-prefix" => {
                path_prefix = Some(
                    args.get(i + 1)
                        .ok_or("--path-prefix requires a value")?
                        .clone(),
                );
                i += 2;
            }
            "--limit" => {
                let raw = args.get(i + 1).ok_or("--limit requires an integer")?;
                limit = Some(
                    raw.parse::<usize>()
                        .map_err(|_| "--limit must be a positive integer".to_owned())?,
                );
                i += 2;
            }
            raw if raw.starts_with('-') => return Err(format!("unknown flag `{raw}`")),
            raw => {
                q_parts.push(raw.to_owned());
                i += 1;
            }
        }
    }
    let query = q_parts.join(" ");
    if query.trim().is_empty() {
        return Err("stet code search requires a <query>".into());
    }
    let target = resolve_target_dir(path_arg.as_deref())?;
    let sock = resolve_default_code_socket_path();
    let val: Value = match try_daemon_rpc(
        &sock,
        "code_search",
        json!({
            "query": query,
            "path": target.display().to_string(),
            "lang": lang,
            "kind": kind,
            "path_prefix": path_prefix,
            "limit": limit,
        }),
    ) {
        Some(res) => res?,
        None => {
            let (root, db) = ensure_local_db(&target)?;
            let qvec =
                resolve_code_embed_config(vault_override).and_then(|cfg| embed_query(&cfg, &query));
            let res = code_search(
                &db,
                &CodeSearchRequest {
                    query,
                    lang,
                    kind,
                    path_prefix,
                    limit,
                    query_embedding: qvec,
                },
            )
            .map_err(|e| e.to_string())?;
            let mut v = serde_json::to_value(&res).map_err(|e| e.to_string())?;
            if let Value::Object(ref mut m) = v {
                m.insert(
                    "worktree_root".into(),
                    Value::String(root.display().to_string()),
                );
            }
            v
        }
    };
    if json_out {
        emit_json(&val)
    } else {
        for item in val["items"].as_array().into_iter().flatten() {
            let sym = &item["symbol"];
            println!(
                "{:<8} {:<32} {}:{}  {}",
                sym["kind"].as_str().unwrap_or(""),
                sym["qualified_name"].as_str().unwrap_or(""),
                sym["file_path"].as_str().unwrap_or(""),
                sym["start_line"].as_u64().unwrap_or(0),
                sym["signature"].as_str().unwrap_or(""),
            );
        }
        Ok(())
    }
}

fn run_symbol_subcmd(view: &str, json_out: bool, args: &[String]) -> Result<(), String> {
    let mut path_arg: Option<String> = None;
    let mut path_hint: Option<String> = None;
    let mut ref_kind: Option<String> = None;
    let mut depth: usize = 2;
    let mut limit: usize = 30;
    let mut symbol: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--path" => {
                path_arg = Some(args.get(i + 1).ok_or("--path requires a dir")?.clone());
                i += 2;
            }
            "--path-hint" => {
                path_hint = Some(
                    args.get(i + 1)
                        .ok_or("--path-hint requires a path")?
                        .clone(),
                );
                i += 2;
            }
            "--ref-kind" => {
                ref_kind = Some(
                    args.get(i + 1)
                        .ok_or("--ref-kind requires a value")?
                        .clone(),
                );
                i += 2;
            }
            "--depth" => {
                let raw = args.get(i + 1).ok_or("--depth requires an integer")?;
                depth = raw
                    .parse::<usize>()
                    .map_err(|_| "--depth must be an integer".to_owned())?;
                i += 2;
            }
            "--limit" => {
                let raw = args.get(i + 1).ok_or("--limit requires an integer")?;
                limit = raw
                    .parse::<usize>()
                    .map_err(|_| "--limit must be an integer".to_owned())?;
                i += 2;
            }
            raw if raw.starts_with('-') => return Err(format!("unknown flag `{raw}`")),
            raw => {
                symbol = Some(raw.to_owned());
                i += 1;
            }
        }
    }
    let sym = symbol.ok_or_else(|| format!("stet code {view} requires <symbol>"))?;
    let target = resolve_target_dir(path_arg.as_deref())?;
    let sock = resolve_default_code_socket_path();
    let val: Value = match try_daemon_rpc(
        &sock,
        "code_symbol",
        json!({
            "symbol": sym,
            "view": view,
            "path": target.display().to_string(),
            "path_hint": path_hint,
            "ref_kind": ref_kind,
            "depth": depth,
            "limit": limit,
        }),
    ) {
        Some(res) => res?,
        None => {
            let (root, db) = ensure_local_db(&target)?;
            match view {
                "def" => json!({
                    "worktree_root": root.display().to_string(),
                    "symbol": sym,
                    "view": "def",
                    "definitions": code_def(&db, &sym, path_hint.as_deref(), limit).map_err(|e| e.to_string())?,
                }),
                "refs" => json!({
                    "worktree_root": root.display().to_string(),
                    "symbol": sym,
                    "view": "refs",
                    "references": code_refs(&db, &sym, ref_kind.as_deref(), limit).map_err(|e| e.to_string())?,
                }),
                "callers" => json!({
                    "worktree_root": root.display().to_string(),
                    "symbol": sym,
                    "view": "callers",
                    "callers": code_callers(&db, &sym, path_hint.as_deref(), depth, limit).map_err(|e| e.to_string())?,
                }),
                "callees" => json!({
                    "worktree_root": root.display().to_string(),
                    "symbol": sym,
                    "view": "callees",
                    "callees": code_callees(&db, &sym, path_hint.as_deref(), depth, limit).map_err(|e| e.to_string())?,
                }),
                "blast" => json!({
                    "worktree_root": root.display().to_string(),
                    "view": "blast",
                    "blast": code_blast(&db, &sym, path_hint.as_deref(), depth, limit).map_err(|e| e.to_string())?,
                }),
                _ => return Err(format!("unknown view `{view}`")),
            }
        }
    };
    if json_out {
        emit_json(&val)
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".into())
        );
        Ok(())
    }
}

fn run_context_subcmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut path_arg: Option<String> = None;
    let mut project_arg: Option<String> = None;
    let mut symbol: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--path" => {
                path_arg = Some(args.get(i + 1).ok_or("--path requires a dir")?.clone());
                i += 2;
            }
            "--project" => {
                project_arg = Some(args.get(i + 1).ok_or("--project requires a slug")?.clone());
                i += 2;
            }
            raw if raw.starts_with('-') => return Err(format!("unknown flag `{raw}`")),
            raw => {
                symbol = Some(raw.to_owned());
                i += 1;
            }
        }
    }
    let sym = symbol.ok_or("stet code context requires <symbol>")?;
    let target = resolve_target_dir(path_arg.as_deref())?;
    let sock = resolve_default_code_socket_path();

    // Plane 3 summary
    let code_summary: Value = match try_daemon_rpc(
        &sock,
        "code_symbol",
        json!({
            "symbol": sym,
            "view": "summary",
            "path": target.display().to_string(),
        }),
    ) {
        Some(res) => res?,
        None => {
            let (root, db) = ensure_local_db(&target)?;
            json!({
                "worktree_root": root.display().to_string(),
                "symbol": sym,
                "view": "summary",
                "definitions": code_def(&db, &sym, None, 5).map_err(|e| e.to_string())?,
                "callers": code_callers(&db, &sym, None, 1, 15).map_err(|e| e.to_string())?,
                "callees": code_callees(&db, &sym, None, 1, 15).map_err(|e| e.to_string())?,
            })
        }
    };

    let primary_file = code_summary["definitions"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|d| d["file_path"].as_str())
        .map(str::to_owned);
    let project_slug = project_arg.or_else(|| discover_project_slug_from_dir(&target));

    // Plane 2 read-only cross-plane join (fail-closed against `vault_only`).
    let dec_req = ProjectCodeDecisionsRequest {
        project: project_slug.clone(),
        file_path: primary_file,
        symbol_name: Some(sym.clone()),
        as_of: None,
        limit: Some(20),
    };
    let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
    let decisions: ProjectCodeDecisionsResponse = match try_daemon_rpc(
        &cfg.socket_path,
        "project_decisions_for_code",
        serde_json::to_value(&dec_req).map_err(|e| e.to_string())?,
    ) {
        Some(res) => res?,
        None => {
            let vault = open_configured_vault(&cfg)?;
            let out = vault
                .project_decisions_for_code(dec_req)
                .map_err(|e| e.to_string())?;
            let _ = vault.close();
            out
        }
    };

    let combined = json!({
        "symbol": sym,
        "project": project_slug,
        "code": code_summary,
        "project_decisions": decisions,
    });
    if json_out {
        emit_json(&combined)
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&combined).unwrap_or_else(|_| "{}".into())
        );
        Ok(())
    }
}

fn run_embed_subcmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut path_arg: Option<String> = None;
    let mut model: Option<String> = None;
    let mut endpoint: Option<String> = None;
    let mut api_key_env: Option<String> = None;
    let mut limit: Option<usize> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--path" => {
                path_arg = Some(args.get(i + 1).ok_or("--path requires a dir")?.clone());
                i += 2;
            }
            "--model" => {
                model = Some(args.get(i + 1).ok_or("--model requires a value")?.clone());
                i += 2;
            }
            "--endpoint" => {
                endpoint = Some(args.get(i + 1).ok_or("--endpoint requires a URL")?.clone());
                i += 2;
            }
            "--api-key-env" => {
                api_key_env = Some(
                    args.get(i + 1)
                        .ok_or("--api-key-env requires an env var name")?
                        .clone(),
                );
                i += 2;
            }
            "--limit" => {
                let raw = args.get(i + 1).ok_or("--limit requires an integer")?;
                limit = Some(
                    raw.parse::<usize>()
                        .map_err(|_| "--limit must be an integer".to_owned())?,
                );
                i += 2;
            }
            other => return Err(format!("unknown flag `{other}`")),
        }
    }
    let cfg = match (model, endpoint) {
        (Some(m), Some(ep)) => CodeEmbedConfig {
            model: m,
            endpoint: ep,
            api_key_env,
        },
        _ => resolve_code_embed_config(vault_override).ok_or_else(|| {
            "no code_embed model configured (set via `stet models set code_embed ...` or pass --model and --endpoint)"
                .to_owned()
        })?,
    };
    let target = resolve_target_dir(path_arg.as_deref())?;
    let (_root, db) = ensure_local_db(&target)?;
    let report = backfill_code_embeddings(&db, &cfg, limit).map_err(|e| e.to_string())?;
    if json_out {
        emit_json(&report)
    } else {
        println!(
            "Embedded {} symbols (dim={}, model={}, skipped={})",
            report.embedded_symbols, report.dimension, report.model, report.skipped_unchanged
        );
        Ok(())
    }
}

fn run_import_scip_subcmd(json_out: bool, args: &[String]) -> Result<(), String> {
    let mut path_arg: Option<String> = None;
    let mut scip_file: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--path" => {
                path_arg = Some(args.get(i + 1).ok_or("--path requires a dir")?.clone());
                i += 2;
            }
            raw if raw.starts_with('-') => return Err(format!("unknown flag `{raw}`")),
            raw => {
                scip_file = Some(raw.to_owned());
                i += 1;
            }
        }
    }
    let scip_path = scip_file.ok_or("stet code import-scip requires <index.scip>")?;
    let target = resolve_target_dir(path_arg.as_deref())?;
    let sock = resolve_default_code_socket_path();
    let val: Value = match try_daemon_rpc(
        &sock,
        "code_import_scip",
        json!({
            "scip_file": scip_path,
            "path": target.display().to_string(),
        }),
    ) {
        Some(res) => res?,
        None => {
            let registry = CodeRegistry::new(resolve_default_code_dir());
            let rep = import_scip_file(&registry, &target, Path::new(&scip_path))
                .map_err(|e| e.to_string())?;
            serde_json::to_value(&rep).map_err(|e| e.to_string())?
        }
    };
    if json_out {
        emit_json(&val)
    } else {
        println!(
            "Imported SCIP index into {} (docs={}, symbols={}, exact_refs={})",
            val["worktree_root"].as_str().unwrap_or(""),
            val["documents_imported"].as_u64().unwrap_or(0),
            val["symbols_upserted"].as_u64().unwrap_or(0),
            val["exact_refs_upserted"].as_u64().unwrap_or(0),
        );
        Ok(())
    }
}
