//! `stet stances` — list, interactively review, canonize, prune, or reclassify proposed stance arrows.

use std::io::{self, BufRead, Write};
use std::path::Path;

use stet_vault::v8::daemon::{open_configured_vault, resolve_vault_runtime_config};
use stet_vault::v8::{
    CanonizeStanceRequest, ListProposedStancesRequest, ListProposedStancesResponse,
    ProposedStanceItem, PruneStanceOutcome, PruneStanceRequest, ReclassifyStanceOutcome,
    ReclassifyStanceRequest,
};

use crate::{emit_json, try_daemon_rpc};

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

pub(crate) fn run_stances_cmd(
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

#[cfg(test)]
mod tests {
    use super::*;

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
