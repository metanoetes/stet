//! `stet export` and `stet import` — `.stet.jsonl`, NIP-01 Nostr events, and Living Credo wire I/O.

use std::path::{Path, PathBuf};

use serde_json::json;
use stet_vault::v8::census::{CredoFormat, LivingCredo};
use stet_vault::v8::daemon::{open_configured_vault, resolve_vault_runtime_config};
use stet_vault::v8::nostr::{nostr_to_wire, NostrEvent, RelayServerFrame};
use stet_vault::v8::protocol::{ExportJsonlOutcome, PeerImportReport};
use stet_vault::v8::signing::canonicalize_jcs;

use crate::{emit_json, read_path_or_stdin, try_daemon_rpc, write_out_or_print};

fn parse_nostr_stream_to_jsonl(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let events: Vec<NostrEvent> = if trimmed.starts_with('[') {
        if let Ok(list) = serde_json::from_str::<Vec<NostrEvent>>(trimmed) {
            list
        } else if let Ok(RelayServerFrame::Event { event, .. }) =
            RelayServerFrame::from_json(trimmed)
        {
            vec![event]
        } else {
            return Err("invalid Nostr JSON array or relay EVENT frame".into());
        }
    } else {
        let mut items = Vec::new();
        for (idx, line) in trimmed.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') {
                match RelayServerFrame::from_json(line) {
                    Ok(RelayServerFrame::Event { event, .. }) => items.push(event),
                    Ok(_) => continue,
                    Err(e) => return Err(format!("invalid Nostr frame at line {}: {e}", idx + 1)),
                }
            } else {
                let ev: NostrEvent = serde_json::from_str(line)
                    .map_err(|e| format!("invalid Nostr event at line {}: {e}", idx + 1))?;
                items.push(ev);
            }
        }
        items
    };

    let mut jsonl = String::new();
    for ev in &events {
        let envelope = nostr_to_wire(ev).map_err(|e| e.to_string())?;
        jsonl.push_str(&canonicalize_jcs(&envelope));
        jsonl.push('\n');
    }
    Ok(jsonl)
}

pub(crate) fn run_export_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut format = "jsonl".to_owned();
    let mut include_staged = false;
    let mut include_obfuscated_ghosts = false;
    let mut out_path: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: stet export [--format <jsonl|nostr|credo-md|credo-html>] \
                     [--include-staged] [--include-obfuscated-ghosts] [--out <path>]"
                );
                return Ok(());
            }
            "--format" => {
                let v = args.get(i + 1).ok_or("--format requires a value")?;
                format = v.trim().to_ascii_lowercase();
                i += 2;
            }
            "--include-staged" => {
                include_staged = true;
                i += 1;
            }
            "--include-obfuscated-ghosts" => {
                include_obfuscated_ghosts = true;
                i += 1;
            }
            "--out" => {
                let v = args.get(i + 1).ok_or("--out requires a path")?;
                out_path = Some(PathBuf::from(v));
                i += 2;
            }
            other => return Err(format!("unknown export flag `{other}`")),
        }
    }

    let cfg = resolve_vault_runtime_config(vault_override, None, true)?;

    match format.as_str() {
        "jsonl" => {
            let bundle: ExportJsonlOutcome = if let Some(res) = try_daemon_rpc(
                &cfg.socket_path,
                "export_jsonl",
                json!({
                    "include_staged": include_staged,
                    "include_obfuscated_ghosts": include_obfuscated_ghosts,
                }),
            ) {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let out = vault
                    .export_jsonl_full(include_staged, include_obfuscated_ghosts)
                    .map_err(|e| e.to_string())?;
                let _ = vault.close();
                out
            };
            if let Some(p) = &out_path {
                write_out_or_print(Some(p), &bundle.jsonl)?;
                if json_out {
                    emit_json(
                        &json!({"record_count": bundle.record_count, "out": p.display().to_string()}),
                    )?;
                }
            } else if json_out {
                emit_json(&bundle)?;
            } else {
                write_out_or_print(None, &bundle.jsonl)?;
            }
            Ok(())
        }
        "nostr" => {
            let events: Vec<NostrEvent> = if let Some(res) = try_daemon_rpc(
                &cfg.socket_path,
                "export_nostr",
                json!({ "include_staged": include_staged }),
            ) {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let out = vault
                    .export_nostr_events(include_staged)
                    .map_err(|e| e.to_string())?;
                let _ = vault.close();
                out
            };
            let serialized = format!(
                "{}\n",
                serde_json::to_string_pretty(&events).map_err(|e| e.to_string())?
            );
            if let Some(p) = &out_path {
                write_out_or_print(Some(p), &serialized)?;
                if json_out {
                    emit_json(
                        &json!({"event_count": events.len(), "out": p.display().to_string()}),
                    )?;
                }
            } else {
                write_out_or_print(None, &serialized)?;
            }
            Ok(())
        }
        "credo-md" | "markdown" => {
            let credo: LivingCredo = if let Some(res) = try_daemon_rpc(
                &cfg.socket_path,
                "render_credo",
                json!({
                    "format": CredoFormat::Markdown,
                    "include_staged": include_staged,
                }),
            ) {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let out = vault
                    .render_living_credo(CredoFormat::Markdown, include_staged)
                    .map_err(|e| e.to_string())?;
                let _ = vault.close();
                out
            };
            if let Some(p) = &out_path {
                write_out_or_print(Some(p), &credo.content)?;
            } else if json_out {
                emit_json(&credo)?;
            } else {
                write_out_or_print(None, &credo.content)?;
            }
            Ok(())
        }
        "credo-html" | "html" => {
            let credo: LivingCredo = if let Some(res) = try_daemon_rpc(
                &cfg.socket_path,
                "render_credo",
                json!({
                    "format": CredoFormat::Html,
                    "include_staged": include_staged,
                }),
            ) {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let out = vault
                    .render_living_credo(CredoFormat::Html, include_staged)
                    .map_err(|e| e.to_string())?;
                let _ = vault.close();
                out
            };
            if let Some(p) = &out_path {
                write_out_or_print(Some(p), &credo.content)?;
            } else if json_out {
                emit_json(&credo)?;
            } else {
                write_out_or_print(None, &credo.content)?;
            }
            Ok(())
        }
        other => Err(format!(
            "unknown export --format `{other}` (expected jsonl|nostr|credo-md|credo-html)"
        )),
    }
}

pub(crate) fn run_import_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut slice_id = String::from("peer");
    let mut format: Option<String> = None;
    let mut source: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: stet import <peer.stet.jsonl | -> [--slice <slice_id>] [--format <jsonl|nostr>]"
                );
                return Ok(());
            }
            "--slice" => {
                let v = args.get(i + 1).ok_or("--slice requires a slice_id")?;
                slice_id = v.clone();
                i += 2;
            }
            "--format" => {
                let v = args.get(i + 1).ok_or("--format requires jsonl|nostr")?;
                format = Some(v.trim().to_ascii_lowercase());
                i += 2;
            }
            arg if arg.starts_with("--") => {
                return Err(format!("unknown import flag `{arg}`"));
            }
            pos => {
                if source.is_some() {
                    return Err(format!("unexpected extra argument `{pos}`"));
                }
                source = Some(pos.to_owned());
                i += 1;
            }
        }
    }

    let target = source.unwrap_or_else(|| "-".to_owned());
    let raw = read_path_or_stdin(&target)?;
    let is_nostr = match format.as_deref() {
        Some("nostr") => true,
        Some("jsonl") => false,
        Some(other) => {
            return Err(format!(
                "unknown import --format `{other}` (expected jsonl|nostr)"
            ))
        }
        None => raw.trim_start().starts_with('['),
    };

    let jsonl = if is_nostr {
        parse_nostr_stream_to_jsonl(&raw)?
    } else {
        raw
    };

    let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
    let report: PeerImportReport = if let Some(res) = try_daemon_rpc(
        &cfg.socket_path,
        "import_peer_jsonl",
        json!({
            "slice_id": slice_id,
            "jsonl": jsonl,
        }),
    ) {
        res?
    } else {
        let vault = open_configured_vault(&cfg)?;
        let rep = vault
            .import_peer_jsonl(&slice_id, &jsonl)
            .map_err(|e| e.to_string())?;
        vault.close().map_err(|e| e.to_string())?;
        rep
    };

    if json_out {
        emit_json(&report)?;
    } else {
        println!(
            "Imported slice `{}` — +{} delegations, +{} nodes, +{} arrows, +{} attestations ({} duplicates skipped)",
            report.slice_id,
            report.imported_delegations,
            report.imported_nodes,
            report.imported_arrows,
            report.imported_attestations,
            report.skipped_duplicates
        );
    }
    Ok(())
}
