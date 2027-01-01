//! Operational CLI subcommands: `ingest`, `setup`, `serve`, `backup`, `restore`, `keychain`, and `doctor`.

use std::env;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use stet_vault::store::Key;
use stet_vault::v8::daemon::{open_configured_vault, resolve_vault_runtime_config};
use stet_vault::v8::privacy::{
    keychain_status_for_key_file, restore_encrypted_snapshot, unwrap_key_file_from_macos_keychain,
    wrap_key_file_in_macos_keychain, BackupVaultOutcome, BackupVaultRequest,
};
use stet_vault::v8::Visibility;

use crate::ingest::{
    execute_ingest, execute_ingest_preparsed_turns, preflight_hook_turns_from_stdin, IngestFormat,
    IngestOptions, PromptBackfillSource,
};
use crate::project;
use crate::serve::{run_serve, ServeOptions};
use crate::setup::{execute_setup_with_options, McpHost, SetupOptions};
use crate::{emit_json, parse_visibility, try_daemon_rpc_with_timeout};

pub(crate) fn run_ingest_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut format: Option<IngestFormat> = None;
    let mut source_ref: Option<String> = None;
    let mut visibility = Visibility::Staged;
    let mut author_role_arg: Option<stet_vault::v8::AuthorRole> = None;
    let mut author_label_arg: Option<String> = None;
    let mut model_flag_used = false;
    let mut prompts_only = false;
    let mut min_chars: Option<usize> = None;
    let mut hook_mode = false;
    let mut source_kind: Option<PromptBackfillSource> = None;
    let mut gstack_source = false;
    let mut gstack_project: Option<String> = None;
    let mut positional: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: stet ingest [--format <turns|markdown|mermaid|text>] \
                     [--source <hermes|antigravity|gstack>] [--project <slug>] [--prompts-only] [--min-chars <N>] [--hook] \
                     [--source-ref <ref>] [--visibility <staged|public|vault_only>] \
                     [--author-role <human|human_accepted_ai|bot>] \
                     [--author <name> | --model <model_name>] [<path_or_dash>]"
                );
                return Ok(());
            }
            "--format" => {
                let val = args.get(i + 1).ok_or("--format requires a value")?;
                format = Some(IngestFormat::parse(val).ok_or_else(|| {
                    format!("unknown ingest format `{val}` (expected turns|markdown|mermaid|text)")
                })?);
                i += 2;
            }
            "--source" => {
                let val = args
                    .get(i + 1)
                    .ok_or("--source requires hermes|antigravity|gstack")?;
                if val.eq_ignore_ascii_case("gstack") {
                    gstack_source = true;
                } else {
                    source_kind = Some(PromptBackfillSource::parse(val).ok_or_else(|| {
                        format!("unknown --source `{val}` (expected hermes|antigravity|gstack)")
                    })?);
                }
                i += 2;
            }
            "--project" => {
                let val = args.get(i + 1).ok_or("--project requires a slug")?;
                gstack_project = Some(val.clone());
                i += 2;
            }
            "--prompts-only" => {
                prompts_only = true;
                i += 1;
            }
            "--min-chars" => {
                let val = args.get(i + 1).ok_or("--min-chars requires an integer")?;
                min_chars = Some(
                    val.parse::<usize>()
                        .map_err(|_| "--min-chars must be a non-negative integer".to_owned())?,
                );
                i += 2;
            }
            "--hook" => {
                hook_mode = true;
                prompts_only = true;
                i += 1;
            }
            "--source-ref" => {
                let val = args.get(i + 1).ok_or("--source-ref requires a value")?;
                source_ref = Some(val.clone());
                i += 2;
            }
            "--visibility" => {
                let val = args.get(i + 1).ok_or("--visibility requires a value")?;
                visibility = parse_visibility(val)?;
                i += 2;
            }
            "--author-role" => {
                let val = args.get(i + 1).ok_or("--author-role requires a value")?;
                let parsed = match val.trim().to_ascii_lowercase().as_str() {
                    "human" => stet_vault::v8::AuthorRole::Human,
                    "human_accepted_ai" | "coauthored" => {
                        stet_vault::v8::AuthorRole::HumanAcceptedAi
                    }
                    "bot" | "ai" | "model" => stet_vault::v8::AuthorRole::Bot,
                    other => {
                        return Err(format!(
                            "unknown --author-role `{other}` (expected human|human_accepted_ai|bot)"
                        ));
                    }
                };
                author_role_arg = Some(parsed);
                i += 2;
            }
            "--model" => {
                let val = args.get(i + 1).ok_or("--model requires a model name")?;
                let clean = val.trim();
                if clean.is_empty() {
                    return Err("--model requires a non-empty model name".into());
                }
                author_label_arg = Some(clean.to_owned());
                model_flag_used = true;
                i += 2;
            }
            "--author" => {
                let val = args.get(i + 1).ok_or("--author requires a name")?;
                let clean = val.trim();
                if clean.is_empty() {
                    return Err("--author requires a non-empty name".into());
                }
                author_label_arg = Some(clean.to_owned());
                i += 2;
            }
            arg if arg.starts_with("--") => {
                return Err(format!("unknown ingest flag `{arg}`"));
            }
            pos => {
                if positional.is_some() {
                    return Err(format!("unexpected extra argument `{pos}`"));
                }
                positional = Some(pos.to_owned());
                i += 1;
            }
        }
    }

    if gstack_source {
        let dir_override = positional.as_deref().map(Path::new);
        let report = project::import_gstack_artifacts(
            vault_override,
            dir_override,
            gstack_project.as_deref(),
        )?;
        if json_out {
            return emit_json(&report);
        }
        println!(
            "Imported {} gstack artifacts ({} duplicates skipped, {} empty skipped) across projects: {}",
            report.imported,
            report.skipped_duplicates,
            report.skipped_empty,
            report.projects.join(", ")
        );
        return Ok(());
    }

    let provenance_override = match (author_role_arg, author_label_arg) {
        (Some(role), Some(lbl)) => Some((role, lbl)),
        (Some(role), None) => Some((role, role.as_str().to_owned())),
        (None, Some(lbl)) => Some((
            if model_flag_used {
                stet_vault::v8::AuthorRole::HumanAcceptedAi
            } else {
                stet_vault::v8::AuthorRole::Human
            },
            lbl,
        )),
        (None, None) => None,
    };

    let ingest_options = IngestOptions {
        prompts_only,
        min_chars,
        hook_mode,
        source_kind,
        provenance_override,
    };

    // Zero-vault fast-exit for hook mode reading turns from stdin: parse stdin BEFORE touching
    // SQLCipher or Keychain so Antigravity follow-up `PreInvocation` calls (`invocationNum > 0`)
    // and empty payloads exit in <1 ms with `{}` (or `{"continue":true}` for Cursor).
    let (preparsed_hook, hook_ack_json) = if hook_mode
        && source_kind.is_none()
        && matches!(format, None | Some(IngestFormat::Turns))
        && matches!(positional.as_deref(), None | Some("-"))
    {
        let preflight = preflight_hook_turns_from_stdin(source_ref.as_deref())?;
        if preflight.preparsed.is_none() {
            println!("{}", preflight.ack_json);
            return Ok(());
        }
        (preflight.preparsed, preflight.ack_json)
    } else {
        (None, "{}")
    };

    let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
    let vault = open_configured_vault(&cfg)?;
    let report = if let Some(preparsed) = preparsed_hook {
        execute_ingest_preparsed_turns(&vault, preparsed, visibility, ingest_options)?
    } else {
        execute_ingest(
            &vault,
            format,
            source_ref.as_deref(),
            visibility,
            positional.as_deref(),
            ingest_options,
        )?
    };
    vault.close().map_err(|e| e.to_string())?;

    if hook_mode {
        // Host-appropriate allow/no-op response on stdout (`{"continue":true}` for Cursor
        // `beforeSubmitPrompt`, `{}` for Antigravity protojson, Hermes, Codex, and Claude Code).
        println!("{hook_ack_json}");
    } else if json_out {
        emit_json(&report)?;
    } else {
        println!(
            "Ingested {} ({}) — +{} nodes, +{} arrows ({} duplicates skipped{})",
            report.source_ref,
            report.format,
            report.ingested_nodes,
            report.ingested_arrows,
            report.skipped_duplicates,
            if report.filtered_noise > 0 {
                format!(", {} short/noise filtered", report.filtered_noise)
            } else {
                String::new()
            }
        );
    }
    Ok(())
}

pub(crate) fn run_setup_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut hosts = McpHost::ALL.to_vec();
    let mut target_dir: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut with_hooks = false;
    let mut with_skills = false;
    let mut advertise: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: stet setup [--host <all|claude-code|cursor|antigravity|codex|dsh|hermes>] \
                     [--target-dir <dir>] [--with-hooks] [--with-skills] [--advertise <core|full>] [--dry-run]"
                );
                return Ok(());
            }
            "--host" => {
                let v = args.get(i + 1).ok_or("--host requires a value")?;
                hosts = McpHost::parse_selection(v)?;
                i += 2;
            }
            "--target-dir" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--target-dir requires a directory path")?;
                target_dir = Some(PathBuf::from(v));
                i += 2;
            }
            "--with-hooks" => {
                with_hooks = true;
                i += 1;
            }
            "--with-skills" => {
                with_skills = true;
                i += 1;
            }
            "--advertise" => {
                let v = args.get(i + 1).ok_or("--advertise requires core or full")?;
                advertise = Some(v.clone());
                i += 2;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            other => return Err(format!("unknown setup flag `{other}`")),
        }
    }

    let cfg = resolve_vault_runtime_config(vault_override, None, !dry_run).or_else(|_| {
        let db_path = match vault_override {
            Some(p) if p.is_dir() => p.join("vault.db"),
            Some(p) => p.to_path_buf(),
            None => stet_vault::v8::daemon::resolve_default_vault_db_path(),
        };
        let dir = db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        Ok::<_, String>(stet_vault::v8::daemon::VaultRuntimeConfig {
            key_file: dir.join("vault.key"),
            socket_path: dir.join("vault.sock"),
            db_path,
            key_hex: String::new(),
            idle_timeout: None,
        })
    })?;

    let report = execute_setup_with_options(
        &cfg,
        &hosts,
        target_dir.as_deref(),
        SetupOptions {
            dry_run,
            with_hooks,
            with_skills,
            advertise,
        },
    )?;
    if json_out {
        emit_json(&report)?;
    } else {
        for entry in &report.hosts {
            if report.dry_run {
                println!(
                    "[dry-run] {} -> {}\n{}",
                    entry.host,
                    entry.config_path,
                    serde_json::to_string_pretty(&entry.config).unwrap_or_default()
                );
            } else {
                println!("Configured {} -> {}", entry.host, entry.config_path);
            }
        }
    }
    Ok(())
}

pub(crate) fn run_serve_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut host = "127.0.0.1".to_owned();
    let mut port: u16 = 7838;
    let mut allow_remote = false;
    let mut no_auth = false;
    let mut explicit_token: Option<String> = None;
    let mut max_requests: Option<usize> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: stet serve [--host 127.0.0.1] [--port <u16>] [--allow-remote] \
                     [--no-auth] [--token <tok>] [--once] [--max-requests <n>]"
                );
                return Ok(());
            }
            "--host" => {
                host = args.get(i + 1).ok_or("--host requires a value")?.clone();
                i += 2;
            }
            "--port" => {
                let v = args.get(i + 1).ok_or("--port requires a u16 port")?;
                port = v.parse().map_err(|_| format!("invalid --port `{v}`"))?;
                i += 2;
            }
            "--allow-remote" => {
                allow_remote = true;
                i += 1;
            }
            "--no-auth" => {
                no_auth = true;
                i += 1;
            }
            "--token" => {
                let v = args.get(i + 1).ok_or("--token requires a value")?;
                explicit_token = Some(v.clone());
                i += 2;
            }
            "--once" => {
                max_requests = Some(1);
                i += 1;
            }
            "--max-requests" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--max-requests requires an integer")?;
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("invalid --max-requests `{v}`"))?;
                if n == 0 {
                    return Err("--max-requests must be >= 1".into());
                }
                max_requests = Some(n);
                i += 2;
            }
            other => return Err(format!("unknown serve flag `{other}`")),
        }
    }

    let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
    let vault = Arc::new(open_configured_vault(&cfg)?);
    let res = run_serve(
        Arc::clone(&vault),
        ServeOptions {
            host,
            port,
            allow_remote,
            no_auth,
            explicit_token,
            max_requests,
            json_output: json_out,
        },
    );
    if let Ok(v) = Arc::try_unwrap(vault) {
        let _ = v.close();
    }
    res
}

pub(crate) fn run_backup_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut out_path: Option<String> = None;
    let mut overwrite = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("Usage: stet backup --out <snapshot.db|dir> [--overwrite]");
                return Ok(());
            }
            "--out" => {
                let v = args.get(i + 1).ok_or("--out requires a destination path")?;
                out_path = Some(v.clone());
                i += 2;
            }
            "--overwrite" => {
                overwrite = true;
                i += 1;
            }
            other if !other.starts_with('-') && out_path.is_none() => {
                out_path = Some(other.to_owned());
                i += 1;
            }
            other => return Err(format!("unknown backup flag `{other}`")),
        }
    }
    let raw_dest = out_path.ok_or("`stet backup` requires `--out <path>`")?;
    // Resolve relative paths against the CLI's CWD before forwarding to a live `stet-vaultd`
    // (which may run with a different working directory).
    let dest_path = {
        let p = PathBuf::from(&raw_dest);
        if p.is_absolute() {
            raw_dest
        } else {
            env::current_dir()
                .map_err(|e| format!("cannot resolve current directory: {e}"))?
                .join(p)
                .to_string_lossy()
                .into_owned()
        }
    };
    let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
    let outcome: BackupVaultOutcome = if let Some(res) = try_daemon_rpc_with_timeout(
        &cfg.socket_path,
        "backup_vault",
        json!({
            "dest_path": dest_path,
            "overwrite": overwrite,
        }),
        None,
    ) {
        res?
    } else {
        let vault = open_configured_vault(&cfg)?;
        let res = vault
            .backup_encrypted_snapshot(BackupVaultRequest {
                dest_path,
                overwrite,
            })
            .map_err(|e| e.to_string());
        let _ = vault.close();
        res?
    };
    if json_out {
        emit_json(&outcome)?;
    } else {
        println!(
            "Encrypted snapshot saved: {}\nManifest: {} (sha256: {}, nodes: {}, arrows: {})",
            outcome.snapshot_path,
            outcome.manifest_path,
            outcome.manifest.sha256,
            outcome.manifest.node_count,
            outcome.manifest.arrow_count
        );
    }
    Ok(())
}

pub(crate) fn run_restore_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut from_path: Option<PathBuf> = None;
    let mut overwrite = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("Usage: stet restore --from <snapshot.db> [--overwrite]");
                return Ok(());
            }
            "--from" => {
                let v = args.get(i + 1).ok_or("--from requires a snapshot path")?;
                from_path = Some(PathBuf::from(v));
                i += 2;
            }
            "--overwrite" => {
                overwrite = true;
                i += 1;
            }
            other if !other.starts_with('-') && from_path.is_none() => {
                from_path = Some(PathBuf::from(other));
                i += 1;
            }
            other => return Err(format!("unknown restore flag `{other}`")),
        }
    }
    let snapshot_path = from_path.ok_or("`stet restore` requires `--from <snapshot.db>`")?;
    let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
    let key = Key::from_hex(&cfg.key_hex).map_err(|e| format!("invalid vault key: {e}"))?;
    let outcome = restore_encrypted_snapshot(&snapshot_path, &cfg.db_path, key, overwrite)
        .map_err(|e| e.to_string())?;
    if json_out {
        emit_json(&outcome)?;
    } else {
        println!(
            "Restored vault {} from {} (sha256: {}, nodes: {}, arrows: {})",
            outcome.target_db_path,
            outcome.restored_from,
            outcome.sha256,
            outcome.node_count,
            outcome.arrow_count
        );
    }
    Ok(())
}

pub(crate) fn run_keychain_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    if matches!(sub, "-h" | "--help" | "help") {
        println!("Usage: stet keychain <status|wrap|unwrap>");
        return Ok(());
    }
    let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
    let status = match sub {
        "status" => keychain_status_for_key_file(&cfg.key_file)?,
        "wrap" => wrap_key_file_in_macos_keychain(&cfg.key_file)?,
        "unwrap" => unwrap_key_file_from_macos_keychain(&cfg.key_file)?,
        other => {
            return Err(format!(
                "unknown `stet keychain` subcommand `{other}` (expected status|wrap|unwrap)"
            ))
        }
    };
    if json_out {
        emit_json(&status)?;
    } else if status.wrapped_in_keychain {
        println!(
            "Keychain wrapped: {} -> service={} account={}",
            status.key_file,
            status.service.as_deref().unwrap_or(""),
            status.account.as_deref().unwrap_or("")
        );
    } else {
        println!("Local 0600 key file: {}", status.key_file);
    }
    Ok(())
}

pub(crate) fn run_doctor_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut fix = false;
    let mut verify_signatures = false;
    let mut sample_limit: Option<usize> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("Usage: stet doctor [--fix] [--verify-sigs] [--sample-limit <N>]");
                return Ok(());
            }
            "--fix" => {
                fix = true;
                i += 1;
            }
            "--verify-sigs" => {
                verify_signatures = true;
                i += 1;
            }
            "--sample-limit" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--sample-limit requires an integer")?;
                sample_limit = Some(
                    v.parse::<usize>()
                        .map_err(|_| format!("invalid --sample-limit `{v}`"))?,
                );
                i += 2;
            }
            other => return Err(format!("unknown doctor flag `{other}`")),
        }
    }
    let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
    let req = stet_vault::v8::DoctorRequest {
        verify_signatures,
        fix,
        sample_limit,
    };
    let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
    let report: stet_vault::v8::DoctorReport = if let Some(res) =
        try_daemon_rpc_with_timeout(&cfg.socket_path, "doctor_audit", req_json, None)
    {
        res?
    } else {
        let vault = open_configured_vault(&cfg)?;
        let res = vault.doctor_audit(req).map_err(|e| e.to_string());
        let _ = vault.close();
        res?
    };
    if json_out {
        emit_json(&report)?;
    } else {
        println!(
            "Stet Doctor: {} ({} nodes [{} readable, {} vault_only], {} arrows [{} active], {} actionable dark-matter / {} substantive [{} spine-connected, {} raw], {} unread inbox, {} active flags)",
            if report.ok { "HEALTHY" } else { "ISSUES FOUND" },
            report.stats.total_nodes,
            report.stats.readable_nodes,
            report.stats.vault_only_nodes,
            report.stats.total_arrows,
            report.stats.active_arrows,
            report.stats.actionable_dark_matter_nodes,
            report.stats.substantive_nodes,
            report.stats.spine_connected_dark_matter_nodes,
            report.stats.dark_matter_nodes,
            report.stats.crawler_inbox_arrows,
            report.stats.active_memome_flags
        );
        if let Some(f) = &report.fixes {
            println!(
                "Fixes applied: visibility={} purged_vo_vecs={} rebuilt_fts={} rebuilt_vec={} deleted_dangling={} dedup_arrows={} retired_superseded={}",
                f.visibility_recomputed,
                f.purged_vault_only_vectors,
                f.rebuilt_fts_rows,
                f.rebuilt_vec_rows,
                f.deleted_dangling_arrows,
                f.deduplicated_arrows,
                f.retired_superseded_outgoing
            );
        }
        if report.issues.is_empty() {
            println!("No structural, privacy, index, or hygiene issues detected.");
        } else {
            for issue in &report.issues {
                let sev = match issue.severity {
                    stet_vault::v8::DoctorSeverity::Error => "ERROR",
                    stet_vault::v8::DoctorSeverity::Warning => "WARN",
                    stet_vault::v8::DoctorSeverity::Info => "INFO",
                };
                println!(
                    "  [{sev}] {} (count={}): {}",
                    issue.code, issue.count, issue.summary
                );
                if !issue.sample_ids.is_empty() {
                    println!(
                        "         samples: {}",
                        issue
                            .sample_ids
                            .iter()
                            .take(5)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn run_audit_epistemic_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut slice_id: Option<String> = None;
    let mut as_of: Option<i64> = None;
    let mut include_proposed: Option<bool> = None;
    let mut include_rebuttals: Option<bool> = None;
    let mut max_cycle_len: Option<usize> = None;
    let mut limit: Option<usize> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: stet audit-epistemic [--slice <solo|all|project:<slug>>] \
                     [--as-of <epoch_ms>] [--canon-only] [--no-rebuttals] \
                     [--max-cycle-len <2..=6>] [--limit <1..=200>]"
                );
                return Ok(());
            }
            "--slice" | "--slice-id" => {
                let v = args.get(i + 1).ok_or("--slice requires a slice ID")?;
                slice_id = Some(v.clone());
                i += 2;
            }
            "--as-of" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--as-of requires a non-negative epoch ms integer")?;
                let ts = v
                    .parse::<i64>()
                    .map_err(|_| format!("invalid --as-of `{v}`"))?;
                as_of = Some(ts);
                i += 2;
            }
            "--canon-only" => {
                include_proposed = Some(false);
                i += 1;
            }
            "--no-rebuttals" => {
                include_rebuttals = Some(false);
                i += 1;
            }
            "--max-cycle-len" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--max-cycle-len requires an integer in 2..=6")?;
                max_cycle_len = Some(
                    v.parse::<usize>()
                        .map_err(|_| format!("invalid --max-cycle-len `{v}`"))?,
                );
                i += 2;
            }
            "--limit" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--limit requires an integer in 1..=200")?;
                limit = Some(
                    v.parse::<usize>()
                        .map_err(|_| format!("invalid --limit `{v}`"))?,
                );
                i += 2;
            }
            other => return Err(format!("unknown audit-epistemic flag `{other}`")),
        }
    }

    let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
    let req = stet_vault::v8::EpistemicAuditRequest {
        slice_id,
        as_of,
        include_proposed,
        include_rebuttals,
        max_cycle_len,
        limit,
    };
    let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
    let report: stet_vault::v8::EpistemicAuditReport = match try_daemon_rpc_with_timeout(
        &cfg.socket_path,
        "audit_epistemic_topology",
        req_json,
        None,
    ) {
        Some(Ok(rep)) => rep,
        Some(Err(err)) if !err.contains("unknown_method") => return Err(err),
        // Daemon offline or running an older binary without `audit_epistemic_topology`:
        // fall back cleanly to OS-level `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`.
        None | Some(Err(_)) => {
            let key = Key::from_hex(&cfg.key_hex).map_err(|e| format!("invalid vault key: {e}"))?;
            stet_vault::v8::Vault::audit_epistemic_topology_readonly_file(&cfg.db_path, &key, req)
                .map_err(|e| e.to_string())?
        }
    };

    if json_out {
        emit_json(&report)?;
    } else {
        let s = &report.summary;
        println!(
            "Stet Weiqi-Gauge Epistemic Audit [slice={}] (read-only): {} -> {}",
            report.slice_id,
            if s.spec_before.is_flat {
                format!("FLAT (lambda_0={:.4})", s.spec_before.max_lambda0)
            } else {
                format!(
                    "FRUSTRATED (lambda_0={:.4}, {} components, {} shortest cycles)",
                    s.spec_before.max_lambda0,
                    s.spec_before.frustrated_components,
                    s.frustrated_cycles_before_count
                )
            },
            if s.spec_after.is_flat {
                "RESIDUAL FLAT".to_owned()
            } else {
                format!("RESIDUAL lambda_0={:.4}", s.spec_after.max_lambda0)
            }
        );
        println!(
            "  nodes={} edges={} (signed={}, supersedes={}) two_eyed_core={} live_canon={} retired_walls={}",
            s.node_count,
            s.edge_count,
            s.signed_edge_count,
            s.retirement_edge_count,
            s.two_eyed_core_count,
            s.live_canon_count,
            s.retired_wall_count
        );
        println!(
            "  scope_splits={} excised_suspects={} zombies_captured={} ko_ties={}",
            s.scope_split_count, s.excised_suspect_count, s.zombies_captured_count, s.ko_tie_count
        );
        for split in &report.scope_splits {
            println!(
                "  [SCOPE-SPLIT] cycle_len={} seam={} ({}) --[{}]--> {} ({})",
                split.cycle_len,
                split.seam_edge.source_label,
                split.seam_edge.source_provenance,
                split.seam_edge.relation,
                split.seam_edge.target_label,
                split.seam_edge.target_provenance
            );
        }
        for sus in &report.excised_suspects {
            println!(
                "  [SUSPECT] {} ({}) --[{} | {}]--> {} ({})",
                sus.source_label,
                sus.source_provenance,
                sus.relation,
                sus.edge_provenance,
                sus.target_label,
                sus.target_provenance
            );
        }
        for tr in &report.aji_traces {
            let caps: Vec<&str> = tr.captured_nodes.iter().map(|n| n.label.as_str()).collect();
            let walls: Vec<&str> = tr.boundary_walls.iter().map(|n| n.label.as_str()).collect();
            println!(
                "  [ZOMBIE-CAPTURE] {} captured (eyes={}, liberties={}) behind walls [{}]",
                caps.join(", "),
                tr.surviving_eyes,
                tr.external_liberties,
                walls.join(", ")
            );
        }
        for kt in &report.ko_threat_suggestions {
            println!(
                "  [KO-THREAT] compare `{}` vs anchor `{}` (IG={:.3} bits)",
                kt.node.label, kt.anchor.label, kt.information_gain_bits
            );
        }
    }
    Ok(())
}
