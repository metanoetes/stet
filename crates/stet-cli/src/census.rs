//! `stet census` — Genesis Census v1 seeding, voting, Living Credo rendering, and peer diff.

use std::path::{Path, PathBuf};

use serde_json::json;
use stet_vault::v8::census::{
    diff_census_jsonl, find_census_prompt, CensusAnswerMode, CensusAnswerOutcome,
    CensusAnswerRequest, CensusDiffReport, CensusPreference, CensusState, CredoFormat, LivingCredo,
};
use stet_vault::v8::daemon::{open_configured_vault, resolve_vault_runtime_config};
use stet_vault::v8::Visibility;

use crate::{emit_json, parse_visibility, read_path_or_stdin, try_daemon_rpc, write_out_or_print};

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

pub(crate) fn run_census_cmd(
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
