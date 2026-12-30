//! Memome & graph CLI subcommands: `crawl`, `flag`, `drone`, `memosomes`, and `arrow`.

use std::path::Path;

use serde_json::{json, Value};
use stet_vault::v8::daemon::{open_configured_vault, resolve_vault_runtime_config};

use crate::{emit_json, try_daemon_rpc, try_daemon_rpc_with_timeout};

pub(crate) fn run_crawl_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut req = stet_vault::v8::CrawlRequest::default();
    let mut loop_secs: Option<u64> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: stet crawl [--species <pioneer|logician|chiasma|repair|eraser|all>] \
                     [--steps <N>] [--max-findings <N>] [--seed <id>] [--patch-tokens <N>] \
                     [--patch-nodes <N>] [--peer-slice <id>] [--no-peers] [--no-llm] \
                     [--ignore-inbox-cap] [--dry-run] [--loop-secs <N>]"
                );
                return Ok(());
            }
            "--species" => {
                req.species = Some(args.get(i + 1).ok_or("--species requires a value")?.clone());
                i += 2;
            }
            "--steps" => {
                let v = args.get(i + 1).ok_or("--steps requires an integer")?;
                req.steps = Some(
                    v.parse::<usize>()
                        .map_err(|_| format!("invalid --steps `{v}`"))?,
                );
                i += 2;
            }
            "--max-findings" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--max-findings requires an integer")?;
                req.max_findings = Some(
                    v.parse::<usize>()
                        .map_err(|_| format!("invalid --max-findings `{v}`"))?,
                );
                i += 2;
            }
            "--seed" => {
                req.seed_ids
                    .push(args.get(i + 1).ok_or("--seed requires an ID")?.clone());
                i += 2;
            }
            "--patch-tokens" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--patch-tokens requires an integer")?;
                req.patch_max_tokens = Some(
                    v.parse::<usize>()
                        .map_err(|_| format!("invalid --patch-tokens `{v}`"))?,
                );
                i += 2;
            }
            "--patch-nodes" => {
                let v = args.get(i + 1).ok_or("--patch-nodes requires an integer")?;
                req.patch_max_nodes = Some(
                    v.parse::<usize>()
                        .map_err(|_| format!("invalid --patch-nodes `{v}`"))?,
                );
                i += 2;
            }
            "--peer-slice" => {
                req.peer_slice_id = Some(
                    args.get(i + 1)
                        .ok_or("--peer-slice requires a slice ID")?
                        .clone(),
                );
                i += 2;
            }
            "--no-peers" => {
                req.include_peers = Some(false);
                i += 1;
            }
            "--no-llm" => {
                req.use_llm = Some(false);
                i += 1;
            }
            "--dry-run" => {
                req.dry_run = true;
                i += 1;
            }
            "--ignore-inbox-cap" => {
                req.ignore_inbox_cap = true;
                i += 1;
            }
            "--loop-secs" => {
                let v = args.get(i + 1).ok_or("--loop-secs requires seconds")?;
                let s: u64 = v
                    .parse()
                    .map_err(|_| format!("invalid --loop-secs `{v}`"))?;
                if s == 0 {
                    return Err("--loop-secs must be >= 1".into());
                }
                loop_secs = Some(s);
                i += 2;
            }
            other => return Err(format!("unknown crawl flag `{other}`")),
        }
    }

    let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
    loop {
        let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
        let report: stet_vault::v8::CrawlReport = if let Some(res) =
            try_daemon_rpc_with_timeout(&cfg.socket_path, "run_crawler", req_json, None)
        {
            res?
        } else {
            let vault = open_configured_vault(&cfg)?;
            let res = vault.run_crawler(req.clone()).map_err(|e| e.to_string());
            let _ = vault.close();
            res?
        };
        if json_out {
            emit_json(&report)?;
        } else {
            println!(
                "Crawl{} — +{} findings, +{} epigenetic flags across {} species",
                if report.dry_run { " (dry-run)" } else { "" },
                report.total_findings_emitted,
                report.total_flags_planted,
                report.species_reports.len()
            );
            for sr in &report.species_reports {
                if sr.paused_inbox_full {
                    println!(
                        "  [{}] PAUSED — inbox full ({}/{} unread; triage in DSH Stet › Memome or `stet drone list`)",
                        sr.species,
                        sr.inbox_unread,
                        stet_vault::v8::MAX_UNREAD_PER_SPECIES
                    );
                    continue;
                }
                println!(
                    "  [{}] steps={} patches={} +findings={} (dedup={}) +flags={} -flags={} +motifs={} llm={}",
                    sr.species,
                    sr.steps_executed,
                    sr.patches_inspected,
                    sr.findings_emitted,
                    sr.findings_deduplicated,
                    sr.flags_planted,
                    sr.flags_pruned,
                    sr.motifs_promoted,
                    sr.llm_calls
                );
                for f in &sr.findings {
                    println!(
                        "    • ({:.2} · {}{}) {}",
                        f.salience,
                        f.finding_kind.as_str(),
                        f.peer_slice_id
                            .as_deref()
                            .map(|p| format!(" · peer:{p}"))
                            .unwrap_or_default(),
                        f.summary
                    );
                }
            }
        }
        match loop_secs {
            Some(secs) => std::thread::sleep(std::time::Duration::from_secs(secs)),
            None => return Ok(()),
        }
    }
}

pub(crate) fn run_flag_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "-h" | "--help" | "help" => {
            println!(
                "Usage:\n  \
                   stet flag set <target_id> <promote|inhibit> [--mark <accessibility|affinity|insulator|poised|refractory>] [--species <*|name>] [--strength <0..10>] [--reason <text>] [--half-life-hours <H>] [--ttl-hours <H>]\n  \
                   stet flag clear <target_id> [--species <sp>] [--mark <mark_kind>]\n  \
                   stet flag list [--target <id>] [--species <sp>] [--mark <mark_kind>] [--include-expired]"
            );
            Ok(())
        }
        "set" => {
            let target_id = rest
                .first()
                .ok_or("flag set requires <target_id> <promote|inhibit>")?
                .clone();
            let pol_raw = rest.get(1).ok_or("flag set requires <promote|inhibit>")?;
            let polarity = stet_vault::v8::FlagPolarity::parse(pol_raw).ok_or_else(|| {
                format!("unknown polarity `{pol_raw}` (expected promote|inhibit)")
            })?;
            let mut species = None;
            let mut mark_kind = None;
            let mut strength = None;
            let mut reason = None;
            let mut half_life_ms = None;
            let mut ttl_ms = None;
            let mut i = 2;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--species" => {
                        species = Some(rest.get(i + 1).ok_or("--species requires value")?.clone());
                        i += 2;
                    }
                    "--mark" => {
                        let v = rest.get(i + 1).ok_or("--mark requires value")?;
                        mark_kind = Some(
                            stet_vault::v8::FlagMarkKind::parse(v)
                                .ok_or_else(|| format!("unknown --mark `{v}`"))?,
                        );
                        i += 2;
                    }
                    "--strength" => {
                        let v = rest.get(i + 1).ok_or("--strength requires a number")?;
                        strength = Some(
                            v.parse::<f64>()
                                .map_err(|_| format!("invalid --strength `{v}`"))?,
                        );
                        i += 2;
                    }
                    "--reason" => {
                        reason = Some(rest.get(i + 1).ok_or("--reason requires text")?.clone());
                        i += 2;
                    }
                    "--half-life-hours" => {
                        let v = rest.get(i + 1).ok_or("--half-life-hours requires hours")?;
                        let h: f64 = v.parse().map_err(|_| format!("invalid hours `{v}`"))?;
                        half_life_ms = Some((h * 3_600_000.0).round() as i64);
                        i += 2;
                    }
                    "--ttl-hours" => {
                        let v = rest.get(i + 1).ok_or("--ttl-hours requires hours")?;
                        let h: f64 = v.parse().map_err(|_| format!("invalid hours `{v}`"))?;
                        ttl_ms = Some((h * 3_600_000.0).round() as i64);
                        i += 2;
                    }
                    other => return Err(format!("unknown flag set option `{other}`")),
                }
            }
            let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
            let req = stet_vault::v8::SetMemomeFlagRequest {
                target_id,
                species,
                mark_kind,
                polarity,
                strength,
                reason,
                half_life_ms,
                ttl_ms,
                source: Some(stet_vault::v8::FlagSource::Human),
            };
            let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
            let flag: stet_vault::v8::MemomeFlag =
                if let Some(res) = try_daemon_rpc(&cfg.socket_path, "set_memome_flag", req_json) {
                    res?
                } else {
                    let vault = open_configured_vault(&cfg)?;
                    let res = vault.set_memome_flag(req).map_err(|e| e.to_string());
                    let _ = vault.close();
                    res?
                };
            if json_out {
                emit_json(&flag)?;
            } else {
                println!(
                    "Flag set: {} [{} · {} · species={} · strength={:.2}]",
                    flag.target_id,
                    flag.mark_kind.as_str(),
                    flag.polarity.as_str(),
                    flag.species,
                    flag.strength
                );
            }
            Ok(())
        }
        "clear" => {
            let target_id = rest
                .first()
                .ok_or("flag clear requires <target_id>")?
                .clone();
            let mut species = None;
            let mut mark_kind = None;
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--species" => {
                        species = Some(rest.get(i + 1).ok_or("--species requires value")?.clone());
                        i += 2;
                    }
                    "--mark" => {
                        let v = rest.get(i + 1).ok_or("--mark requires value")?;
                        mark_kind = Some(
                            stet_vault::v8::FlagMarkKind::parse(v)
                                .ok_or_else(|| format!("unknown --mark `{v}`"))?,
                        );
                        i += 2;
                    }
                    other => return Err(format!("unknown flag clear option `{other}`")),
                }
            }
            let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
            let req = stet_vault::v8::ClearMemomeFlagRequest {
                target_id: target_id.clone(),
                species,
                mark_kind,
                source: None,
            };
            let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
            let deleted: usize = if let Some(res) =
                try_daemon_rpc::<Value>(&cfg.socket_path, "clear_memome_flag", req_json)
            {
                res?.get("deleted").and_then(Value::as_u64).unwrap_or(0) as usize
            } else {
                let vault = open_configured_vault(&cfg)?;
                let res = vault.clear_memome_flag(req).map_err(|e| e.to_string());
                let _ = vault.close();
                res?
            };
            if json_out {
                emit_json(&json!({ "target_id": target_id, "deleted": deleted }))?;
            } else {
                println!("Cleared {deleted} flag(s) on {target_id}");
            }
            Ok(())
        }
        "list" => {
            let mut req = stet_vault::v8::ListMemomeFlagsRequest::default();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--target" => {
                        req.target_id =
                            Some(rest.get(i + 1).ok_or("--target requires ID")?.clone());
                        i += 2;
                    }
                    "--species" => {
                        req.species =
                            Some(rest.get(i + 1).ok_or("--species requires value")?.clone());
                        i += 2;
                    }
                    "--mark" => {
                        let v = rest.get(i + 1).ok_or("--mark requires value")?;
                        req.mark_kind = Some(
                            stet_vault::v8::FlagMarkKind::parse(v)
                                .ok_or_else(|| format!("unknown --mark `{v}`"))?,
                        );
                        i += 2;
                    }
                    "--include-expired" => {
                        req.include_expired = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown flag list option `{other}`")),
                }
            }
            let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
            let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
            let flags: Vec<stet_vault::v8::MemomeFlag> = if let Some(res) =
                try_daemon_rpc(&cfg.socket_path, "list_memome_flags", req_json)
            {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let res = vault
                    .list_memome_flags(req, false)
                    .map_err(|e| e.to_string());
                let _ = vault.close();
                res?
            };
            if json_out {
                emit_json(&flags)?;
            } else if flags.is_empty() {
                println!("No active memome binding flags.");
            } else {
                for f in &flags {
                    println!(
                        "  {} [{} · {} · sp={} · src={} · str={:.2}] {}",
                        f.target_id,
                        f.mark_kind.as_str(),
                        f.polarity.as_str(),
                        f.species,
                        f.source.as_str(),
                        f.strength,
                        f.reason
                    );
                }
            }
            Ok(())
        }
        other => Err(format!("unknown `stet flag` subcommand `{other}`")),
    }
}

/// Returns `true` ONLY when a `resolve_inbox_item(by_finding)` daemon RPC error indicates that
/// the supplied identifier itself was not found as a finding node (`StoreError::PostNotFound(id)`
/// mapped by `daemon.rs` + `try_daemon_rpc` to `"not_found: post not found: <id>"`).
/// Validation (`invalid_params`), conflict (`edge_conflict`), missing secondary endpoints,
/// authorship, and transport errors must NOT retry as `arrow_id`.
fn should_retry_drone_resolve_as_arrow(err: &str, id: &str) -> bool {
    let trimmed_id = id.trim();
    !trimmed_id.is_empty()
        && err
            .strip_prefix("not_found:")
            .map(str::trim_start)
            .and_then(|msg| msg.strip_prefix("post not found:"))
            .map(str::trim)
            == Some(trimmed_id)
}

/// Returns `true` ONLY when a direct-vault `resolve_inbox_item(by_finding)` call failed with
/// `StoreError::PostNotFound` for the supplied identifier itself, allowing fallback to `by_arrow`
/// without swallowing `InvalidInput`, `EdgeConflict`, or any other `StoreError`.
fn should_retry_drone_resolve_store_error(err: &stet_vault::store::StoreError, id: &str) -> bool {
    let trimmed_id = id.trim();
    !trimmed_id.is_empty()
        && matches!(
            err,
            stet_vault::store::StoreError::PostNotFound(missing_id) if missing_id == trimmed_id
        )
}

pub(crate) fn run_drone_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "-h" | "--help" | "help" => {
            println!(
                "Usage:\n  \
                   stet drone list [--species <sp>] [--kind <logic_issue|unexplored_relation|graph_anomaly|forgotten_thread|chinese_gloss|custom>] [--anchor <id>] [--all] [--limit <N>]\n  \
                   stet drone <ack|dismiss> <finding_node_id_or_arrow_id>\n  \
                   stet drone promote <finding_node_id_or_arrow_id> [--label <name>]"
            );
            Ok(())
        }
        "list" => {
            let mut req = stet_vault::v8::ListSubconsciousInboxRequest::default();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--species" => {
                        req.species =
                            Some(rest.get(i + 1).ok_or("--species requires value")?.clone());
                        i += 2;
                    }
                    "--kind" => {
                        let v = rest.get(i + 1).ok_or("--kind requires value")?;
                        req.finding_kind = Some(
                            stet_vault::v8::FindingKind::parse(v)
                                .ok_or_else(|| format!("unknown --kind `{v}`"))?,
                        );
                        i += 2;
                    }
                    "--anchor" => {
                        req.anchor_id =
                            Some(rest.get(i + 1).ok_or("--anchor requires ID")?.clone());
                        i += 2;
                    }
                    "--all" => {
                        req.include_resolved = true;
                        i += 1;
                    }
                    "--limit" => {
                        let v = rest.get(i + 1).ok_or("--limit requires integer")?;
                        req.limit = Some(
                            v.parse::<usize>()
                                .map_err(|_| format!("invalid --limit `{v}`"))?,
                        );
                        i += 2;
                    }
                    other => return Err(format!("unknown drone list option `{other}`")),
                }
            }
            let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
            let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
            let inbox: stet_vault::v8::SubconsciousInboxResponse = if let Some(res) =
                try_daemon_rpc(&cfg.socket_path, "list_subconscious_inbox", req_json)
            {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let res = vault
                    .list_subconscious_inbox(req)
                    .map_err(|e| e.to_string());
                let _ = vault.close();
                res?
            };
            if json_out {
                emit_json(&inbox)?;
            } else {
                println!(
                    "Subconscious Drone Inbox: {} unread, {} surfaced (showing {})",
                    inbox.unread_count, inbox.surfaced_count, inbox.total_returned
                );
                for item in &inbox.items {
                    println!(
                        "  [{} · {} · eff={:.2} · {}] {}\n    finding={} anchor={} ({})",
                        item.species,
                        item.finding_kind.as_str(),
                        item.effective_salience,
                        item.inbox_state.as_str(),
                        item.summary,
                        item.finding_node_id,
                        item.anchor_id,
                        item.anchor_excerpt.as_deref().unwrap_or("")
                    );
                }
            }
            Ok(())
        }
        "ack" | "acknowledge" | "promote" | "dismiss" => {
            let action = stet_vault::v8::InboxAction::parse(sub)
                .ok_or_else(|| format!("unknown drone action `{sub}`"))?;
            let id = rest
                .first()
                .ok_or("drone resolve requires <finding_node_id_or_arrow_id>")?
                .clone();
            let mut theme_label: Option<String> = None;
            let mut i = 1usize;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--label" | "--rename" | "--theme-label" => {
                        if action != stet_vault::v8::InboxAction::Promote {
                            return Err(
                                "--label/--rename is only valid with `stet drone promote`".into()
                            );
                        }
                        let v = rest
                            .get(i + 1)
                            .ok_or_else(|| format!("{} requires a theme label", rest[i]))?;
                        theme_label = Some(v.clone());
                        i += 2;
                    }
                    other => return Err(format!("unknown drone {sub} option `{other}`")),
                }
            }
            let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
            let by_finding = stet_vault::v8::ResolveInboxItemRequest {
                arrow_id: None,
                finding_node_id: Some(id.clone()),
                action,
                promote_edge: None,
                inhibit_ttl_ms: None,
                theme_label: theme_label.clone(),
            };
            let by_arrow = stet_vault::v8::ResolveInboxItemRequest {
                arrow_id: Some(id.clone()),
                finding_node_id: None,
                action,
                promote_edge: None,
                inhibit_ttl_ms: None,
                theme_label,
            };
            let by_finding_json = serde_json::to_value(&by_finding).map_err(|e| e.to_string())?;
            let out: stet_vault::v8::ResolveInboxItemOutcome = if let Some(res) =
                try_daemon_rpc(&cfg.socket_path, "resolve_inbox_item", by_finding_json)
            {
                match res {
                    Ok(o) => o,
                    Err(err) if should_retry_drone_resolve_as_arrow(&err, &id) => {
                        let by_arrow_json =
                            serde_json::to_value(&by_arrow).map_err(|e| e.to_string())?;
                        try_daemon_rpc(&cfg.socket_path, "resolve_inbox_item", by_arrow_json)
                            .ok_or_else(|| "stet-vaultd socket closed".to_owned())??
                    }
                    Err(err) => return Err(err),
                }
            } else {
                let vault = open_configured_vault(&cfg)?;
                let try_finding = vault.resolve_inbox_item(by_finding);
                let res = match try_finding {
                    Ok(out) => Ok(out),
                    Err(err) if should_retry_drone_resolve_store_error(&err, &id) => {
                        vault.resolve_inbox_item(by_arrow)
                    }
                    Err(err) => Err(err),
                }
                .map_err(|e| e.to_string());
                let _ = vault.close();
                res?
            };
            if json_out {
                emit_json(&out)?;
            } else if let Some(meme_id) = out.promoted_meme_id.as_deref() {
                println!(
                    "Resolved finding {} via {} (promoted_meme={}, hasse_arrow={:?}, tagged_members={}, flags_planted={})",
                    out.finding_node_id,
                    out.action.as_str(),
                    meme_id,
                    out.promoted_arrow_id,
                    out.tagged_member_count.unwrap_or(0),
                    out.planted_flags.len()
                );
            } else {
                println!(
                    "Resolved finding {} via {} (arrows={}, promoted={:?}, flags_planted={})",
                    out.finding_node_id,
                    out.action.as_str(),
                    out.affected_arrows.len(),
                    out.promoted_arrow_id,
                    out.planted_flags.len()
                );
            }
            Ok(())
        }
        other => Err(format!("unknown `stet drone` subcommand `{other}`")),
    }
}

pub(crate) fn run_memosomes_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut req = stet_vault::v8::MemomeStrandsRequest::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: stet memosomes [--slice <solo|peer_slice>] [--include-singletons] [--limit <N>]"
                );
                return Ok(());
            }
            "--slice" => {
                req.slice_id = Some(args.get(i + 1).ok_or("--slice requires value")?.clone());
                i += 2;
            }
            "--include-singletons" => {
                req.include_singletons = true;
                i += 1;
            }
            "--limit" => {
                let v = args.get(i + 1).ok_or("--limit requires integer")?;
                req.limit_strands = Some(
                    v.parse::<usize>()
                        .map_err(|_| format!("invalid --limit `{v}`"))?,
                );
                i += 2;
            }
            other => return Err(format!("unknown memosomes flag `{other}`")),
        }
    }
    let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
    let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
    let report: stet_vault::v8::MemomeStrandsReport =
        if let Some(res) = try_daemon_rpc(&cfg.socket_path, "memome_hasse_strands", req_json) {
            res?
        } else {
            let vault = open_configured_vault(&cfg)?;
            let res = vault.memome_hasse_strands(req).map_err(|e| e.to_string());
            let _ = vault.close();
            res?
        };
    if json_out {
        emit_json(&report)?;
    } else {
        println!(
            "Memome Strands (`{}`): {} ({} strands, {} singletons, {} total #memes/motifs)",
            report.slice_id,
            if report.unified {
                "UNIFIED"
            } else {
                "MULTI-MEMOSOME"
            },
            report.strand_count,
            report.singleton_count,
            report.total_meme_and_motif_nodes
        );
        for s in &report.strands {
            println!(
                "  {} — {} nodes, depth {}, {} Hasse edges ({} redundant pruned), {} roots",
                s.strand_id,
                s.size,
                s.depth,
                s.hasse_edges.len(),
                s.redundant_edge_count,
                s.axiomatic_roots.len()
            );
            for n in s.nodes.iter().take(6) {
                println!("    [L{}] ({}) {}", n.depth_layer, n.kind, n.label);
            }
        }
    }
    Ok(())
}

pub(crate) fn run_arrow_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or("help");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "-h" | "--help" | "help" => {
            println!(
                "Usage:\n  \
                   stet arrow update <arrow_id> [--source <id>] [--target <id>] [--role <role>] [--type <type>] [--status <proposed|canon|pruned>] [--weight <f>] [--rationale <text>]\n  \
                   stet arrow delete <arrow_id> [--no-cascade]"
            );
            Ok(())
        }
        "update" => {
            let arrow_id = rest
                .first()
                .ok_or("arrow update requires <arrow_id>")?
                .clone();
            let mut req = stet_vault::v8::UpdateArrowRequest {
                arrow_id,
                ..Default::default()
            };
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--source" => {
                        req.source_id =
                            Some(rest.get(i + 1).ok_or("--source requires ID")?.clone());
                        i += 2;
                    }
                    "--target" => {
                        req.target_id =
                            Some(rest.get(i + 1).ok_or("--target requires ID")?.clone());
                        i += 2;
                    }
                    "--role" => {
                        let v = rest.get(i + 1).ok_or("--role requires value")?;
                        req.role = Some(
                            stet_vault::v8::ArrowRole::parse(v)
                                .ok_or_else(|| format!("unknown --role `{v}`"))?,
                        );
                        i += 2;
                    }
                    "--type" => {
                        let v = rest.get(i + 1).ok_or("--type requires value")?;
                        req.arrow_type = Some(
                            stet_vault::v8::ArrowType::parse(v)
                                .ok_or_else(|| format!("unknown --type `{v}`"))?,
                        );
                        i += 2;
                    }
                    "--status" => {
                        let v = rest.get(i + 1).ok_or("--status requires value")?;
                        req.status = Some(
                            stet_vault::v8::ArrowStatus::from_stored(v)
                                .map_err(|_| format!("unknown --status `{v}`"))?,
                        );
                        i += 2;
                    }
                    "--weight" => {
                        let v = rest.get(i + 1).ok_or("--weight requires float")?;
                        req.weight = Some(
                            v.parse::<f64>()
                                .map_err(|_| format!("invalid --weight `{v}`"))?,
                        );
                        i += 2;
                    }
                    "--rationale" => {
                        req.rationale =
                            Some(rest.get(i + 1).ok_or("--rationale requires text")?.clone());
                        i += 2;
                    }
                    other => return Err(format!("unknown arrow update flag `{other}`")),
                }
            }
            let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
            let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
            let arrow: stet_vault::v8::Arrow =
                if let Some(res) = try_daemon_rpc(&cfg.socket_path, "update_arrow", req_json) {
                    res?
                } else {
                    let vault = open_configured_vault(&cfg)?;
                    let res = vault.update_arrow(req).map_err(|e| e.to_string());
                    let _ = vault.close();
                    res?
                };
            if json_out {
                emit_json(&arrow)?;
            } else {
                println!(
                    "Updated arrow {} ({} --[{}.{}]--> {}, status={}, weight={:.2})",
                    arrow.id,
                    arrow.source_id,
                    arrow.role.as_str(),
                    arrow.arrow_type.as_str(),
                    arrow.target_id,
                    arrow.status.as_str(),
                    arrow.weight
                );
            }
            Ok(())
        }
        "delete" => {
            let arrow_id = rest
                .first()
                .ok_or("arrow delete requires <arrow_id>")?
                .clone();
            let cascade = !rest.iter().any(|a| a == "--no-cascade");
            let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
            let req = stet_vault::v8::DeleteArrowRequest {
                arrow_id,
                actor_pubkey: None,
                cascade_meta_arrows: Some(cascade),
            };
            let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
            let out: stet_vault::v8::DeleteArrowOutcome =
                if let Some(res) = try_daemon_rpc(&cfg.socket_path, "delete_arrow", req_json) {
                    res?
                } else {
                    let vault = open_configured_vault(&cfg)?;
                    let res = vault.delete_arrow(req).map_err(|e| e.to_string());
                    let _ = vault.close();
                    res?
                };
            if json_out {
                emit_json(&out)?;
            } else {
                println!(
                    "Deleted {} arrow(s), {} witness(es), ratcheted {} vault_only node(s)",
                    out.deleted_arrow_ids.len(),
                    out.deleted_witness_count,
                    out.ratcheted_vault_only_nodes.len()
                );
            }
            Ok(())
        }
        other => Err(format!("unknown `stet arrow` subcommand `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stet_vault::store::StoreError;
    use stet_vault::v8::daemon::RpcError;

    fn format_rpc_error(err: StoreError) -> String {
        let rpc = RpcError::from(err);
        format!("{}: {}", rpc.code, rpc.message)
    }

    #[test]
    fn drone_rpc_retry_only_for_matching_post_not_found() {
        let missing_finding = format_rpc_error(StoreError::PostNotFound("arrow_123".into()));
        assert!(should_retry_drone_resolve_as_arrow(
            &missing_finding,
            "arrow_123"
        ));
        assert!(should_retry_drone_resolve_as_arrow(
            &missing_finding,
            "  arrow_123  "
        ));

        // Missing secondary endpoint during promotion must NOT retry as arrow_id.
        let missing_other = format_rpc_error(StoreError::PostNotFound("missing_endpoint".into()));
        assert!(!should_retry_drone_resolve_as_arrow(
            &missing_other,
            "finding_1"
        ));

        // Other `not_found` errors (edge/actor) must NOT retry.
        let missing_edge = format_rpc_error(StoreError::EdgeNotFound("arrow_123".into()));
        assert!(!should_retry_drone_resolve_as_arrow(
            &missing_edge,
            "arrow_123"
        ));
        let missing_actor = format_rpc_error(StoreError::ActorNotFound("arrow_123".into()));
        assert!(!should_retry_drone_resolve_as_arrow(
            &missing_actor,
            "arrow_123"
        ));

        // Validation (`invalid_params`), conflict (`edge_conflict`), authorship, and transport errors
        // must propagate directly without retrying.
        let invalid = format_rpc_error(StoreError::InvalidInput(
            "invalid or excluded theme label `the`".into(),
        ));
        assert!(!should_retry_drone_resolve_as_arrow(&invalid, "finding_1"));

        let conflict = format_rpc_error(StoreError::EdgeConflict("duplicate edge".into()));
        assert!(!should_retry_drone_resolve_as_arrow(&conflict, "finding_1"));

        assert!(!should_retry_drone_resolve_as_arrow(
            "conflict: already resolved",
            "finding_1"
        ));
        assert!(!should_retry_drone_resolve_as_arrow(
            "authorship_forbidden: bot cannot promote",
            "finding_1"
        ));
        assert!(!should_retry_drone_resolve_as_arrow(
            "read daemon rpc `resolve_inbox_item` response: unexpected eof",
            "finding_1"
        ));
        assert!(!should_retry_drone_resolve_as_arrow(
            "not_found: post not found: ",
            "   "
        ));
    }

    #[test]
    fn drone_direct_store_retry_only_for_matching_post_not_found() {
        assert!(should_retry_drone_resolve_store_error(
            &StoreError::PostNotFound("arrow_123".into()),
            "arrow_123"
        ));
        assert!(should_retry_drone_resolve_store_error(
            &StoreError::PostNotFound("arrow_123".into()),
            " arrow_123 "
        ));
        assert!(!should_retry_drone_resolve_store_error(
            &StoreError::PostNotFound("other_node".into()),
            "finding_1"
        ));
        assert!(!should_retry_drone_resolve_store_error(
            &StoreError::InvalidInput("invalid or excluded theme label".into()),
            "finding_1"
        ));
        assert!(!should_retry_drone_resolve_store_error(
            &StoreError::EdgeConflict("duplicate edge".into()),
            "finding_1"
        ));
        assert!(!should_retry_drone_resolve_store_error(
            &StoreError::EdgeNotFound("arrow_123".into()),
            "arrow_123"
        ));
        assert!(!should_retry_drone_resolve_store_error(
            &StoreError::PostNotFound(String::new()),
            "   "
        ));
    }

    #[test]
    fn drone_rejects_label_flags_for_non_promote_actions() {
        for action in ["ack", "acknowledge", "dismiss"] {
            for flag in ["--label", "--rename", "--theme-label"] {
                let args = vec![
                    action.to_owned(),
                    "finding_1".to_owned(),
                    flag.to_owned(),
                    "custom theme".to_owned(),
                ];
                let err = run_drone_cmd(None, false, &args)
                    .expect_err("non-promote action must reject label flags");
                assert_eq!(
                    err,
                    "--label/--rename is only valid with `stet drone promote`"
                );

                // Even without a trailing value, non-promote actions reject the flag immediately.
                let missing_val_args =
                    vec![action.to_owned(), "finding_1".to_owned(), flag.to_owned()];
                let err = run_drone_cmd(None, false, &missing_val_args)
                    .expect_err("non-promote action must reject bare label flag");
                assert_eq!(
                    err,
                    "--label/--rename is only valid with `stet drone promote`"
                );
            }
        }
    }
}
