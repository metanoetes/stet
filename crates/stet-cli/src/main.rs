//! `stet` — the unified Stet Protocol Engine CLI (`stet/v1`).
//!
//! Subcommands:
//! - `stet daemon`   : Own the SQLCipher vault, root seed, and owner-only IPC socket (`vault.sock`)
//! - `stet mcp`      : Zero-key stdio MCP server talking only to `vault.sock` / `code.sock`
//! - `stet ingest`   : Deterministic turn, Markdown, and text ingestion
//! - `stet census`   : 30-prompt *Genesis Census v1* onboarding, Living Credo, and peer diff
//! - `stet export`   : Export verified `.stet.jsonl`, NIP-01 Nostr events, or Living Credo
//! - `stet import`   : Verify and import `.stet.jsonl` or NIP-01 Nostr events under a peer slice
//! - `stet setup`    : One-command MCP host configuration (`claude-code`, `cursor`, `antigravity`, `codex`, `dsh`)
//! - `stet serve`    : Standalone localhost web studio & `/api/stet-v8` HTTP host

mod census;
mod cjk;
#[cfg(feature = "code")]
mod code;
mod compile;
mod ingest;
mod memome;
mod models;
mod ops;
mod project;
mod rpc;
mod sensor;
mod serve;
mod setup;
mod stances;
mod wire;
mod wrap;

use std::env;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use stet_vault::v8::daemon::run_with_cli_args;

pub(crate) use rpc::{
    emit_json, parse_visibility, read_path_or_stdin, try_daemon_rpc, try_daemon_rpc_with_timeout,
    write_out_or_print,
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
           doctor          Run deterministic full-graph invariant health audit (and safe --fix repairs)\n  \
           audit-epistemic Run read-only Weiqi-Gauge epistemic integrity & topology audit\n  \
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
            if let Err(err) = opts.apply_cli_args("stet mcp", rest) {
                eprintln!("{err}");
                return 1;
            }
            return stet_mcp::run_mcp_stdio_with_options(opts);
        }
        "ingest" => ops::run_ingest_cmd(vault_override.as_deref(), json_out, rest),
        "project" => project::run_project_cmd(vault_override.as_deref(), json_out, rest),
        #[cfg(feature = "code")]
        "code" => code::run_code_cmd(vault_override.as_deref(), json_out, rest),
        "sensor" => sensor::run_sensor_cmd(vault_override.as_deref(), json_out, rest),
        "wrap" => return wrap::run_wrap_cmd(vault_override.as_deref(), json_out, rest),
        "compile" => compile::run_compile_cmd(vault_override.as_deref(), json_out, rest),
        "analyze" => compile::run_analyze_cmd(vault_override.as_deref(), json_out, rest),
        "doctor" => ops::run_doctor_cmd(vault_override.as_deref(), json_out, rest),
        "audit-epistemic" => {
            ops::run_audit_epistemic_cmd(vault_override.as_deref(), json_out, rest)
        }
        "crawl" => memome::run_crawl_cmd(vault_override.as_deref(), json_out, rest),
        "flag" => memome::run_flag_cmd(vault_override.as_deref(), json_out, rest),
        "drone" => memome::run_drone_cmd(vault_override.as_deref(), json_out, rest),
        "stances" => stances::run_stances_cmd(vault_override.as_deref(), json_out, rest),
        "memosomes" => memome::run_memosomes_cmd(vault_override.as_deref(), json_out, rest),
        "arrow" => memome::run_arrow_cmd(vault_override.as_deref(), json_out, rest),
        "models" => models::run_models_cmd(vault_override.as_deref(), json_out, rest),
        "census" => census::run_census_cmd(vault_override.as_deref(), json_out, rest),
        "export" => wire::run_export_cmd(vault_override.as_deref(), json_out, rest),
        "import" => wire::run_import_cmd(vault_override.as_deref(), json_out, rest),
        "backup" => ops::run_backup_cmd(vault_override.as_deref(), json_out, rest),
        "restore" => ops::run_restore_cmd(vault_override.as_deref(), json_out, rest),
        "keychain" => ops::run_keychain_cmd(vault_override.as_deref(), json_out, rest),
        "setup" => ops::run_setup_cmd(vault_override.as_deref(), json_out, rest),
        "serve" => ops::run_serve_cmd(vault_override.as_deref(), json_out, rest),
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
