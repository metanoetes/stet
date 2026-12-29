//! `stet` — the unified Stet Protocol Engine CLI (`stet/v1`).
//!
//! Subcommands:
//! - `stet daemon`   : Own the SQLCipher vault, root seed, and owner-only IPC socket (`vault.sock`)
//! - `stet mcp`      : Zero-key stdio MCP server talking only to `vault.sock`
//! - `stet ingest`   : Deterministic turn, Markdown, and text ingestion
//! - `stet census`   : 30-prompt *Genesis Census v1* onboarding, Living Credo, and peer diff
//! - `stet export`   : Export verified `.stet.jsonl`, NIP-01 Nostr events, or Living Credo
//! - `stet import`   : Verify and import `.stet.jsonl` or NIP-01 Nostr events under a peer slice
//! - `stet setup`    : One-command MCP host configuration (`claude-code`, `cursor`, `antigravity`, `codex`, `dsh`)
//! - `stet serve`    : Standalone localhost web studio & `/api/stet-v8` HTTP host

mod cjk;
#[cfg(feature = "code")]
mod code;
mod ingest;
mod project;
mod sensor;
mod serve;
mod setup;
mod wrap;

use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};

use ingest::{
    execute_ingest, execute_ingest_preparsed_turns, preflight_hook_turns_from_stdin, IngestFormat,
    IngestOptions, PromptBackfillSource,
};
use serve::{run_serve, ServeOptions};
use setup::{execute_setup_with_options, McpHost, SetupOptions};
use stet_vault::store::Key;
use stet_vault::v8::census::{
    diff_census_jsonl, find_census_prompt, CensusAnswerMode, CensusAnswerOutcome,
    CensusAnswerRequest, CensusDiffReport, CensusPreference, CensusState, CredoFormat, LivingCredo,
};
use stet_vault::v8::daemon::{
    open_configured_vault, resolve_vault_runtime_config, run_with_cli_args,
};
use stet_vault::v8::nostr::{nostr_to_wire, NostrEvent, RelayServerFrame};
use stet_vault::v8::privacy::{
    keychain_status_for_key_file, restore_encrypted_snapshot, unwrap_key_file_from_macos_keychain,
    wrap_key_file_in_macos_keychain, BackupVaultOutcome, BackupVaultRequest,
};
use stet_vault::v8::protocol::{ExportJsonlOutcome, PeerImportReport};
use stet_vault::v8::signing::canonicalize_jcs;
use stet_vault::v8::{
    CanonizeStanceRequest, CompileOntologyOutcome, CompileStancesOutcome, CompileStancesRequest,
    CompileThemesOutcome, CompileThemesRequest, DensifyGraphOutcome, DensifyGraphRequest,
    ListProposedStancesRequest, ListProposedStancesResponse, ProposedStanceItem,
    PruneStanceOutcome, PruneStanceRequest, ReclassifyStanceOutcome, ReclassifyStanceRequest,
    Visibility,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn print_top_help() {
    println!(
        "stet {VERSION} — Stet Protocol Engine (stet-core/v1 + stet-trace/v1)\n\n\
         USAGE:\n  \
           stet [--vault <path>] [--json] <SUBCOMMAND> [OPTIONS]\n\n\
         SUBCOMMANDS:\n  \
           daemon    Start the encrypted SQLCipher vault daemon over vault.sock\n  \
           mcp       Start the zero-key stdio MCP gatekeeper\n  \
           models    Inspect or configure role-based model routing (gate, compile, audit, draft, embed)\n  \
           ingest    Ingest agent turns, Markdown/Mermaid Credo, Hermes/Antigravity prompts, or --source gstack\n  \
           project   Manage Plane 2 project/engineering memory (init, record, brief, list, export-md, promote, demote)\n  \
           code      Plane 3 disposable code intelligence (daemon, sync, status, prune, search, def, refs, callers, callees, blast, context, embed, import-scip)\n  \
           sensor    Run portable privacy-first prompt keystroke-timing sensor (macOS or --backend stdin)\n  \
           wrap      Zero-permission POSIX PTY wrapper for CLI agents (hermes, claude, codex, gemini)\n  \
           compile   Run headless L2.5 self-wiring, --embed, --densify, --stances, --themes, --llm / --synthesize-memes, and --align sleep\n  \
           analyze   Decompose a single essay into a Thesis -> Premises -> Evidence -> Objections argument graph\n  \
           doctor    Run deterministic full-graph invariant health audit (and safe --fix repairs)\n  \
           crawl     Run epigenetic Markov crawlers (pioneer, logician, chiasma, repair, eraser, all)\n  \
           flag      Set, clear, or inspect chromatin promote/inhibit/insulator/poised binding flags\n  \
           drone     Inspect and resolve unread subconscious crawler findings (list, ack, promote, dismiss)\n  \
           stances   List, interactively review, canonize, prune, or reclassify proposed stance arrows\n  \
           memosomes Decompose solo or peer slice into empirical memosomes & Hasse-diagram DAGs\n  \
           arrow     Mutate or delete edges directly (nodes remain immutable)\n  \
           census    Seed, answer, render Living Credo, and diff Genesis Census v1\n  \
           export    Export verified .stet.jsonl, Nostr NIP-01 events, or Living Credo\n  \
           import    Verify and import a peer .stet.jsonl or Nostr event stream\n  \
           backup    Create a verified, encrypted SQLCipher vault snapshot + manifest\n  \
           restore   Verify and atomically restore an encrypted SQLCipher vault snapshot\n  \
           keychain  Wrap, unwrap, or inspect macOS Keychain storage for vault.key\n  \
           setup     Register `stet mcp` for Claude Code, Cursor, Antigravity, Codex, or DSH\n  \
           serve     Launch the standalone localhost web studio and /api/stet-v8 server\n\n\
         GLOBAL FLAGS:\n  \
           --vault <path>    Path to vault.db or vault directory (default: ~/.stet/vault.db)\n  \
           --json            Emit machine-readable JSON on stdout\n  \
           -h, --help        Print help information\n  \
           -V, --version     Print version"
    );
}

fn emit_json<T: Serialize>(value: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    println!("{text}");
    Ok(())
}

/// Route a CLI operation over an already-running `stet-vaultd` `vault.sock` whenever live (`T2`).
/// Returns `None` ONLY when `socket_path` is absent or refuses connection (offline fallback), and
/// `Some(Err(..))` for any live daemon RPC or protocol error so failures never silently split-brain.
#[cfg(unix)]
fn try_daemon_rpc_with_timeout<T: DeserializeOwned>(
    socket_path: &Path,
    method: &str,
    params: Value,
    read_timeout: Option<Duration>,
) -> Option<Result<T, String>> {
    if !socket_path.exists() {
        return None;
    }
    let mut stream = UnixStream::connect(socket_path).ok()?;
    let _ = stream.set_read_timeout(read_timeout);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));

    let req = json!({
        "id": 1,
        "method": method,
        "params": params,
    });
    let mut wire = match serde_json::to_string(&req) {
        Ok(s) => s,
        Err(e) => return Some(Err(format!("encode daemon rpc `{method}`: {e}"))),
    };
    wire.push('\n');
    if let Err(e) = stream
        .write_all(wire.as_bytes())
        .and_then(|_| stream.flush())
    {
        return Some(Err(format!("write daemon rpc `{method}`: {e}")));
    }

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if let Err(e) = reader.read_line(&mut line) {
        return Some(Err(format!("read daemon rpc `{method}` response: {e}")));
    }
    let resp: Value = match serde_json::from_str(line.trim()) {
        Ok(v) => v,
        Err(e) => return Some(Err(format!("parse daemon rpc `{method}` response: {e}"))),
    };
    if resp.get("ok").and_then(Value::as_bool) != Some(true) {
        let code = resp
            .pointer("/error/code")
            .and_then(Value::as_str)
            .unwrap_or("daemon_error");
        let msg = resp
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("daemon RPC failed");
        return Some(Err(format!("{code}: {msg}")));
    }
    let val = resp.get("value").cloned().unwrap_or(Value::Null);
    match serde_json::from_value::<T>(val) {
        Ok(parsed) => Some(Ok(parsed)),
        Err(e) => Some(Err(format!("decode daemon rpc `{method}` value: {e}"))),
    }
}

#[cfg(not(unix))]
fn try_daemon_rpc_with_timeout<T: DeserializeOwned>(
    _socket_path: &Path,
    _method: &str,
    _params: Value,
    _read_timeout: Option<Duration>,
) -> Option<Result<T, String>> {
    None
}

fn try_daemon_rpc<T: DeserializeOwned>(
    socket_path: &Path,
    method: &str,
    params: Value,
) -> Option<Result<T, String>> {
    try_daemon_rpc_with_timeout(socket_path, method, params, Some(Duration::from_secs(120)))
}

fn read_path_or_stdin(path_or_dash: &str) -> Result<String, String> {
    if path_or_dash == "-" {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("failed reading stdin: {e}"))?;
        Ok(buf)
    } else {
        fs::read_to_string(path_or_dash)
            .map_err(|e| format!("failed reading `{path_or_dash}`: {e}"))
    }
}

fn write_out_or_print(out_path: Option<&Path>, content: &str) -> Result<(), String> {
    if let Some(path) = out_path {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create directory {}: {e}", parent.display()))?;
            }
        }
        fs::write(path, content).map_err(|e| format!("failed writing {}: {e}", path.display()))?;
    } else {
        print!("{content}");
        if !content.is_empty() && !content.ends_with('\n') {
            println!();
        }
    }
    Ok(())
}

fn parse_visibility(raw: &str) -> Result<Visibility, String> {
    Visibility::parse(raw.trim()).ok_or_else(|| {
        format!("unknown visibility `{raw}` (expected public|staged|obfuscated|vault_only)")
    })
}

fn resolve_prompt_and_option(
    prompt_selector: &str,
    option_selector: Option<&str>,
) -> Result<(String, Option<String>), String> {
    let spec = find_census_prompt(prompt_selector).ok_or_else(|| {
        format!(
            "unknown Genesis Census prompt `{}` (pass 1..30, T1.01..T3.10, or a JCS prompt ID)",
            prompt_selector.trim()
        )
    })?;

    let resolved_opt = match option_selector {
        None => None,
        Some(sel) => {
            let s = sel.trim();
            if let Some(found) = spec.options.iter().find(|o| {
                o.option_id == s || o.key.eq_ignore_ascii_case(s) || o.label.eq_ignore_ascii_case(s)
            }) {
                Some(found.option_id.clone())
            } else {
                Some(s.to_owned())
            }
        }
    };
    Ok((spec.prompt_id.clone(), resolved_opt))
}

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

fn run_ingest_cmd(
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
    // and empty payloads exit in <1 ms with `{}`.
    let preparsed_hook = if hook_mode
        && source_kind.is_none()
        && matches!(format, None | Some(IngestFormat::Turns))
        && matches!(positional.as_deref(), None | Some("-"))
    {
        match preflight_hook_turns_from_stdin(source_ref.as_deref())? {
            None => {
                println!("{{}}");
                return Ok(());
            }
            Some(preparsed) => Some(preparsed),
        }
    } else {
        None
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
        // Strict protojson / Hermes shell-hook no-op response on stdout.
        println!("{{}}");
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

fn run_census_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };

    match sub {
        "-h" | "--help" | "help" => {
            println!(
                "Usage: stet census <SUBCOMMAND>\n\n\
                 SUBCOMMANDS:\n  \
                   seed                                              Seed Genesis Census v1 (30 prompts)\n  \
                   status | list [--tier <1|2|3>]                    Show Census progress and prompts\n  \
                   vote <prompt_1..30_or_code> <A|B|opt_id> [--reject] [--visibility <vis>]\n  \
                   state <prompt_1..30_or_code> <text> [--visibility <vis>] [--supersedes <node_id>]\n  \
                   fork <prompt_1..30_or_code> <text> [--visibility <vis>]\n  \
                   credo [--format <markdown|html|jsonl>] [--include-staged] [--out <path>]\n  \
                   diff <peer.stet.jsonl | -> [--include-staged]"
            );
            Ok(())
        }
        "seed" => {
            let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
            let state: CensusState =
                if let Some(res) = try_daemon_rpc(&cfg.socket_path, "seed_census", json!({})) {
                    res?
                } else {
                    let vault = open_configured_vault(&cfg)?;
                    let st = vault.seed_genesis_census().map_err(|e| e.to_string())?;
                    vault.close().map_err(|e| e.to_string())?;
                    st
                };
            if json_out {
                emit_json(&state)?;
            } else {
                println!(
                    "Seeded {} ({}) — {}/{} prompts answered",
                    state.title, state.census_id, state.answered_count, state.total_prompts
                );
            }
            Ok(())
        }
        "status" | "list" => {
            let mut tier_filter: Option<u8> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--tier" => {
                        let v = rest.get(i + 1).ok_or("--tier requires 1, 2, or 3")?;
                        let t: u8 = v.parse().map_err(|_| "tier must be 1, 2, or 3")?;
                        if !(1..=3).contains(&t) {
                            return Err("tier must be 1, 2, or 3".into());
                        }
                        tier_filter = Some(t);
                        i += 2;
                    }
                    "-h" | "--help" => {
                        println!("Usage: stet census {sub} [--tier <1|2|3>]");
                        return Ok(());
                    }
                    other => return Err(format!("unknown census {sub} option `{other}`")),
                }
            }
            let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
            let mut state: CensusState =
                if let Some(res) = try_daemon_rpc(&cfg.socket_path, "census_state", json!({})) {
                    res?
                } else {
                    let vault = open_configured_vault(&cfg)?;
                    let st = vault.census_state().map_err(|e| e.to_string())?;
                    vault.close().map_err(|e| e.to_string())?;
                    st
                };
            if let Some(t) = tier_filter {
                state.prompts.retain(|p| p.tier == t);
            }
            if json_out {
                emit_json(&state)?;
            } else {
                println!(
                    "{} (seeded: {}) — {}/{} prompts answered",
                    state.title, state.seeded, state.answered_count, state.total_prompts
                );
                if sub == "list" || tier_filter.is_some() {
                    for p in &state.prompts {
                        let done = !p.user_votes.is_empty()
                            || !p.user_statements.is_empty()
                            || !p.user_forks.is_empty();
                        println!(
                            "\n[{}] {} (Tier {} · {}) {}",
                            if done { "x" } else { " " },
                            p.code,
                            p.tier,
                            p.default_visibility,
                            p.question
                        );
                        for opt in &p.options {
                            println!("    {}: {}", opt.label, opt.text);
                        }
                    }
                }
            }
            Ok(())
        }
        "vote" => {
            let mut reject = false;
            let mut visibility: Option<Visibility> = None;
            let mut supersedes: Option<String> = None;
            let mut positionals = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "-h" | "--help" => {
                        println!("Usage: stet census vote <prompt_1..30_or_code> <A|B|option_id> [--reject] [--visibility <vis>] [--supersedes <node_id>]");
                        return Ok(());
                    }
                    "--reject" => {
                        reject = true;
                        i += 1;
                    }
                    "--visibility" => {
                        let v = rest.get(i + 1).ok_or("--visibility requires a value")?;
                        visibility = Some(parse_visibility(v)?);
                        i += 2;
                    }
                    "--supersedes" => {
                        let v = rest.get(i + 1).ok_or("--supersedes requires a node_id")?;
                        supersedes = Some(v.clone());
                        i += 2;
                    }
                    arg if arg.starts_with("--") => {
                        return Err(format!("unknown census vote flag `{arg}`"))
                    }
                    pos => {
                        positionals.push(pos.to_owned());
                        i += 1;
                    }
                }
            }
            if positionals.len() != 2 {
                return Err(
                    "census vote requires <prompt_id_or_1_to_30> and <option_id_or_A_B>".into(),
                );
            }
            let (prompt_id, target_id) =
                resolve_prompt_and_option(&positionals[0], Some(&positionals[1]))?;
            let preference = if reject {
                CensusPreference::Rejects
            } else {
                CensusPreference::Prefers
            };
            let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
            let outcome: CensusAnswerOutcome = if let Some(res) = try_daemon_rpc(
                &cfg.socket_path,
                "answer_census",
                json!({
                    "prompt_id": prompt_id,
                    "mode": CensusAnswerMode::Vote,
                    "target_id": target_id,
                    "preference": preference,
                    "visibility": visibility,
                    "supersedes_node_id": supersedes,
                }),
            ) {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let out = vault
                    .answer_census(CensusAnswerRequest {
                        prompt_id,
                        mode: CensusAnswerMode::Vote,
                        target_id,
                        preference: Some(preference),
                        content: None,
                        visibility,
                        supersedes_node_id: supersedes,
                        trace: None,
                    })
                    .map_err(|e| e.to_string())?;
                vault.close().map_err(|e| e.to_string())?;
                out
            };
            if json_out {
                emit_json(&outcome)?;
            } else {
                println!(
                    "Recorded {} vote on {} ({}) -> {} (node {}, visibility {})",
                    preference.as_str(),
                    outcome.code,
                    outcome.prompt_id,
                    outcome.arrow.target_id,
                    outcome.node.id,
                    outcome.node.visibility
                );
            }
            Ok(())
        }
        "state" | "fork" => {
            let mode = if sub == "fork" {
                CensusAnswerMode::Fork
            } else {
                CensusAnswerMode::State
            };
            let mut visibility: Option<Visibility> = None;
            let mut supersedes: Option<String> = None;
            let mut target_sel: Option<String> = None;
            let mut positionals = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "-h" | "--help" => {
                        println!("Usage: stet census {sub} <prompt_1..30_or_code> <text> [--visibility <vis>] [--supersedes <node_id>]");
                        return Ok(());
                    }
                    "--visibility" => {
                        let v = rest.get(i + 1).ok_or("--visibility requires a value")?;
                        visibility = Some(parse_visibility(v)?);
                        i += 2;
                    }
                    "--supersedes" => {
                        let v = rest.get(i + 1).ok_or("--supersedes requires a node_id")?;
                        supersedes = Some(v.clone());
                        i += 2;
                    }
                    "--target" => {
                        let v = rest.get(i + 1).ok_or("--target requires an id or A|B")?;
                        target_sel = Some(v.clone());
                        i += 2;
                    }
                    arg if arg.starts_with("--") => {
                        return Err(format!("unknown census {sub} flag `{arg}`"))
                    }
                    pos => {
                        positionals.push(pos.to_owned());
                        i += 1;
                    }
                }
            }
            if positionals.len() < 2 {
                return Err(format!(
                    "census {sub} requires <prompt_id_or_1_to_30> and <text>"
                ));
            }
            let (prompt_id, target_id) =
                resolve_prompt_and_option(&positionals[0], target_sel.as_deref())?;
            let text = positionals[1..].join(" ");
            let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
            let outcome: CensusAnswerOutcome = if let Some(res) = try_daemon_rpc(
                &cfg.socket_path,
                "answer_census",
                json!({
                    "prompt_id": prompt_id,
                    "mode": mode,
                    "target_id": target_id,
                    "content": text,
                    "visibility": visibility,
                    "supersedes_node_id": supersedes,
                }),
            ) {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let out = vault
                    .answer_census(CensusAnswerRequest {
                        prompt_id,
                        mode,
                        target_id,
                        preference: None,
                        content: Some(text),
                        visibility,
                        supersedes_node_id: supersedes,
                        trace: None,
                    })
                    .map_err(|e| e.to_string())?;
                vault.close().map_err(|e| e.to_string())?;
                out
            };
            if json_out {
                emit_json(&outcome)?;
            } else {
                println!(
                    "Recorded {} on {} (node {}, visibility {})",
                    mode.as_str(),
                    outcome.code,
                    outcome.node.id,
                    outcome.node.visibility
                );
            }
            Ok(())
        }
        "credo" => {
            let mut format = CredoFormat::Markdown;
            let mut include_staged = false;
            let mut out_path: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "-h" | "--help" => {
                        println!("Usage: stet census credo [--format <markdown|html|jsonl>] [--include-staged] [--out <path>]");
                        return Ok(());
                    }
                    "--format" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or("--format requires markdown|html|jsonl")?;
                        format = CredoFormat::parse(v.trim()).ok_or_else(|| {
                            format!("unknown credo format `{v}` (expected markdown|html|jsonl)")
                        })?;
                        i += 2;
                    }
                    "--include-staged" => {
                        include_staged = true;
                        i += 1;
                    }
                    "--out" => {
                        let v = rest.get(i + 1).ok_or("--out requires a path")?;
                        out_path = Some(PathBuf::from(v));
                        i += 2;
                    }
                    other => return Err(format!("unknown census credo flag `{other}`")),
                }
            }
            let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
            let credo: LivingCredo = if let Some(res) = try_daemon_rpc(
                &cfg.socket_path,
                "render_credo",
                json!({
                    "format": format,
                    "include_staged": include_staged,
                }),
            ) {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let out = vault
                    .render_living_credo(format, include_staged)
                    .map_err(|e| e.to_string())?;
                vault.close().map_err(|e| e.to_string())?;
                out
            };

            if let Some(path) = &out_path {
                write_out_or_print(Some(path), &credo.content)?;
                if json_out {
                    emit_json(&credo)?;
                }
            } else if json_out {
                emit_json(&credo)?;
            } else {
                write_out_or_print(None, &credo.content)?;
            }
            Ok(())
        }
        "diff" => {
            let mut include_staged = false;
            let mut peer_path: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "-h" | "--help" => {
                        println!(
                            "Usage: stet census diff <peer.stet.jsonl | -> [--include-staged]"
                        );
                        return Ok(());
                    }
                    "--include-staged" => {
                        include_staged = true;
                        i += 1;
                    }
                    arg if arg.starts_with("--") => {
                        return Err(format!("unknown census diff flag `{arg}`"))
                    }
                    pos => {
                        if peer_path.is_some() {
                            return Err(format!("unexpected extra argument `{pos}`"));
                        }
                        peer_path = Some(pos.to_owned());
                        i += 1;
                    }
                }
            }
            let peer_target = peer_path.ok_or("census diff requires <peer.stet.jsonl | ->")?;
            let peer_jsonl = read_path_or_stdin(&peer_target)?;
            let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
            let diff: CensusDiffReport = if let Some(res) = try_daemon_rpc(
                &cfg.socket_path,
                "diff_census",
                json!({
                    "peer_jsonl": peer_jsonl,
                    "include_staged": include_staged,
                }),
            ) {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let local_jsonl = vault
                    .export_jsonl_with_options(include_staged)
                    .map_err(|e| e.to_string())?
                    .jsonl;
                vault.close().map_err(|e| e.to_string())?;
                diff_census_jsonl(&local_jsonl, &peer_jsonl).map_err(|e| e.to_string())?
            };
            if json_out {
                emit_json(&diff)?;
            } else {
                println!(
                    "Census Diff ({}) — {} shared answered prompts\n  \
                     Agreements: {}\n  \
                     Divergences: {}\n  \
                     Forks: {}\n  \
                     Synthesis Opportunities: {}",
                    diff.census_id,
                    diff.shared_answered_prompts,
                    diff.agreements.len(),
                    diff.divergences.len(),
                    diff.forks.len(),
                    diff.synthesis_opportunities.len()
                );
            }
            Ok(())
        }
        other => Err(format!("unknown `stet census` subcommand `{other}`")),
    }
}

fn run_export_cmd(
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

fn run_import_cmd(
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

fn print_densify_summary(outcome: &DensifyGraphOutcome) {
    let dry_tag = if outcome.dry_run { " (dry-run)" } else { "" };
    let space = outcome
        .active_embedding_space
        .as_deref()
        .unwrap_or("(none)");
    println!(
        "Densified graph{dry_tag} [space={space}]: scanned {} nodes ({} eligible, {} noise skipped), wrappers {}/{} pruned, +{} replies_to, {} episodes, +{} semantic #meme arrows, +{} mutual-kNN arrows, {} newly connected nodes",
        outcome.scanned_nodes,
        outcome.eligible_nodes,
        outcome.skipped_noise_nodes,
        outcome.wrappers_pruned,
        outcome.wrappers_found,
        outcome.replies_to_created,
        outcome.episodes_built,
        outcome.semantic_meme_arrows,
        outcome.mutual_knn_arrows,
        outcome.newly_connected_nodes,
    );
}

fn print_stances_summary(outcome: &CompileStancesOutcome) {
    let dry_tag = if outcome.dry_run { " (dry-run)" } else { "" };
    let model = outcome.model.as_deref().unwrap_or("(none)");
    if let Some(reason) = &outcome.skipped_reason {
        println!(
            "Stance compiler{dry_tag} [model={model}] skipped: {reason} (pending {} pairs, evaluated {}, +{} prefers, +{} rejects, +{} refines, {} none across {} batch(es))",
            outcome.pending_pairs,
            outcome.evaluated_pairs,
            outcome.proposed_prefers,
            outcome.proposed_rejects,
            outcome.proposed_refines,
            outcome.skipped_none,
            outcome.batches,
        );
    } else {
        println!(
            "Compiled stances{dry_tag} [model={model}]: pending {} pairs, evaluated {}, +{} prefers, +{} rejects, +{} refines, {} none across {} batch(es)",
            outcome.pending_pairs,
            outcome.evaluated_pairs,
            outcome.proposed_prefers,
            outcome.proposed_rejects,
            outcome.proposed_refines,
            outcome.skipped_none,
            outcome.batches,
        );
    }
}

fn print_themes_summary(outcome: &CompileThemesOutcome) {
    let dry_tag = if outcome.dry_run { " (dry-run)" } else { "" };
    let model = outcome.model.as_deref().unwrap_or("(none)");
    if outcome.paused_inbox_full {
        println!(
            "Theme promoter{dry_tag} [model={model}] PAUSED — inbox full ({}/{} unread; pending {} clusters, evaluated {}, +{} proposed, {} routine, {} existing-meme, {} capped; triage via `stet drone list`)",
            outcome.inbox_unread,
            stet_vault::v8::MAX_UNREAD_PER_SPECIES,
            outcome.pending_clusters,
            outcome.evaluated_clusters,
            outcome.proposed_themes,
            outcome.skipped_routine,
            outcome.skipped_existing_meme,
            outcome.skipped_capped,
        );
    } else if let Some(reason) = &outcome.skipped_reason {
        println!(
            "Theme promoter{dry_tag} [model={model}] skipped: {reason} (pending {} clusters, evaluated {}, +{} proposed, {} routine, {} existing-meme, {} capped, inbox_unread={})",
            outcome.pending_clusters,
            outcome.evaluated_clusters,
            outcome.proposed_themes,
            outcome.skipped_routine,
            outcome.skipped_existing_meme,
            outcome.skipped_capped,
            outcome.inbox_unread,
        );
    } else {
        println!(
            "Compiled themes{dry_tag} [model={model}]: pending {} clusters, evaluated {}, +{} proposed, {} routine, {} existing-meme, {} capped (inbox_unread={})",
            outcome.pending_clusters,
            outcome.evaluated_clusters,
            outcome.proposed_themes,
            outcome.skipped_routine,
            outcome.skipped_existing_meme,
            outcome.skipped_capped,
            outcome.inbox_unread,
        );
    }
    if outcome.dry_run && !outcome.candidates.is_empty() {
        for cand in &outcome.candidates {
            let fp_short: String = cand.component_fingerprint.chars().take(12).collect();
            let parents = if cand.top_parent_memes.is_empty() {
                "(none)".to_owned()
            } else {
                cand.top_parent_memes
                    .iter()
                    .take(3)
                    .map(|(a, b, sim)| {
                        let raw_label = if a.len() == 64 && a.bytes().all(|c| c.is_ascii_hexdigit())
                        {
                            b.as_str()
                        } else if b.len() == 64 && b.bytes().all(|c| c.is_ascii_hexdigit()) {
                            a.as_str()
                        } else {
                            b.as_str()
                        };
                        let label = raw_label.trim_start_matches('#');
                        format!("#{label} ({sim:.2})")
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            println!(
                "  • cluster {fp_short}: {} members, {} scopes, tagged {:.0}%, parents: {parents}",
                cand.member_count,
                cand.distinct_scopes,
                cand.tagged_ratio * 100.0,
            );
            for excerpt in cand.sample_excerpts.iter().take(2) {
                let flat: String = excerpt.split_whitespace().collect::<Vec<_>>().join(" ");
                let preview: String = flat.chars().take(120).collect();
                let ellipsis = if flat.chars().count() > 120 {
                    "…"
                } else {
                    ""
                };
                println!("      \"{preview}{ellipsis}\"");
            }
        }
    }
}

fn run_compile_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut align = false;
    let mut dry_run = false;
    let mut llm = false;
    let mut synthesize_memes = false;
    let mut embed = false;
    let mut densify = false;
    let mut stances = false;
    let mut themes = false;
    let mut min_scopes: Option<usize> = None;
    let mut prune_wrappers = false;
    let mut meme_sim_threshold: Option<f64> = None;
    let mut knn_sim_threshold: Option<f64> = None;
    let mut force = false;
    let mut limit: Option<usize> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: stet compile [--llm] [--synthesize-memes] [--embed] [--densify] [--prune-wrappers] [--meme-sim <F>] [--knn-sim <F>] [--stances] [--themes] [--min-scopes <N>] [--force] [--limit <N>] [--align] [--dry-run]"
                );
                return Ok(());
            }
            "--align" => {
                align = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--llm" => {
                llm = true;
                i += 1;
            }
            "--synthesize-memes" => {
                synthesize_memes = true;
                i += 1;
            }
            "--embed" => {
                embed = true;
                i += 1;
            }
            "--densify" => {
                densify = true;
                i += 1;
            }
            "--stances" => {
                stances = true;
                i += 1;
            }
            "--themes" => {
                themes = true;
                i += 1;
            }
            "--min-scopes" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--min-scopes requires a positive integer")?;
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("invalid --min-scopes `{v}`"))?;
                if n == 0 {
                    return Err("--min-scopes must be >= 1".into());
                }
                min_scopes = Some(n);
                themes = true;
                i += 2;
            }
            "--prune-wrappers" => {
                prune_wrappers = true;
                densify = true;
                i += 1;
            }
            "--meme-sim" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--meme-sim requires a cosine similarity threshold in [0.0, 1.0]")?;
                let f: f64 = v.parse().map_err(|_| format!("invalid --meme-sim `{v}`"))?;
                if !f.is_finite() || !(0.0..=1.0).contains(&f) {
                    return Err("--meme-sim must be a finite number in [0.0, 1.0]".into());
                }
                meme_sim_threshold = Some(f);
                densify = true;
                i += 2;
            }
            "--knn-sim" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--knn-sim requires a cosine similarity threshold in [0.0, 1.0]")?;
                let f: f64 = v.parse().map_err(|_| format!("invalid --knn-sim `{v}`"))?;
                if !f.is_finite() || !(0.0..=1.0).contains(&f) {
                    return Err("--knn-sim must be a finite number in [0.0, 1.0]".into());
                }
                knn_sim_threshold = Some(f);
                densify = true;
                i += 2;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            "--limit" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--limit requires a positive integer")?;
                let n: usize = v.parse().map_err(|_| format!("invalid --limit `{v}`"))?;
                if n == 0 {
                    return Err("--limit must be >= 1".into());
                }
                limit = Some(n);
                i += 2;
            }
            other => return Err(format!("unknown compile flag `{other}`")),
        }
    }
    let build_densify_request = || DensifyGraphRequest {
        backfill_replies_to: true,
        wire_semantic_memes: true,
        wire_mutual_knn: true,
        prune_wrappers,
        dry_run,
        meme_sim_threshold,
        knn_sim_threshold,
        max_memes_per_node: None,
        max_knn_per_anchor: None,
        limit,
    };
    let build_stances_request = || CompileStancesRequest {
        limit,
        dry_run,
        force,
    };
    let build_themes_request = || CompileThemesRequest {
        min_scopes,
        max_tagged_ratio: None,
        limit,
        dry_run,
        force,
    };
    let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
    if stances && !themes && !densify && !embed && !llm && !synthesize_memes && !align {
        let req = build_stances_request();
        let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
        let outcome: CompileStancesOutcome = if let Some(res) =
            try_daemon_rpc_with_timeout(&cfg.socket_path, "compile_stances", req_json, None)
        {
            res?
        } else {
            let vault = open_configured_vault(&cfg)?;
            let res = vault.compile_stances(req).map_err(|e| e.to_string());
            let _ = vault.close();
            res?
        };
        if json_out {
            emit_json(&outcome)?;
        } else {
            print_stances_summary(&outcome);
        }
        return Ok(());
    }
    if themes && !stances && !densify && !embed && !llm && !synthesize_memes && !align {
        let req = build_themes_request();
        let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
        let outcome: CompileThemesOutcome = if let Some(res) =
            try_daemon_rpc_with_timeout(&cfg.socket_path, "compile_themes", req_json, None)
        {
            res?
        } else {
            let vault = open_configured_vault(&cfg)?;
            let res = vault.compile_themes(req).map_err(|e| e.to_string());
            let _ = vault.close();
            res?
        };
        if json_out {
            emit_json(&outcome)?;
        } else {
            print_themes_summary(&outcome);
        }
        return Ok(());
    }
    if densify && !embed && !llm && !synthesize_memes && !align && !stances && !themes {
        let req = build_densify_request();
        let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
        let outcome: DensifyGraphOutcome = if let Some(res) =
            try_daemon_rpc_with_timeout(&cfg.socket_path, "densify_graph", req_json, None)
        {
            res?
        } else {
            let vault = open_configured_vault(&cfg)?;
            let res = vault.densify_graph(req).map_err(|e| e.to_string());
            let _ = vault.close();
            res?
        };
        if json_out {
            emit_json(&outcome)?;
        } else {
            print_densify_summary(&outcome);
        }
        return Ok(());
    }
    if embed && !densify && !llm && !synthesize_memes && !align && !stances && !themes {
        let (model, total_embedded): (Option<String>, usize) = if let Some(space_res) =
            try_daemon_rpc::<Value>(&cfg.socket_path, "active_embedding_space", json!({}))
        {
            let space_val = space_res?;
            let model = space_val
                .get("configured_model")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let mut total = 0usize;
            if !dry_run {
                let max_total = limit.unwrap_or(usize::MAX);
                while total < max_total {
                    let batch = (max_total - total).min(32);
                    let res = try_daemon_rpc::<Value>(
                        &cfg.socket_path,
                        "backfill_semantic_embeddings",
                        json!({ "limit": batch }),
                    )
                    .ok_or_else(|| "stet-vaultd socket closed mid-backfill".to_owned())??;
                    let n = res.get("written").and_then(Value::as_u64).unwrap_or(0) as usize;
                    total += n;
                    if n == 0 {
                        break;
                    }
                }
            }
            (model, total)
        } else {
            let vault = open_configured_vault(&cfg)?;
            let model = vault.embedder_model();
            let mut total_embedded = 0usize;
            if !dry_run {
                let max_total = limit.unwrap_or(usize::MAX);
                while total_embedded < max_total {
                    let batch = (max_total - total_embedded).min(32);
                    let n = vault
                        .backfill_semantic_embeddings(Some(batch))
                        .map_err(|e| e.to_string())?;
                    total_embedded += n;
                    if n == 0 {
                        break;
                    }
                }
            }
            let _ = vault.close();
            (model, total_embedded)
        };
        if json_out {
            emit_json(&json!({
                "model": model,
                "embedded_nodes": total_embedded,
                "dry_run": dry_run,
            }))?;
        } else if let Some(m) = model {
            println!("Embedded {total_embedded} readable nodes into nodes_semantic_vec ({m})");
        } else {
            println!("No semantic embedder configured (configure via `stet models set embed ...`)");
        }
        return Ok(());
    }

    let (outcome, embedded_nodes, embed_model, densify_outcome, stances_outcome, themes_outcome): (
        CompileOntologyOutcome,
        usize,
        Option<String>,
        Option<DensifyGraphOutcome>,
        Option<CompileStancesOutcome>,
        Option<CompileThemesOutcome>,
    ) = if let Some(res) = try_daemon_rpc_with_timeout::<CompileOntologyOutcome>(
        &cfg.socket_path,
        "compile_ontology",
        json!({
            "align": align,
            "dry_run": dry_run,
            "llm": llm,
            "synthesize_memes": synthesize_memes,
            "force": force,
            "limit": limit,
        }),
        None,
    ) {
        let outcome = res?;
        let mut embedded_nodes = 0usize;
        if embed && !dry_run {
            let max_total = limit.unwrap_or(usize::MAX);
            while embedded_nodes < max_total {
                let batch = (max_total - embedded_nodes).min(32);
                let bres = try_daemon_rpc_with_timeout::<Value>(
                    &cfg.socket_path,
                    "backfill_semantic_embeddings",
                    json!({ "limit": batch }),
                    None,
                )
                .ok_or_else(|| "stet-vaultd socket closed mid-backfill".to_owned())??;
                let n = bres.get("written").and_then(Value::as_u64).unwrap_or(0) as usize;
                embedded_nodes += n;
                if n == 0 {
                    break;
                }
            }
        }
        let embed_model =
            try_daemon_rpc::<Value>(&cfg.socket_path, "active_embedding_space", json!({}))
                .and_then(Result::ok)
                .and_then(|v| {
                    v.get("configured_model")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                });
        let densify_outcome = if densify {
            let req_json =
                serde_json::to_value(build_densify_request()).map_err(|e| e.to_string())?;
            let dres = try_daemon_rpc_with_timeout::<DensifyGraphOutcome>(
                &cfg.socket_path,
                "densify_graph",
                req_json,
                None,
            )
            .ok_or_else(|| "stet-vaultd socket closed before densify_graph".to_owned())??;
            Some(dres)
        } else {
            None
        };
        let stances_outcome = if stances {
            let req_json =
                serde_json::to_value(build_stances_request()).map_err(|e| e.to_string())?;
            let sres = try_daemon_rpc_with_timeout::<CompileStancesOutcome>(
                &cfg.socket_path,
                "compile_stances",
                req_json,
                None,
            )
            .ok_or_else(|| "stet-vaultd socket closed before compile_stances".to_owned())??;
            Some(sres)
        } else {
            None
        };
        let themes_outcome = if themes {
            let req_json =
                serde_json::to_value(build_themes_request()).map_err(|e| e.to_string())?;
            let tres = try_daemon_rpc_with_timeout::<CompileThemesOutcome>(
                &cfg.socket_path,
                "compile_themes",
                req_json,
                None,
            )
            .ok_or_else(|| "stet-vaultd socket closed before compile_themes".to_owned())??;
            Some(tres)
        } else {
            None
        };
        (
            outcome,
            embedded_nodes,
            embed_model,
            densify_outcome,
            stances_outcome,
            themes_outcome,
        )
    } else {
        let vault = open_configured_vault(&cfg)?;
        let outcome = match vault
            .compile_ontology(stet_vault::v8::CompileOntologyRequest {
                align,
                dry_run,
                llm,
                synthesize_memes,
                force,
                limit,
            })
            .map_err(|e| e.to_string())
        {
            Ok(outcome) => outcome,
            Err(err) => {
                let _ = vault.close();
                return Err(err);
            }
        };
        let mut embedded_nodes = 0usize;
        if embed && !dry_run {
            let max_total = limit.unwrap_or(usize::MAX);
            while embedded_nodes < max_total {
                let batch = (max_total - embedded_nodes).min(32);
                let n = match vault
                    .backfill_semantic_embeddings(Some(batch))
                    .map_err(|e| e.to_string())
                {
                    Ok(n) => n,
                    Err(err) => {
                        let _ = vault.close();
                        return Err(err);
                    }
                };
                embedded_nodes += n;
                if n == 0 {
                    break;
                }
            }
        }
        let embed_model = vault.embedder_model();
        let densify_outcome = if densify {
            match vault
                .densify_graph(build_densify_request())
                .map_err(|e| e.to_string())
            {
                Ok(d) => Some(d),
                Err(err) => {
                    let _ = vault.close();
                    return Err(err);
                }
            }
        } else {
            None
        };
        let stances_outcome = if stances {
            match vault
                .compile_stances(build_stances_request())
                .map_err(|e| e.to_string())
            {
                Ok(s) => Some(s),
                Err(err) => {
                    let _ = vault.close();
                    return Err(err);
                }
            }
        } else {
            None
        };
        let themes_outcome = if themes {
            match vault
                .compile_themes(build_themes_request())
                .map_err(|e| e.to_string())
            {
                Ok(t) => Some(t),
                Err(err) => {
                    let _ = vault.close();
                    return Err(err);
                }
            }
        } else {
            None
        };
        let _ = vault.close();
        (
            outcome,
            embedded_nodes,
            embed_model,
            densify_outcome,
            stances_outcome,
            themes_outcome,
        )
    };
    if json_out {
        if densify_outcome.is_some() || stances_outcome.is_some() || themes_outcome.is_some() {
            let mut obj = serde_json::to_value(&outcome).map_err(|e| e.to_string())?;
            if let Value::Object(ref mut map) = obj {
                if let Some(ref d) = densify_outcome {
                    map.insert(
                        "densify".into(),
                        serde_json::to_value(d).map_err(|e| e.to_string())?,
                    );
                }
                if let Some(ref s) = stances_outcome {
                    map.insert(
                        "stances".into(),
                        serde_json::to_value(s).map_err(|e| e.to_string())?,
                    );
                }
                if let Some(ref t) = themes_outcome {
                    map.insert(
                        "themes".into(),
                        serde_json::to_value(t).map_err(|e| e.to_string())?,
                    );
                }
            }
            emit_json(&obj)?;
        } else {
            emit_json(&outcome)?;
        }
    } else {
        println!(
            "Compiled ontology across {} readable nodes (+{} memes, +{} arrows, {} motifs promoted)",
            outcome.scanned_nodes,
            outcome.minted_memes,
            outcome.created_arrows,
            outcome.promoted_motifs.len()
        );
        if embed {
            if let Some(m) = embed_model {
                println!("Embedded {embedded_nodes} readable nodes into nodes_semantic_vec ({m})");
            } else {
                println!("Semantic embedding skipped: no `embed` model configured");
            }
        }
        if llm || synthesize_memes {
            if let Some(reason) = &outcome.llm_skipped_reason {
                println!("LLM compiler pass skipped: {reason} (configure via `stet models set compile ...`)");
            } else {
                println!(
                    "LLM compiler pass ({}) processed {} nodes, synthesized {} memes (+{} equivalence arrows) across {} batch(es)",
                    outcome.llm_model.as_deref().unwrap_or("compile"),
                    outcome.llm_compiled_nodes,
                    outcome.synthesized_memes,
                    outcome.equivalence_arrows,
                    outcome.llm_batches
                );
            }
        }
        if let Some(a) = &outcome.alignment {
            println!(
                "Sleep alignment: {} meme pairs folded, {} noise arrows decayed",
                a.aligned_pairs.len(),
                a.decayed_arrow_ids.len() + a.retired_noise_arrow_ids.len()
            );
        }
        if let Some(ref d) = densify_outcome {
            print_densify_summary(d);
        }
        if let Some(ref s) = stances_outcome {
            print_stances_summary(s);
        }
        if let Some(ref t) = themes_outcome {
            print_themes_summary(t);
        }
    }
    Ok(())
}

fn run_analyze_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut force = false;
    let mut web_mode = false;
    let mut audit_only = false;
    let mut skip_audit = false;
    let mut selector_parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage:\n  stet analyze <essay_id_or_title> [--force] [--no-audit]\n  stet analyze --audit <essay_id_or_title>\n  stet analyze --web [essay1] [essay2] ..."
                );
                return Ok(());
            }
            "--force" => {
                force = true;
                i += 1;
            }
            "--web" => {
                web_mode = true;
                i += 1;
            }
            "--audit" => {
                audit_only = true;
                i += 1;
            }
            "--no-audit" => {
                skip_audit = true;
                i += 1;
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown analyze flag `{other}`"));
            }
            pos => {
                selector_parts.push(pos.to_owned());
                i += 1;
            }
        }
    }
    let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
    let vault = open_configured_vault(&cfg)?;
    if web_mode {
        let res = vault
            .export_meme_argument_web(&selector_parts)
            .map_err(|e| e.to_string());
        let _ = vault.close();
        let web = res?;
        if json_out {
            emit_json(&web)?;
        } else {
            println!(
                "Overlapping Pure-Meme Argument Web: {} essays, {} raw #memes ({} shared across >=2 essays), {} relations, {} chronological findings",
                web.essays.len(),
                web.memes.len(),
                web.overlapping_meme_count,
                web.edges.len(),
                web.chronology_findings.len()
            );
            for e in &web.essays {
                println!(
                    "  [{} · {} ({})] \"{}\" ({} #memes)",
                    e.date_iso, e.author_label, e.author_role, e.title, e.meme_count
                );
            }
            if !web.chronology_findings.is_empty() {
                println!("\nChronological contradictions, supersessions & refinements:");
                for f in &web.chronology_findings {
                    let pair = f
                        .provenance_pair
                        .as_deref()
                        .map(|p| format!(" · {p}"))
                        .unwrap_or_default();
                    println!(
                        "  [{}{}] #{} ({}) --[{}]--> #{} ({}) — {}",
                        f.kind.to_uppercase(),
                        pair,
                        f.newer_meme_label,
                        stet_vault::v8::format_epoch_ms_iso_date(f.newer_authored_at),
                        f.relation,
                        f.older_meme_label,
                        stet_vault::v8::format_epoch_ms_iso_date(f.older_authored_at),
                        f.rationale
                    );
                }
            }
            println!("\nShared #memes across essays:");
            for m in web.memes.iter().filter(|m| m.essays.len() >= 2).take(15) {
                println!(
                    "  #{} ({} essays: {})",
                    m.label,
                    m.essays.len(),
                    m.essays.join(" · ")
                );
            }
        }
        return Ok(());
    }

    let selector = selector_parts.join(" ");
    if selector.trim().is_empty() {
        let _ = vault.close();
        return Err(
            "usage: stet analyze <essay_id_or_title> [--force] [--no-audit] | stet analyze --audit <essay> | stet analyze --web [essays...]"
                .into(),
        );
    }

    if audit_only {
        let res = vault
            .audit_essay_chronology(&selector)
            .map_err(|e| e.to_string());
        let _ = vault.close();
        let audit = res?;
        if json_out {
            emit_json(&audit)?;
        } else {
            println!(
                "Chronology Audit: \"{}\" [{}] vs {} earlier/peer #memes -> {} contradictions, {} supersessions, {} refinements (+{} vault arrows)",
                audit.target_title,
                stet_vault::v8::format_epoch_ms_iso_date(audit.target_authored_at),
                audit.compared_earlier_memes,
                audit.contradictions.len(),
                audit.supersessions.len(),
                audit.refinements.len(),
                audit.persisted_arrows
            );
            for f in audit
                .contradictions
                .iter()
                .chain(audit.supersessions.iter())
                .chain(audit.refinements.iter())
            {
                println!(
                    "  [{}] #{} --[{}]--> #{} ({}, {}) — {}",
                    f.kind.to_uppercase(),
                    f.newer_meme_label,
                    f.relation,
                    f.older_meme_label,
                    f.older_essay,
                    stet_vault::v8::format_epoch_ms_iso_date(f.older_authored_at),
                    f.rationale
                );
            }
        }
        return Ok(());
    }

    let res = vault
        .analyze_essay_argument(&selector, force)
        .map_err(|e| e.to_string());
    let mut map = match res {
        Ok(m) => m,
        Err(e) => {
            let _ = vault.close();
            return Err(e);
        }
    };
    if !skip_audit && map.chronology_audit.is_none() {
        if let Ok(audit) = vault.audit_essay_chronology(&map.doc_id) {
            map.chronology_audit = Some(audit);
        }
    }
    let _ = vault.close();
    if json_out {
        emit_json(&map)?;
    } else {
        println!(
            "Pure-Meme Argument Graph: \"{}\" [{}] ({} #meme quotes: {} reused, {} minted; {} relations, +{} vault arrows, model={})",
            map.title,
            map.date_iso,
            map.memes.len(),
            map.reused_memes,
            map.minted_memes,
            map.relations.len(),
            map.persisted_arrows,
            map.model
        );
        for tid in &map.thesis_meme_ids {
            if let Some(th) = map.memes.iter().find(|m| &m.meme_id == tid) {
                println!(
                    "\n  #{} --[stet:thesis_of]--> \"{}\"\n    Meme: {}\n    Cited Quote: \"{}\"",
                    th.label, map.title, th.statement, th.quote
                );
            }
        }
        if let Some(ref audit) = map.chronology_audit {
            let total_f =
                audit.contradictions.len() + audit.supersessions.len() + audit.refinements.len();
            if total_f > 0 {
                println!(
                    "\nChronological Audit vs {} earlier/peer #memes ({} contradictions, {} supersessions, {} refinements):",
                    audit.compared_earlier_memes,
                    audit.contradictions.len(),
                    audit.supersessions.len(),
                    audit.refinements.len()
                );
                for f in audit
                    .contradictions
                    .iter()
                    .chain(audit.supersessions.iter())
                    .chain(audit.refinements.iter())
                {
                    println!(
                        "  [{}] #{} --[{}]--> #{} ({}, {}) — {}",
                        f.kind.to_uppercase(),
                        f.newer_meme_label,
                        f.relation,
                        f.older_meme_label,
                        f.older_essay,
                        stet_vault::v8::format_epoch_ms_iso_date(f.older_authored_at),
                        f.rationale
                    );
                }
            }
        }
        println!("\nRelations:");
        for r in &map.relations {
            println!(
                "  #{} --[{}]--> {} — {}",
                r.source_label, r.relation, r.target_label, r.rationale
            );
        }
    }
    Ok(())
}

fn run_models_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    use stet_vault::v8::{ModelRole, ModelRoleSlot, SetModelRoutingRequest};

    let sub = args.first().map(String::as_str).unwrap_or("status");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };

    match sub {
        "-h" | "--help" | "help" => {
            println!(
                "Usage: stet models <SUBCOMMAND>\n\n\
                 SUBCOMMANDS:\n  \
                   status | list\n      \
                     Show configured and effective models for gate, compile, audit, draft, and embed\n  \
                   set <gate|compile|audit|draft|embed> <provider/model> [--endpoint <url>] [--api-key-env <ENV>] [--disable|--enable]\n      \
                     Assign a cheap or specific model route to a role slot\n  \
                   clear <gate|compile|audit|draft|embed|all>\n      \
                     Clear explicit vault routing for a role slot\n  \
                   chat-fallback <on|off>\n      \
                     Toggle whether `draft` may fall back to the active chat model (`gate`, `compile` & `audit` never do)"
            );
            Ok(())
        }
        "status" | "list" => {
            let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
            let overview: stet_vault::v8::ModelRoutingOverview = if let Some(res) =
                try_daemon_rpc(&cfg.socket_path, "get_model_routing", json!({}))
            {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let res = vault.get_model_routing().map_err(|e| e.to_string());
                let _ = vault.close();
                res?
            };
            if json_out {
                emit_json(&overview)?;
            } else {
                for eff in [
                    &overview.effective.gate,
                    &overview.effective.compile,
                    &overview.effective.audit,
                    &overview.effective.draft,
                    &overview.effective.embed,
                    &overview.effective.code_embed,
                ] {
                    println!(
                        "{:<10} enabled={:<5} route={:<32} source={:<18} endpoint={} key_env={}",
                        eff.role.as_str(),
                        eff.enabled,
                        eff.route.as_deref().unwrap_or("(unset)"),
                        eff.source,
                        eff.endpoint.as_deref().unwrap_or("-"),
                        match (&eff.api_key_env, eff.api_key_present) {
                            (Some(env_name), true) => format!("{env_name} (set)"),
                            (Some(env_name), false) => format!("{env_name} (missing)"),
                            (None, _) => "-".to_owned(),
                        }
                    );
                }
            }
            Ok(())
        }
        "set" => {
            let role_raw = rest.first().ok_or(
                "models set requires <gate|compile|audit|draft|embed|code_embed> and <route>",
            )?;
            let role = ModelRole::parse(role_raw).ok_or_else(|| {
                format!("unknown model role `{role_raw}` (expected gate|compile|audit|draft|embed|code_embed)")
            })?;
            let mut route: Option<String> = None;
            let mut endpoint: Option<String> = None;
            let mut api_key_env: Option<String> = None;
            let mut enabled: Option<bool> = Some(true);
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--endpoint" => {
                        let v = rest.get(i + 1).ok_or("--endpoint requires a URL")?;
                        endpoint = Some(v.clone());
                        i += 2;
                    }
                    "--api-key-env" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or("--api-key-env requires an env var name")?;
                        api_key_env = Some(v.clone());
                        i += 2;
                    }
                    "--disable" => {
                        enabled = Some(false);
                        i += 1;
                    }
                    "--enable" => {
                        enabled = Some(true);
                        i += 1;
                    }
                    arg if arg.starts_with("--") => {
                        return Err(format!("unknown `stet models set` flag `{arg}`"))
                    }
                    pos => {
                        if route.is_some() {
                            return Err(format!("unexpected extra argument `{pos}`"));
                        }
                        route = Some(pos.to_owned());
                        i += 1;
                    }
                }
            }
            let slot = ModelRoleSlot {
                route,
                endpoint,
                api_key_env,
                enabled,
            };
            if slot.route.is_none() && slot.endpoint.is_none() && slot.enabled != Some(false) {
                return Err(
                    "models set requires a <provider/model> route, --endpoint, or --disable".into(),
                );
            }
            let mut req = SetModelRoutingRequest::default();
            match role {
                ModelRole::Gate => req.gate = Some(slot),
                ModelRole::Compile => req.compile = Some(slot),
                ModelRole::Audit => req.audit = Some(slot),
                ModelRole::Draft => req.draft = Some(slot),
                ModelRole::Embed => req.embed = Some(slot),
                ModelRole::CodeEmbed => req.code_embed = Some(slot),
            }
            let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
            let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
            let overview: stet_vault::v8::ModelRoutingOverview = if let Some(res) =
                try_daemon_rpc(&cfg.socket_path, "set_model_routing", req_json)
            {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let res = vault.set_model_routing(req).map_err(|e| e.to_string());
                let _ = vault.close();
                res?
            };
            if json_out {
                emit_json(&overview)?;
            } else {
                println!("Updated `{}` model routing.", role.as_str());
            }
            Ok(())
        }
        "clear" => {
            let target = rest
                .first()
                .ok_or("models clear requires <gate|compile|audit|draft|embed|code_embed|all>")?;
            let roles = if target.eq_ignore_ascii_case("all") {
                ModelRole::ALL.to_vec()
            } else {
                vec![ModelRole::parse(target).ok_or_else(|| {
                    format!("unknown model role `{target}` (expected gate|compile|audit|draft|embed|code_embed|all)")
                })?]
            };
            let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
            let req = SetModelRoutingRequest {
                clear_roles: roles,
                ..SetModelRoutingRequest::default()
            };
            let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
            let overview: stet_vault::v8::ModelRoutingOverview = if let Some(res) =
                try_daemon_rpc(&cfg.socket_path, "set_model_routing", req_json)
            {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let res = vault.set_model_routing(req).map_err(|e| e.to_string());
                let _ = vault.close();
                res?
            };
            if json_out {
                emit_json(&overview)?;
            } else {
                println!("Cleared model routing for `{target}`.");
            }
            Ok(())
        }
        "chat-fallback" => {
            let flag_raw = rest
                .first()
                .ok_or("models chat-fallback requires <on|off>")?;
            let flag = match flag_raw.trim().to_ascii_lowercase().as_str() {
                "on" | "true" | "1" | "yes" => true,
                "off" | "false" | "0" | "no" => false,
                _ => return Err("models chat-fallback expects `on` or `off`".into()),
            };
            let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
            let req = SetModelRoutingRequest {
                allow_chat_fallback_for_draft: Some(flag),
                ..SetModelRoutingRequest::default()
            };
            let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
            let overview: stet_vault::v8::ModelRoutingOverview = if let Some(res) =
                try_daemon_rpc(&cfg.socket_path, "set_model_routing", req_json)
            {
                res?
            } else {
                let vault = open_configured_vault(&cfg)?;
                let res = vault.set_model_routing(req).map_err(|e| e.to_string());
                let _ = vault.close();
                res?
            };
            if json_out {
                emit_json(&overview)?;
            } else {
                println!(
                    "Set allow_chat_fallback_for_draft = {}",
                    overview.config.allow_chat_fallback_for_draft
                );
            }
            Ok(())
        }
        other => Err(format!("unknown `stet models` subcommand `{other}`")),
    }
}

fn run_setup_cmd(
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

fn run_serve_cmd(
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

fn run_backup_cmd(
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

fn run_restore_cmd(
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

fn run_keychain_cmd(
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

fn run_doctor_cmd(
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

fn run_crawl_cmd(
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
                     [--dry-run] [--loop-secs <N>]"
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

fn run_flag_cmd(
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

fn run_drone_cmd(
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

fn truncate_display_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = text.chars();
    let mut out = String::new();
    for _ in 0..max_chars {
        match chars.next() {
            Some(ch) => out.push(ch),
            None => return out,
        }
    }
    if chars.next().is_some() {
        out.pop();
        out.push('…');
    }
    out
}

fn compact_one_line(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_display_chars(&collapsed, max_chars)
}

fn parse_stances_list_flags(
    rest: &[String],
    default_limit: usize,
) -> Result<ListProposedStancesRequest, String> {
    let mut req = ListProposedStancesRequest {
        limit: Some(default_limit),
        ..Default::default()
    };
    let mut i = 0usize;
    while i < rest.len() {
        match rest[i].as_str() {
            "--stance" => {
                let v = rest.get(i + 1).ok_or("--stance requires a value")?;
                req.stance = Some(v.clone());
                i += 2;
            }
            "--min-confidence" => {
                let v = rest
                    .get(i + 1)
                    .ok_or("--min-confidence requires a float in 0.0..=1.0")?;
                let parsed = v
                    .parse::<f64>()
                    .map_err(|_| format!("invalid --min-confidence `{v}`"))?;
                if !parsed.is_finite() || !(0.0..=1.0).contains(&parsed) {
                    return Err(format!(
                        "invalid --min-confidence `{v}` (expected finite float in 0.0..=1.0)"
                    ));
                }
                req.min_confidence = Some(parsed);
                i += 2;
            }
            "--limit" => {
                let v = rest.get(i + 1).ok_or("--limit requires an integer")?;
                let parsed = v
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --limit `{v}`"))?;
                if parsed == 0 {
                    return Err("--limit must be >= 1".into());
                }
                req.limit = Some(parsed);
                i += 2;
            }
            "--offset" => {
                let v = rest.get(i + 1).ok_or("--offset requires an integer")?;
                let parsed = v
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --offset `{v}`"))?;
                req.offset = Some(parsed);
                i += 2;
            }
            other => return Err(format!("unknown `stet stances` option `{other}`")),
        }
    }
    Ok(req)
}

fn fetch_proposed_stances(
    cfg: &stet_vault::v8::daemon::VaultRuntimeConfig,
    req: ListProposedStancesRequest,
) -> Result<ListProposedStancesResponse, String> {
    let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
    if let Some(res) = try_daemon_rpc(&cfg.socket_path, "list_proposed_stances", req_json) {
        res
    } else {
        let vault = open_configured_vault(cfg)?;
        let res = vault.list_proposed_stances(req).map_err(|e| e.to_string());
        let _ = vault.close();
        res
    }
}

fn canonize_stance_via_cfg(
    cfg: &stet_vault::v8::daemon::VaultRuntimeConfig,
    arrow_id: String,
) -> Result<ReclassifyStanceOutcome, String> {
    let req = CanonizeStanceRequest { arrow_id };
    let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
    if let Some(res) = try_daemon_rpc(&cfg.socket_path, "canonize_stance_arrow", req_json) {
        res
    } else {
        let vault = open_configured_vault(cfg)?;
        let res = vault.canonize_stance_arrow(req).map_err(|e| e.to_string());
        let _ = vault.close();
        res
    }
}

fn prune_stance_via_cfg(
    cfg: &stet_vault::v8::daemon::VaultRuntimeConfig,
    arrow_id: String,
) -> Result<PruneStanceOutcome, String> {
    let req = PruneStanceRequest { arrow_id };
    let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
    if let Some(res) = try_daemon_rpc(&cfg.socket_path, "prune_stance_arrow", req_json) {
        res
    } else {
        let vault = open_configured_vault(cfg)?;
        let res = vault.prune_stance_arrow(req).map_err(|e| e.to_string());
        let _ = vault.close();
        res
    }
}

fn reclassify_stance_via_cfg(
    cfg: &stet_vault::v8::daemon::VaultRuntimeConfig,
    req: ReclassifyStanceRequest,
) -> Result<ReclassifyStanceOutcome, String> {
    let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
    if let Some(res) = try_daemon_rpc(&cfg.socket_path, "reclassify_stance_arrow", req_json) {
        res
    } else {
        let vault = open_configured_vault(cfg)?;
        let res = vault
            .reclassify_stance_arrow(req)
            .map_err(|e| e.to_string());
        let _ = vault.close();
        res
    }
}

fn print_stance_progress_banner(resp: &ListProposedStancesResponse) {
    println!("Stance Queue (Bridge 2 Track 2B)");
    println!(
        "  Canon (human-verified): prefers={}  rejects={}/100  stet:refines={}/100",
        resp.canon_prefers, resp.canon_rejects, resp.canon_refines
    );
    println!(
        "  Proposed (awaiting):    prefers={}  rejects={}  stet:refines={}",
        resp.proposed_prefers, resp.proposed_rejects, resp.proposed_refines
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StanceReviewAction {
    Canon,
    Prune,
    Reclassify(&'static str),
    ToggleFull,
    Skip,
    Quit,
    Help,
}

fn parse_stance_review_action(raw: &str) -> Option<StanceReviewAction> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "c" | "canon" | "y" | "yes" => Some(StanceReviewAction::Canon),
        "p" | "prune" | "n" | "no" | "d" => Some(StanceReviewAction::Prune),
        "j" | "reject" | "rejects" => Some(StanceReviewAction::Reclassify("rejects")),
        "r" | "refine" | "refines" | "stet:refines" => {
            Some(StanceReviewAction::Reclassify("stet:refines"))
        }
        "e" | "prefer" | "prefers" | "endorse" => Some(StanceReviewAction::Reclassify("prefers")),
        "f" | "full" => Some(StanceReviewAction::ToggleFull),
        "s" | "skip" => Some(StanceReviewAction::Skip),
        "q" | "quit" | "exit" => Some(StanceReviewAction::Quit),
        "?" | "h" | "help" => Some(StanceReviewAction::Help),
        _ => None,
    }
}

fn print_stance_review_card(
    idx: usize,
    total: usize,
    item: &ProposedStanceItem,
    canon_prefers: usize,
    canon_rejects: usize,
    canon_refines: usize,
    show_full: bool,
) {
    let conf_str = item
        .confidence
        .map(|c| format!("{c:.2}"))
        .unwrap_or_else(|| "n/a".into());
    let model_str = item.model.as_deref().unwrap_or("unknown");
    let host_str = item.host.as_deref().unwrap_or("unknown");
    let sess_str = item
        .session_id
        .as_deref()
        .map(|s| truncate_display_chars(s, 24))
        .unwrap_or_else(|| "-".into());
    let arrow_short = truncate_display_chars(&item.arrow_id, 16);

    println!("\n========================================================================");
    println!(
        "[{}/{}] PROPOSED: {}  (conf={}, model={})",
        idx + 1,
        total,
        item.stance,
        conf_str,
        model_str
    );
    println!(
        "Canon progress: prefers={} | rejects={}/100 | stet:refines={}/100",
        canon_prefers, canon_rejects, canon_refines
    );
    println!(
        "Date: {} | Host: {} | Session: {} | Arrow: {}",
        item.date_iso, host_str, sess_str, arrow_short
    );
    if let Some(ref why) = item.rationale {
        println!("Rationale: {why}");
    }
    println!("------------------------------------------------------------------------");
    let asst_len = item.assistant_content.chars().count();
    let asst_view = if show_full {
        item.assistant_content.clone()
    } else {
        truncate_display_chars(&item.assistant_content, 750)
    };
    println!("ASSISTANT PROPOSAL ({asst_len} chars):");
    println!("{asst_view}");
    println!("------------------------------------------------------------------------");
    let user_len = item.user_content.chars().count();
    let user_view = if show_full {
        item.user_content.clone()
    } else {
        truncate_display_chars(&item.user_content, 1_200)
    };
    println!("YOUR REPLY ({user_len} chars):");
    println!("{user_view}");
    println!("------------------------------------------------------------------------");
}

fn bump_canon_counter(
    stance: &str,
    canon_prefers: &mut usize,
    canon_rejects: &mut usize,
    canon_refines: &mut usize,
) {
    match stance {
        "prefers" => *canon_prefers += 1,
        "rejects" => *canon_rejects += 1,
        "stet:refines" => *canon_refines += 1,
        _ => {}
    }
}

fn run_stances_cmd(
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
                   stet stances list [--stance rejects|refines|prefers|all] [--min-confidence <0..1>] [--limit <N>] [--offset <N>]\n  \
                   stet stances review [--stance rejects|refines|prefers|all] [--min-confidence <0..1>] [--limit <N>] [--offset <N>]\n  \
                   stet stances canon <arrow_id>\n  \
                   stet stances prune <arrow_id>\n  \
                   stet stances reclassify <arrow_id> <prefers|rejects|refines> [--rationale <text>]"
            );
            Ok(())
        }
        "list" => {
            let req = parse_stances_list_flags(rest, 20)?;
            let offset = req.offset.unwrap_or(0);
            let stance_desc = req.stance.clone().unwrap_or_else(|| "all".into());
            let min_conf_desc = req
                .min_confidence
                .map(|c| format!("{c:.2}"))
                .unwrap_or_else(|| "any".into());
            let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
            let resp = fetch_proposed_stances(&cfg, req)?;
            if json_out {
                emit_json(&resp)?;
            } else {
                print_stance_progress_banner(&resp);
                if resp.items.is_empty() {
                    println!(
                        "Showing 0 of {} matching [stance={}, min_conf={}]",
                        resp.total_matching, stance_desc, min_conf_desc
                    );
                } else {
                    let start = offset.saturating_add(1);
                    let end = offset.saturating_add(resp.items.len());
                    println!(
                        "Showing {}..{} of {} matching [stance={}, min_conf={}]\n",
                        start, end, resp.total_matching, stance_desc, min_conf_desc
                    );
                    for (i, item) in resp.items.iter().enumerate() {
                        let conf = item
                            .confidence
                            .map(|c| format!("{c:.2}"))
                            .unwrap_or_else(|| "n/a".into());
                        let host = item.host.as_deref().unwrap_or("unknown");
                        println!(
                            "[{}] {}  conf={}  {}  {}  arrow={}",
                            start.saturating_add(i),
                            item.stance,
                            conf,
                            item.date_iso,
                            host,
                            item.arrow_id
                        );
                        if let Some(ref why) = item.rationale {
                            println!("    Why:  {}", compact_one_line(why, 180));
                        }
                        println!(
                            "    Asst: {}",
                            compact_one_line(&item.assistant_content, 140)
                        );
                        println!("    User: {}", compact_one_line(&item.user_content, 140));
                    }
                }
            }
            Ok(())
        }
        "review" => {
            if json_out {
                return Err(
                    "`stet stances review` is interactive; use `stet --json stances list` for JSON output"
                        .into(),
                );
            }
            let req = parse_stances_list_flags(rest, 100)?;
            let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
            let resp = fetch_proposed_stances(&cfg, req)?;
            print_stance_progress_banner(&resp);
            if resp.items.is_empty() {
                println!("\nNo proposed stance arrows match this filter.");
                return Ok(());
            }

            let mut canon_prefers = resp.canon_prefers;
            let mut canon_rejects = resp.canon_rejects;
            let mut canon_refines = resp.canon_refines;
            let mut count_canon = 0usize;
            let mut count_reclassified = 0usize;
            let mut count_reused = 0usize;
            let mut count_pruned = 0usize;
            let mut count_skipped = 0usize;
            let mut resolved_arrows: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut resolved_pairs: std::collections::HashSet<(String, String)> =
                std::collections::HashSet::new();

            let stdin = io::stdin();
            let mut reader = stdin.lock();
            let mut line = String::new();
            let total = resp.items.len();

            'outer: for (idx, item) in resp.items.iter().enumerate() {
                let pair_key = (item.user_node_id.clone(), item.assistant_node_id.clone());
                if resolved_arrows.contains(&item.arrow_id) || resolved_pairs.contains(&pair_key) {
                    continue;
                }
                let mut show_full = false;
                let mut needs_render = true;
                loop {
                    if needs_render {
                        print_stance_review_card(
                            idx,
                            total,
                            item,
                            canon_prefers,
                            canon_rejects,
                            canon_refines,
                            show_full,
                        );
                        needs_render = false;
                    }
                    print!(
                        "[c] Canon ({})  [p] Prune  [j] ->rejects  [r] ->refines  [e] ->prefers  [f] {}  [s] Skip  [q] Quit\n> ",
                        item.stance,
                        if show_full { "Compact" } else { "Full" }
                    );
                    let _ = io::stdout().flush();

                    line.clear();
                    let read_bytes = reader
                        .read_line(&mut line)
                        .map_err(|e| format!("failed reading review input: {e}"))?;
                    if read_bytes == 0 {
                        println!("\n(EOF — ending review session)");
                        break 'outer;
                    }

                    match parse_stance_review_action(&line) {
                        Some(StanceReviewAction::Canon) => {
                            match canonize_stance_via_cfg(&cfg, item.arrow_id.clone()) {
                                Ok(out) => {
                                    resolved_arrows.insert(item.arrow_id.clone());
                                    for pid in &out.pruned_arrow_ids {
                                        resolved_arrows.insert(pid.clone());
                                    }
                                    resolved_pairs.insert(pair_key);
                                    if out.reused_existing_canon {
                                        count_reused += 1;
                                        println!(
                                            "  -> REUSED EXISTING CANON {} ({})",
                                            truncate_display_chars(&out.canon_arrow_id, 16),
                                            out.stance
                                        );
                                    } else {
                                        bump_canon_counter(
                                            &out.stance,
                                            &mut canon_prefers,
                                            &mut canon_rejects,
                                            &mut canon_refines,
                                        );
                                        count_canon += 1;
                                        println!(
                                            "  -> CANONIZED {} as {}",
                                            truncate_display_chars(&out.canon_arrow_id, 16),
                                            out.stance
                                        );
                                    }
                                    break;
                                }
                                Err(err) => {
                                    println!(
                                        "  ! Error canonizing arrow: {err} (enter [s] to skip, retry, or [q] to quit)"
                                    );
                                }
                            }
                        }
                        Some(StanceReviewAction::Prune) => {
                            match prune_stance_via_cfg(&cfg, item.arrow_id.clone()) {
                                Ok(out) => {
                                    resolved_arrows.insert(item.arrow_id.clone());
                                    count_pruned += 1;
                                    println!(
                                        "  -> PRUNED {} (attestation={})",
                                        truncate_display_chars(&out.arrow_id, 16),
                                        truncate_display_chars(&out.attestation_id, 16)
                                    );
                                    break;
                                }
                                Err(err) => {
                                    println!(
                                        "  ! Error pruning arrow: {err} (enter [s] to skip, retry, or [q] to quit)"
                                    );
                                }
                            }
                        }
                        Some(StanceReviewAction::Reclassify(new_stance)) => {
                            match reclassify_stance_via_cfg(
                                &cfg,
                                ReclassifyStanceRequest {
                                    arrow_id: item.arrow_id.clone(),
                                    new_stance: new_stance.to_owned(),
                                    rationale: None,
                                },
                            ) {
                                Ok(out) => {
                                    resolved_arrows.insert(item.arrow_id.clone());
                                    for pid in &out.pruned_arrow_ids {
                                        resolved_arrows.insert(pid.clone());
                                    }
                                    resolved_pairs.insert(pair_key);
                                    if out.reused_existing_canon {
                                        count_reused += 1;
                                        println!(
                                            "  -> REUSED EXISTING CANON {} ({})",
                                            truncate_display_chars(&out.canon_arrow_id, 16),
                                            out.stance
                                        );
                                    } else if out.canonized_in_place {
                                        bump_canon_counter(
                                            &out.stance,
                                            &mut canon_prefers,
                                            &mut canon_rejects,
                                            &mut canon_refines,
                                        );
                                        count_canon += 1;
                                        println!(
                                            "  -> CANONIZED IN PLACE {} as {}",
                                            truncate_display_chars(&out.canon_arrow_id, 16),
                                            out.stance
                                        );
                                    } else {
                                        bump_canon_counter(
                                            &out.stance,
                                            &mut canon_prefers,
                                            &mut canon_rejects,
                                            &mut canon_refines,
                                        );
                                        count_reclassified += 1;
                                        println!(
                                            "  -> RECLASSIFIED {} -> {} (new_canon={})",
                                            item.stance,
                                            out.stance,
                                            truncate_display_chars(&out.canon_arrow_id, 16)
                                        );
                                    }
                                    break;
                                }
                                Err(err) => {
                                    println!(
                                        "  ! Error reclassifying arrow: {err} (enter [s] to skip, retry, or [q] to quit)"
                                    );
                                }
                            }
                        }
                        Some(StanceReviewAction::ToggleFull) => {
                            show_full = !show_full;
                            needs_render = true;
                        }
                        Some(StanceReviewAction::Skip) => {
                            count_skipped += 1;
                            println!("  -> SKIPPED");
                            break;
                        }
                        Some(StanceReviewAction::Quit) => {
                            break 'outer;
                        }
                        Some(StanceReviewAction::Help) => {
                            println!(
                                "  Keys: c=Canon as proposed, p=Prune false positive, j=Reclassify+Canon as rejects, r=Reclassify+Canon as stet:refines, e=Reclassify+Canon as prefers, f=Toggle full text, s=Skip, q=Quit"
                            );
                        }
                        None => {
                            println!(
                                "  Unrecognized input `{}` (enter c, p, j, r, e, f, s, q, or ?)",
                                line.trim()
                            );
                        }
                    }
                }
            }

            println!(
                "\nSession summary: canonized={}, reclassified={}, reused={}, pruned={}, skipped={}",
                count_canon, count_reclassified, count_reused, count_pruned, count_skipped
            );
            if let Ok(fresh) = fetch_proposed_stances(
                &cfg,
                ListProposedStancesRequest {
                    limit: Some(1),
                    ..Default::default()
                },
            ) {
                print_stance_progress_banner(&fresh);
            }
            Ok(())
        }
        "canon" => {
            let arrow_id = rest
                .first()
                .ok_or("`stet stances canon` requires <arrow_id>")?
                .clone();
            if rest.len() > 1 {
                return Err(format!("unexpected extra argument `{}`", rest[1]));
            }
            let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
            let out = canonize_stance_via_cfg(&cfg, arrow_id)?;
            if json_out {
                emit_json(&out)?;
            } else if out.reused_existing_canon {
                println!(
                    "Reused existing Canon stance arrow {} ({}, pruned_stale={})",
                    out.canon_arrow_id,
                    out.stance,
                    out.pruned_arrow_ids.len()
                );
            } else {
                println!(
                    "Canonized stance arrow {} ({}, pruned_stale={})",
                    out.canon_arrow_id,
                    out.stance,
                    out.pruned_arrow_ids.len()
                );
            }
            Ok(())
        }
        "prune" => {
            let arrow_id = rest
                .first()
                .ok_or("`stet stances prune` requires <arrow_id>")?
                .clone();
            if rest.len() > 1 {
                return Err(format!("unexpected extra argument `{}`", rest[1]));
            }
            let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
            let out = prune_stance_via_cfg(&cfg, arrow_id)?;
            if json_out {
                emit_json(&out)?;
            } else {
                println!(
                    "Pruned stance arrow {} (attestation={})",
                    out.arrow_id, out.attestation_id
                );
            }
            Ok(())
        }
        "reclassify" => {
            let arrow_id = rest
                .first()
                .ok_or("`stet stances reclassify` requires <arrow_id> <prefers|rejects|refines>")?
                .clone();
            let new_stance = rest
                .get(1)
                .ok_or("`stet stances reclassify` requires <prefers|rejects|refines>")?
                .clone();
            let mut rationale = None;
            let mut i = 2usize;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--rationale" => {
                        rationale =
                            Some(rest.get(i + 1).ok_or("--rationale requires text")?.clone());
                        i += 2;
                    }
                    other => {
                        return Err(format!(
                            "unknown `stet stances reclassify` option `{other}`"
                        ))
                    }
                }
            }
            let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
            let out = reclassify_stance_via_cfg(
                &cfg,
                ReclassifyStanceRequest {
                    arrow_id,
                    new_stance,
                    rationale,
                },
            )?;
            if json_out {
                emit_json(&out)?;
            } else if out.reused_existing_canon {
                println!(
                    "Reused existing Canon stance arrow {} ({}, pruned={})",
                    out.canon_arrow_id,
                    out.stance,
                    out.pruned_arrow_ids.len()
                );
            } else if out.canonized_in_place {
                println!(
                    "Canonized stance arrow {} in place as {} (pruned_stale={})",
                    out.canon_arrow_id,
                    out.stance,
                    out.pruned_arrow_ids.len()
                );
            } else {
                println!(
                    "Reclassified {} -> {} (new_canon={}, pruned={})",
                    out.original_arrow_id,
                    out.stance,
                    out.canon_arrow_id,
                    out.pruned_arrow_ids.len()
                );
            }
            Ok(())
        }
        other => Err(format!("unknown `stet stances` subcommand `{other}`")),
    }
}

fn run_memosomes_cmd(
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

fn run_arrow_cmd(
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

fn run() -> i32 {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let mut vault_override: Option<PathBuf> = None;
    let mut json_out = false;
    let mut cleaned = Vec::with_capacity(raw_args.len());

    let mut i = 0;
    while i < raw_args.len() {
        // Never intercept `--vault` or `--json` after `--` or after the `wrap` subcommand so
        // wrapped child commands (`stet wrap -- hermes --json`) receive their flags verbatim.
        if raw_args[i] == "--" || cleaned.first().map(String::as_str) == Some("wrap") {
            cleaned.extend(raw_args[i..].iter().cloned());
            break;
        }
        match raw_args[i].as_str() {
            "--vault" => {
                let Some(val) = raw_args.get(i + 1) else {
                    eprintln!("stet: --vault requires a path");
                    return 2;
                };
                vault_override = Some(PathBuf::from(val));
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                cleaned.push(other.to_owned());
                i += 1;
            }
        }
    }

    let Some(cmd) = cleaned.first().map(String::as_str) else {
        print_top_help();
        return 0;
    };
    let rest = &cleaned[1..];

    let outcome: Result<(), String> = match cmd {
        "-h" | "--help" | "help" => {
            print_top_help();
            Ok(())
        }
        "-V" | "--version" | "version" => {
            if json_out {
                let _ = emit_json(&Value::Object(
                    [
                        ("name".into(), "stet".into()),
                        ("version".into(), VERSION.into()),
                    ]
                    .into_iter()
                    .collect(),
                ));
            } else {
                println!("stet {VERSION}");
            }
            Ok(())
        }
        "daemon" => return run_with_cli_args(vault_override.as_deref(), rest, true),
        "mcp" => {
            let sock = vault_override.as_ref().map(|p| {
                if p.is_dir() {
                    p.join("vault.sock")
                } else {
                    p.parent()
                        .filter(|d| !d.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."))
                        .join("vault.sock")
                }
            });
            let mut opts = stet_mcp::McpRunOptions::from_env();
            if sock.is_some() {
                opts.vault_socket = sock;
            }
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--surface" => {
                        let Some(val) = rest.get(i + 1) else {
                            eprintln!("stet mcp: --surface requires thought|code|all");
                            return 1;
                        };
                        let Some(surf) = stet_mcp::McpSurface::parse(val) else {
                            eprintln!(
                                "stet mcp: unknown --surface `{val}` (expected thought|code|all)"
                            );
                            return 1;
                        };
                        opts.surface = surf;
                        i += 2;
                    }
                    "--advertise" => {
                        let Some(val) = rest.get(i + 1) else {
                            eprintln!("stet mcp: --advertise requires core|full");
                            return 1;
                        };
                        let Some(mode) = stet_mcp::McpAdvertiseMode::parse(val) else {
                            eprintln!("stet mcp: unknown --advertise `{val}` (expected core|full)");
                            return 1;
                        };
                        opts.advertise = mode;
                        i += 2;
                    }
                    "--code-socket" => {
                        let Some(val) = rest.get(i + 1) else {
                            eprintln!("stet mcp: --code-socket requires a path");
                            return 1;
                        };
                        opts.code_socket = Some(PathBuf::from(val));
                        i += 2;
                    }
                    "--remote" => {
                        let Some(val) = rest.get(i + 1) else {
                            eprintln!(
                                "stet mcp: --remote requires an https:// (or loopback http://) URL"
                            );
                            return 1;
                        };
                        opts.remote_url = Some(val.clone());
                        i += 2;
                    }
                    "--token-env" => {
                        let Some(val) = rest.get(i + 1) else {
                            eprintln!("stet mcp: --token-env requires an env var name");
                            return 1;
                        };
                        opts.remote_token_env = Some(val.clone());
                        i += 2;
                    }
                    other => {
                        eprintln!("stet mcp: unknown flag `{other}`");
                        return 1;
                    }
                }
            }
            return stet_mcp::run_mcp_stdio_with_options(opts);
        }
        "ingest" => run_ingest_cmd(vault_override.as_deref(), json_out, rest),
        "project" => project::run_project_cmd(vault_override.as_deref(), json_out, rest),
        #[cfg(feature = "code")]
        "code" => code::run_code_cmd(vault_override.as_deref(), json_out, rest),
        "sensor" => sensor::run_sensor_cmd(vault_override.as_deref(), json_out, rest),
        "wrap" => return wrap::run_wrap_cmd(vault_override.as_deref(), json_out, rest),
        "compile" => run_compile_cmd(vault_override.as_deref(), json_out, rest),
        "analyze" => run_analyze_cmd(vault_override.as_deref(), json_out, rest),
        "doctor" => run_doctor_cmd(vault_override.as_deref(), json_out, rest),
        "crawl" => run_crawl_cmd(vault_override.as_deref(), json_out, rest),
        "flag" => run_flag_cmd(vault_override.as_deref(), json_out, rest),
        "drone" => run_drone_cmd(vault_override.as_deref(), json_out, rest),
        "stances" => run_stances_cmd(vault_override.as_deref(), json_out, rest),
        "memosomes" => run_memosomes_cmd(vault_override.as_deref(), json_out, rest),
        "arrow" => run_arrow_cmd(vault_override.as_deref(), json_out, rest),
        "models" => run_models_cmd(vault_override.as_deref(), json_out, rest),
        "census" => run_census_cmd(vault_override.as_deref(), json_out, rest),
        "export" => run_export_cmd(vault_override.as_deref(), json_out, rest),
        "import" => run_import_cmd(vault_override.as_deref(), json_out, rest),
        "backup" => run_backup_cmd(vault_override.as_deref(), json_out, rest),
        "restore" => run_restore_cmd(vault_override.as_deref(), json_out, rest),
        "keychain" => run_keychain_cmd(vault_override.as_deref(), json_out, rest),
        "setup" => run_setup_cmd(vault_override.as_deref(), json_out, rest),
        "serve" => run_serve_cmd(vault_override.as_deref(), json_out, rest),
        other => Err(format!("unknown subcommand `{other}` (run `stet --help`)")),
    };

    match outcome {
        Ok(()) => 0,
        Err(error) => {
            if json_out {
                let _ = emit_json(&json!({"ok": false, "error": error}));
            } else {
                eprintln!("stet: {error}");
            }
            1
        }
    }
}

fn main() {
    std::process::exit(run());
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

    #[test]
    fn stances_list_flags_validation() {
        let ok = parse_stances_list_flags(
            &[
                "--stance".into(),
                "rejects".into(),
                "--min-confidence".into(),
                "0.85".into(),
                "--limit".into(),
                "40".into(),
                "--offset".into(),
                "10".into(),
            ],
            20,
        )
        .expect("valid flags");
        assert_eq!(ok.stance.as_deref(), Some("rejects"));
        assert_eq!(ok.min_confidence, Some(0.85));
        assert_eq!(ok.limit, Some(40));
        assert_eq!(ok.offset, Some(10));

        assert!(parse_stances_list_flags(&["--limit".into(), "0".into()], 20).is_err());
        assert!(parse_stances_list_flags(&["--min-confidence".into(), "1.2".into()], 20).is_err());
        assert!(parse_stances_list_flags(&["--min-confidence".into(), "NaN".into()], 20).is_err());
        assert!(parse_stances_list_flags(&["--bogus".into()], 20).is_err());
    }

    #[test]
    fn stances_review_action_parser_and_json_rejection() {
        assert_eq!(
            parse_stance_review_action("c"),
            Some(StanceReviewAction::Canon)
        );
        assert_eq!(
            parse_stance_review_action("P"),
            Some(StanceReviewAction::Prune)
        );
        assert_eq!(
            parse_stance_review_action("j"),
            Some(StanceReviewAction::Reclassify("rejects"))
        );
        assert_eq!(
            parse_stance_review_action("r"),
            Some(StanceReviewAction::Reclassify("stet:refines"))
        );
        assert_eq!(
            parse_stance_review_action("e"),
            Some(StanceReviewAction::Reclassify("prefers"))
        );
        assert_eq!(
            parse_stance_review_action("f"),
            Some(StanceReviewAction::ToggleFull)
        );
        assert_eq!(
            parse_stance_review_action("s"),
            Some(StanceReviewAction::Skip)
        );
        assert_eq!(
            parse_stance_review_action("q"),
            Some(StanceReviewAction::Quit)
        );
        assert_eq!(parse_stance_review_action(""), None);

        let err =
            run_stances_cmd(None, true, &["review".into()]).expect_err("review must reject --json");
        assert!(err.contains("interactive"));
    }
}
