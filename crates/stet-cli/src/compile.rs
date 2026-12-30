//! `stet compile` and `stet analyze` — L2.5 self-wiring, embeddings, densification, stances, themes, and essay decomposition.

use std::path::Path;

use serde_json::{json, Value};
use stet_vault::v8::daemon::{open_configured_vault, resolve_vault_runtime_config};
use stet_vault::v8::{
    CompileOntologyOutcome, CompileStancesOutcome, CompileStancesRequest, CompileThemesOutcome,
    CompileThemesRequest, DensifyGraphOutcome, DensifyGraphRequest, ReanalyzeTasteOutcome,
    ReanalyzeTasteRequest,
};

use crate::{emit_json, try_daemon_rpc, try_daemon_rpc_with_timeout};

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

fn print_taste_summary(outcome: &ReanalyzeTasteOutcome) {
    let snap = outcome
        .snapshot
        .as_ref()
        .map(|s| s.snapshot_id.as_str())
        .unwrap_or("(none)");
    println!(
        "Taste profile reanalysis: analyzed={} reason={} snapshot={snap}",
        outcome.analyzed, outcome.reason
    );
}

pub(crate) fn run_compile_cmd(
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
    let mut taste = false;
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
                    "Usage: stet compile [--llm] [--synthesize-memes] [--embed] [--densify] [--prune-wrappers] [--meme-sim <F>] [--knn-sim <F>] [--stances] [--themes] [--taste] [--min-scopes <N>] [--force] [--limit <N>] [--align] [--dry-run]"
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
            "--taste" => {
                taste = true;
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
    let build_taste_request = || ReanalyzeTasteRequest {
        scope: Some("global".into()),
        scope_ref: None,
        manual: force,
    };
    let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
    if taste && !stances && !themes && !densify && !embed && !llm && !synthesize_memes && !align {
        let req = build_taste_request();
        let req_json = serde_json::to_value(&req).map_err(|e| e.to_string())?;
        let outcome: ReanalyzeTasteOutcome = if let Some(res) =
            try_daemon_rpc_with_timeout(&cfg.socket_path, "reanalyze_taste", req_json, None)
        {
            res?
        } else {
            let vault = open_configured_vault(&cfg)?;
            let res = vault.reanalyze_taste(req).map_err(|e| e.to_string());
            let _ = vault.close();
            res?
        };
        if json_out {
            emit_json(&outcome)?;
        } else {
            print_taste_summary(&outcome);
        }
        return Ok(());
    }
    if stances && !themes && !densify && !embed && !llm && !synthesize_memes && !align && !taste {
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

pub(crate) fn run_analyze_cmd(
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
