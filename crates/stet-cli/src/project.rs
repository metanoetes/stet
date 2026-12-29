//! `stet project` — Plane 2 project & engineering memory CLI (`init`, `record`, `brief`,
//! `list`, `export-md`, `promote`, `demote`) plus idempotent `~/.gstack/` artifact ingestion.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Value};

use stet_vault::v8::daemon::{open_configured_vault, resolve_vault_runtime_config};
use stet_vault::v8::{
    discover_project_slug_from_dir, normalize_project_slug, sanitize_slug_candidate,
    ListProjectsResponse, Node, ProjectCodeRefInput, ProjectNoteKind, RecordProjectNoteOutcome,
    RecordProjectNoteRequest, RenderProjectMarkdownRequest, RenderProjectMarkdownResponse,
    SetProjectThoughtFieldVisibilityRequest, TopicBrief, TopicBriefRequest, TopologyLens,
    Visibility,
};

use crate::{emit_json, parse_visibility, read_path_or_stdin, try_daemon_rpc};

#[derive(Debug, Serialize)]
pub struct GstackImportReport {
    pub dir: String,
    pub scanned_files: usize,
    pub imported: usize,
    pub skipped_duplicates: usize,
    pub skipped_empty: usize,
    pub projects: Vec<String>,
}

fn print_project_help() {
    println!(
        "Usage:\n  \
           stet project init [slug] [--dir <path>]\n  \
           stet project record --kind <decision|outcome|retro|invariant|session_summary|plan> [OPTIONS] <body|->\n  \
           stet project brief <query> [--project <slug>] [--lens <default|spar|crossover|lineage>] [--include-human-prompts]\n  \
           stet project list\n  \
           stet project export-md [--project <slug>] [--out <path>]\n  \
           stet project promote <node_id>   # expose human project note in Plane 1 (solo)\n  \
           stet project demote <node_id>    # hide project note from Plane 1 (solo)\n\n\
         RECORD OPTIONS:\n  \
           --project <slug>              Project slug (default: discovered from .stet-project / git)\n  \
           --title <text>                Optional short title\n  \
           --code-ref <path[#sym][@sha]> Soft code reference (repeatable)\n  \
           --supersedes <node_id>        Prior decision node ID superseded by this note (repeatable)\n  \
           --contradicts <node_id>       Conflicting node ID (repeatable)\n  \
           --supports <node_id>          Supported node ID (repeatable)\n  \
           --tag <meme>                  Associative #tag anchor (repeatable)\n  \
           --source-ref <ref>            Optional idempotency key\n  \
           --visibility <v>              staged (default) | public | obfuscated | vault_only\n  \
           --thought-field-visible       Also include this human note in Plane 1 (solo)\n  \
           --bot [--model <id>]          Record as derived bot actor instead of human root"
    );
}

fn resolve_project_slug(explicit: Option<&str>) -> Result<String, String> {
    if let Some(raw) = explicit {
        return normalize_project_slug(raw).map_err(|e| e.to_string());
    }
    let cwd = env::current_dir().map_err(|e| format!("cannot read cwd: {e}"))?;
    discover_project_slug_from_dir(&cwd).ok_or_else(|| {
        "could not infer project slug from cwd (pass --project <slug> or run `stet project init`)"
            .into()
    })
}

pub fn run_project_cmd(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_project_help();
        return Ok(());
    }
    match args[0].as_str() {
        "init" => run_init(json_out, &args[1..]),
        "record" => run_record(vault_override, json_out, &args[1..]),
        "brief" => run_brief(vault_override, json_out, &args[1..]),
        "list" => run_list(vault_override, json_out),
        "export-md" => run_export_md(vault_override, json_out, &args[1..]),
        "promote" => run_set_tfv(vault_override, json_out, &args[1..], true),
        "demote" => run_set_tfv(vault_override, json_out, &args[1..], false),
        other => Err(format!(
            "unknown `stet project` subcommand `{other}` (run `stet project --help`)"
        )),
    }
}

fn run_init(json_out: bool, args: &[String]) -> Result<(), String> {
    let mut slug_arg: Option<String> = None;
    let mut dir_arg: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_project_help();
                return Ok(());
            }
            "--dir" => {
                let val = args.get(i + 1).ok_or("--dir requires a path")?;
                dir_arg = Some(PathBuf::from(val));
                i += 2;
            }
            raw if raw.starts_with('-') => return Err(format!("unknown flag `{raw}`")),
            raw => {
                if slug_arg.is_some() {
                    return Err("unexpected extra positional argument".into());
                }
                slug_arg = Some(raw.to_owned());
                i += 1;
            }
        }
    }
    let dir = match dir_arg {
        Some(p) => p,
        None => env::current_dir().map_err(|e| format!("cannot read cwd: {e}"))?,
    };
    let slug = match slug_arg {
        Some(raw) => normalize_project_slug(&raw).map_err(|e| e.to_string())?,
        None => discover_project_slug_from_dir(&dir)
            .ok_or_else(|| "cannot infer slug from directory; pass an explicit slug".to_owned())?,
    };
    let pin_path = dir.join(".stet-project");
    fs::write(&pin_path, format!("{slug}\n"))
        .map_err(|e| format!("failed writing {}: {e}", pin_path.display()))?;
    if json_out {
        emit_json(&json!({
            "ok": true,
            "project": slug,
            "pin_path": pin_path.display().to_string(),
        }))
    } else {
        println!("Pinned project `{slug}` at {}", pin_path.display());
        Ok(())
    }
}

fn run_record(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut project_arg: Option<String> = None;
    let mut note_kind: Option<ProjectNoteKind> = None;
    let mut title: Option<String> = None;
    let mut code_refs: Vec<ProjectCodeRefInput> = Vec::new();
    let mut supersedes: Vec<String> = Vec::new();
    let mut contradicts: Vec<String> = Vec::new();
    let mut supports: Vec<String> = Vec::new();
    let mut tags: Vec<String> = Vec::new();
    let mut source_ref: Option<String> = None;
    let mut visibility: Option<Visibility> = None;
    let mut thought_field_visible: Option<bool> = None;
    let mut as_human = true;
    let mut model: Option<String> = None;
    let mut body_parts: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_project_help();
                return Ok(());
            }
            "--project" => {
                project_arg = Some(args.get(i + 1).ok_or("--project requires a slug")?.clone());
                i += 2;
            }
            "--kind" => {
                let raw = args.get(i + 1).ok_or("--kind requires a value")?;
                note_kind = Some(ProjectNoteKind::parse(raw).ok_or_else(|| {
                    format!(
                        "unknown --kind `{raw}` (expected decision|outcome|retro|invariant|session_summary|plan)"
                    )
                })?);
                i += 2;
            }
            "--title" => {
                title = Some(args.get(i + 1).ok_or("--title requires text")?.clone());
                i += 2;
            }
            "--code-ref" => {
                let raw = args.get(i + 1).ok_or("--code-ref requires path[#sym]")?;
                code_refs
                    .push(ProjectCodeRefInput::parse_shorthand(raw).map_err(|e| e.to_string())?);
                i += 2;
            }
            "--supersedes" => {
                supersedes.push(
                    args.get(i + 1)
                        .ok_or("--supersedes requires a node id")?
                        .clone(),
                );
                i += 2;
            }
            "--contradicts" => {
                contradicts.push(
                    args.get(i + 1)
                        .ok_or("--contradicts requires a node id")?
                        .clone(),
                );
                i += 2;
            }
            "--supports" => {
                supports.push(
                    args.get(i + 1)
                        .ok_or("--supports requires a node id")?
                        .clone(),
                );
                i += 2;
            }
            "--tag" => {
                tags.push(args.get(i + 1).ok_or("--tag requires a value")?.clone());
                i += 2;
            }
            "--source-ref" => {
                source_ref = Some(
                    args.get(i + 1)
                        .ok_or("--source-ref requires a value")?
                        .clone(),
                );
                i += 2;
            }
            "--visibility" => {
                let raw = args.get(i + 1).ok_or("--visibility requires a value")?;
                visibility = Some(parse_visibility(raw)?);
                i += 2;
            }
            "--thought-field-visible" => {
                thought_field_visible = Some(true);
                i += 1;
            }
            "--bot" => {
                as_human = false;
                i += 1;
            }
            "--model" => {
                model = Some(args.get(i + 1).ok_or("--model requires a value")?.clone());
                i += 2;
            }
            "--" => {
                body_parts.extend(args[i + 1..].iter().cloned());
                break;
            }
            raw if raw.starts_with('-') && raw != "-" => {
                return Err(format!("unknown flag `{raw}`"));
            }
            raw => {
                body_parts.push(raw.to_owned());
                i += 1;
            }
        }
    }

    let project = resolve_project_slug(project_arg.as_deref())?;
    let note_kind = note_kind.unwrap_or(ProjectNoteKind::Decision);
    let content = if body_parts.is_empty() || (body_parts.len() == 1 && body_parts[0] == "-") {
        read_path_or_stdin("-")?
    } else if body_parts.len() == 1 && Path::new(&body_parts[0]).is_file() {
        read_path_or_stdin(&body_parts[0])?
    } else {
        body_parts.join(" ")
    };

    let req = RecordProjectNoteRequest {
        project,
        note_kind,
        title,
        content,
        code_refs,
        supersedes,
        contradicts,
        supports,
        tags,
        source_ref,
        visibility,
        thought_field_visible,
        as_human,
        model,
        created_at: None,
    };

    let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
    let outcome: RecordProjectNoteOutcome = match try_daemon_rpc(
        &cfg.socket_path,
        "record_project_note",
        serde_json::to_value(&req).map_err(|e| e.to_string())?,
    ) {
        Some(res) => res?,
        None => {
            let vault = open_configured_vault(&cfg)?;
            let out = vault.record_project_note(req).map_err(|e| e.to_string())?;
            let _ = vault.close();
            out
        }
    };

    if json_out {
        emit_json(&outcome)
    } else {
        let short = &outcome.node.id[..outcome.node.id.len().min(12)];
        println!(
            "{} project `{}` {} `{short}` (refs={}, arrows={})",
            if outcome.created {
                "Recorded"
            } else {
                "Reused"
            },
            outcome.project,
            outcome.note_kind.as_str(),
            outcome.code_refs.len(),
            outcome.arrows.len()
        );
        Ok(())
    }
}

fn run_brief(vault_override: Option<&Path>, json_out: bool, args: &[String]) -> Result<(), String> {
    let mut project_arg: Option<String> = None;
    let mut lens: Option<TopologyLens> = None;
    let mut include_human_prompts = false;
    let mut query_parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_project_help();
                return Ok(());
            }
            "--project" => {
                project_arg = Some(args.get(i + 1).ok_or("--project requires a slug")?.clone());
                i += 2;
            }
            "--lens" => {
                let raw = args.get(i + 1).ok_or("--lens requires a value")?;
                lens = Some(
                    TopologyLens::parse(raw).ok_or_else(|| format!("unknown --lens `{raw}`"))?,
                );
                i += 2;
            }
            "--include-human-prompts" => {
                include_human_prompts = true;
                i += 1;
            }
            raw if raw.starts_with('-') => return Err(format!("unknown flag `{raw}`")),
            raw => {
                query_parts.push(raw.to_owned());
                i += 1;
            }
        }
    }
    let query = query_parts.join(" ");
    if query.trim().is_empty() {
        return Err("stet project brief requires a <query>".into());
    }
    let slug = resolve_project_slug(project_arg.as_deref())?;
    let req = TopicBriefRequest {
        query,
        slice_id: Some(format!("project:{slug}")),
        peer_slice_id: None,
        lens,
        as_of: None,
        max_canon: Some(10),
        model: None,
        exclude_session_id: None,
    };
    let mut rpc_payload = serde_json::to_value(&req).map_err(|e| e.to_string())?;
    if include_human_prompts {
        if let Some(map) = rpc_payload.as_object_mut() {
            map.insert("include_human_prompts".into(), json!(true));
        }
    }
    let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
    let brief: TopicBrief = match try_daemon_rpc(&cfg.socket_path, "get_topic_brief", rpc_payload) {
        Some(res) => res?,
        None => {
            let vault = open_configured_vault(&cfg)?;
            let out = vault
                .get_topic_brief_with_options(req, include_human_prompts)
                .map_err(|e| e.to_string())?;
            let _ = vault.close();
            out
        }
    };

    if json_out {
        emit_json(&brief)
    } else {
        println!(
            "Project brief `{}` (abstained={}, watermark={})",
            brief.slice_id, brief.abstained, brief.subgraph_watermark
        );
        for item in &brief.live_canon {
            let short = &item.node_id[..item.node_id.len().min(12)];
            println!(
                "  [canon {short}] {}",
                item.content.lines().next().unwrap_or("")
            );
        }
        for item in &brief.working_syntheses {
            let short = &item.node_id[..item.node_id.len().min(12)];
            println!("  [synth {short}] {}", item.excerpt);
        }
        if !brief.open_tensions.is_empty() {
            println!("  Open tensions: {}", brief.open_tensions.len());
        }
        Ok(())
    }
}

fn run_list(vault_override: Option<&Path>, json_out: bool) -> Result<(), String> {
    let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
    let resp: ListProjectsResponse =
        match try_daemon_rpc(&cfg.socket_path, "list_projects", json!({})) {
            Some(res) => res?,
            None => {
                let vault = open_configured_vault(&cfg)?;
                let out = vault.list_projects().map_err(|e| e.to_string())?;
                let _ = vault.close();
                out
            }
        };
    if json_out {
        emit_json(&resp)
    } else if resp.projects.is_empty() {
        println!("No Plane 2 projects recorded yet.");
        Ok(())
    } else {
        for p in &resp.projects {
            println!(
                "{:<24} notes={} code_refs={}",
                p.project, p.total_notes, p.code_ref_count
            );
        }
        Ok(())
    }
}

fn existing_watermark(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    for line in text.lines().take(16) {
        if let Some(rest) = line.strip_prefix("subgraph_watermark:") {
            return Some(rest.trim().to_owned());
        }
    }
    None
}

fn run_export_md(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
) -> Result<(), String> {
    let mut project_arg: Option<String> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_project_help();
                return Ok(());
            }
            "--project" => {
                project_arg = Some(args.get(i + 1).ok_or("--project requires a slug")?.clone());
                i += 2;
            }
            "--out" => {
                out_path = Some(PathBuf::from(
                    args.get(i + 1).ok_or("--out requires a path")?,
                ));
                i += 2;
            }
            raw => return Err(format!("unknown flag `{raw}`")),
        }
    }
    let project = resolve_project_slug(project_arg.as_deref())?;
    let req = RenderProjectMarkdownRequest {
        project: project.clone(),
        as_of: None,
    };
    let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
    let resp: RenderProjectMarkdownResponse = match try_daemon_rpc(
        &cfg.socket_path,
        "render_project_markdown",
        serde_json::to_value(&req).map_err(|e| e.to_string())?,
    ) {
        Some(res) => res?,
        None => {
            let vault = open_configured_vault(&cfg)?;
            let out = vault
                .render_project_markdown(req)
                .map_err(|e| e.to_string())?;
            let _ = vault.close();
            out
        }
    };

    let mut unchanged = false;
    if let Some(ref path) = out_path {
        if existing_watermark(path).as_deref() == Some(resp.subgraph_watermark.as_str()) {
            unchanged = true;
        } else {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
                }
            }
            let tmp = path.with_extension("md.tmp");
            fs::write(&tmp, &resp.markdown)
                .map_err(|e| format!("failed writing {}: {e}", tmp.display()))?;
            fs::rename(&tmp, path)
                .map_err(|e| format!("failed renaming {}: {e}", path.display()))?;
        }
    }

    if json_out {
        emit_json(&json!({
            "project": resp.project,
            "subgraph_watermark": resp.subgraph_watermark,
            "live_count": resp.live_count,
            "superseded_count": resp.superseded_count,
            "tension_count": resp.tension_count,
            "out": out_path.as_ref().map(|p| p.display().to_string()),
            "unchanged": unchanged,
            "markdown": if out_path.is_none() { Value::String(resp.markdown) } else { Value::Null },
        }))
    } else if let Some(path) = out_path {
        println!(
            "{} {} (watermark={}, live={}, superseded={})",
            if unchanged { "Unchanged" } else { "Wrote" },
            path.display(),
            resp.subgraph_watermark,
            resp.live_count,
            resp.superseded_count
        );
        Ok(())
    } else {
        print!("{}", resp.markdown);
        Ok(())
    }
}

fn run_set_tfv(
    vault_override: Option<&Path>,
    json_out: bool,
    args: &[String],
    visible: bool,
) -> Result<(), String> {
    let node_id = args
        .first()
        .map(String::as_str)
        .filter(|s| !s.starts_with('-'))
        .ok_or_else(|| "requires <node_id>".to_owned())?
        .to_owned();
    let req = SetProjectThoughtFieldVisibilityRequest {
        node_id,
        thought_field_visible: visible,
    };
    let cfg = resolve_vault_runtime_config(vault_override, None, false)?;
    let node: Node = match try_daemon_rpc(
        &cfg.socket_path,
        "set_project_thought_field_visibility",
        serde_json::to_value(&req).map_err(|e| e.to_string())?,
    ) {
        Some(res) => res?,
        None => {
            let vault = open_configured_vault(&cfg)?;
            let out = vault
                .set_project_thought_field_visibility(req)
                .map_err(|e| e.to_string())?;
            let _ = vault.close();
            out
        }
    };
    if json_out {
        emit_json(&json!({
            "ok": true,
            "node_id": node.id,
            "thought_field_visible": visible,
        }))
    } else {
        println!(
            "Updated `{}` thought_field_visible={visible}",
            &node.id[..node.id.len().min(12)]
        );
        Ok(())
    }
}

fn infer_gstack_note_kind(rel_path: &str) -> ProjectNoteKind {
    let lower = rel_path.to_ascii_lowercase();
    if lower.contains("retro") || lower.contains("postmortem") {
        ProjectNoteKind::Retro
    } else if lower.contains("plan") || lower.contains("design") || lower.contains("spec") {
        ProjectNoteKind::Plan
    } else if lower.contains("decision") || lower.contains("adr") {
        ProjectNoteKind::Decision
    } else if lower.contains("learning") || lower.contains("outcome") || lower.contains("qa") {
        ProjectNoteKind::Outcome
    } else {
        ProjectNoteKind::SessionSummary
    }
}

fn infer_gstack_project_slug(rel_path: &str, explicit_project: Option<&str>) -> String {
    if let Some(p) = explicit_project {
        if let Ok(slug) = normalize_project_slug(p) {
            return slug;
        }
    }
    // `~/.gstack/projects/<slug>/...` -> `<slug>`
    let parts: Vec<&str> = rel_path.split('/').filter(|s| !s.is_empty()).collect();
    if let Some(pos) = parts.iter().position(|p| *p == "projects") {
        if let Some(candidate) = parts.get(pos + 1) {
            if let Some(slug) = sanitize_slug_candidate(candidate) {
                return slug;
            }
        }
    }
    if parts.len() >= 2 {
        if let Some(slug) = sanitize_slug_candidate(parts[0]) {
            if !matches!(slug.as_str(), "transcripts" | "cache" | "bin" | "logs") {
                return slug;
            }
        }
    }
    "gstack".to_owned()
}

fn collect_markdown_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    paths.sort();
    for path in paths {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with('.') || matches!(name, "node_modules" | "bin" | "cache" | "transcripts")
        {
            continue;
        }
        if path.is_dir() {
            collect_markdown_files(&path, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            out.push(path);
        }
    }
}

/// Idempotently import curated `~/.gstack/` Markdown artifacts into Plane 2 (`v8_project_nodes`).
pub fn import_gstack_artifacts(
    vault_override: Option<&Path>,
    dir_override: Option<&Path>,
    project_override: Option<&str>,
) -> Result<GstackImportReport, String> {
    let root = match dir_override {
        Some(p) => p.to_path_buf(),
        None => PathBuf::from(env::var("HOME").unwrap_or_else(|_| ".".into())).join(".gstack"),
    };
    if !root.is_dir() {
        return Err(format!(
            "gstack directory does not exist: {}",
            root.display()
        ));
    }
    let mut files = Vec::new();
    collect_markdown_files(&root, &mut files);

    let cfg = resolve_vault_runtime_config(vault_override, None, true)?;
    let use_daemon = cfg.socket_path.exists();
    let offline_vault = if use_daemon {
        None
    } else {
        Some(open_configured_vault(&cfg)?)
    };

    let mut imported = 0usize;
    let mut skipped_duplicates = 0usize;
    let mut skipped_empty = 0usize;
    let mut projects_seen = std::collections::BTreeSet::new();

    for file in &files {
        let Ok(raw) = fs::read_to_string(file) else {
            skipped_empty += 1;
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            skipped_empty += 1;
            continue;
        }
        let rel = file
            .strip_prefix(&root)
            .unwrap_or(file)
            .to_string_lossy()
            .replace('\\', "/");
        let project = infer_gstack_project_slug(&rel, project_override);
        let note_kind = infer_gstack_note_kind(&rel);
        let title = trimmed
            .lines()
            .find_map(|l| l.trim().strip_prefix("# ").map(str::trim))
            .map(|s| s.chars().take(200).collect::<String>())
            .or_else(|| {
                file.file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.chars().take(200).collect())
            });
        let content: String = trimmed.chars().take(32_000).collect();
        let req = RecordProjectNoteRequest {
            project: project.clone(),
            note_kind,
            title,
            content,
            code_refs: Vec::new(),
            supersedes: Vec::new(),
            contradicts: Vec::new(),
            supports: Vec::new(),
            tags: vec!["gstack".into()],
            source_ref: Some(format!("gstack:{rel}")),
            visibility: Some(Visibility::Staged),
            thought_field_visible: Some(false),
            as_human: false,
            model: Some("gstack-import".into()),
            created_at: None,
        };
        let outcome: RecordProjectNoteOutcome = if let Some(ref v) = offline_vault {
            v.record_project_note(req).map_err(|e| e.to_string())?
        } else {
            match try_daemon_rpc(
                &cfg.socket_path,
                "record_project_note",
                serde_json::to_value(&req).map_err(|e| e.to_string())?,
            ) {
                Some(res) => res?,
                None => {
                    let v = open_configured_vault(&cfg)?;
                    let out = v.record_project_note(req).map_err(|e| e.to_string())?;
                    let _ = v.close();
                    out
                }
            }
        };
        projects_seen.insert(project);
        if outcome.created {
            imported += 1;
        } else {
            skipped_duplicates += 1;
        }
    }
    if let Some(v) = offline_vault {
        let _ = v.close();
    }
    Ok(GstackImportReport {
        dir: root.display().to_string(),
        scanned_files: files.len(),
        imported,
        skipped_duplicates,
        skipped_empty,
        projects: projects_seen.into_iter().collect(),
    })
}
