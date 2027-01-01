//! `stet setup` — one-command MCP registration across AI hosts (`claude-code`, `cursor`,
//! `antigravity`, `codex`, `dsh`, `hermes`).
//!
//! Security invariant: raw vault encryption keys (`vault.key` contents) are NEVER written into host
//! configuration files or printed to stdout. Configurations pass only `STET_VAULT_DB`,
//! `STET_VAULT_KEY_FILE`, and `STET_IPC_SOCKET`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Value};

use stet_vault::v8::daemon::VaultRuntimeConfig;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpHost {
    ClaudeCode,
    Cursor,
    Antigravity,
    Codex,
    Dsh,
    Hermes,
}

impl McpHost {
    pub const ALL: &'static [McpHost] = &[
        McpHost::ClaudeCode,
        McpHost::Cursor,
        McpHost::Antigravity,
        McpHost::Codex,
        McpHost::Dsh,
        McpHost::Hermes,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            McpHost::ClaudeCode => "claude-code",
            McpHost::Cursor => "cursor",
            McpHost::Antigravity => "antigravity",
            McpHost::Codex => "codex",
            McpHost::Dsh => "dsh",
            McpHost::Hermes => "hermes",
        }
    }

    pub fn parse_selection(raw: &str) -> Result<Vec<McpHost>, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" | "" => Ok(Self::ALL.to_vec()),
            "claude-code" | "claude" => Ok(vec![McpHost::ClaudeCode]),
            "cursor" => Ok(vec![McpHost::Cursor]),
            "antigravity" | "agy" => Ok(vec![McpHost::Antigravity]),
            "codex" => Ok(vec![McpHost::Codex]),
            "dsh" => Ok(vec![McpHost::Dsh]),
            "hermes" => Ok(vec![McpHost::Hermes]),
            other => Err(format!(
                "unknown --host `{other}` (expected all|claude-code|cursor|antigravity|codex|dsh|hermes)"
            )),
        }
    }

    fn target_path(self, target_dir: Option<&Path>) -> PathBuf {
        if let Some(dir) = target_dir {
            return match self {
                McpHost::ClaudeCode => dir.join(".mcp.json"),
                McpHost::Cursor => dir.join(".cursor").join("mcp.json"),
                McpHost::Antigravity => dir.join("antigravity_mcp_config.json"),
                McpHost::Codex => dir.join(".codex").join("mcp.json"),
                McpHost::Dsh => dir.join("dsh.stet-mcp.json"),
                McpHost::Hermes => dir.join("hermes.stet-mcp.json"),
            };
        }
        let home = PathBuf::from(env::var("HOME").unwrap_or_else(|_| ".".into()));
        match self {
            McpHost::ClaudeCode => home.join(".claude.json"),
            McpHost::Cursor => home.join(".cursor").join("mcp.json"),
            McpHost::Antigravity => home.join(".gemini").join("config").join("mcp_config.json"),
            McpHost::Codex => home.join(".codex").join("mcp.json"),
            McpHost::Dsh => home.join(".dsh").join("stet-mcp.json"),
            McpHost::Hermes => home.join(".hermes").join("stet-mcp.json"),
        }
    }
    fn hook_target_path(self, target_dir: Option<&Path>) -> Option<PathBuf> {
        if let Some(dir) = target_dir {
            return match self {
                McpHost::ClaudeCode => Some(dir.join(".claude").join("settings.json")),
                McpHost::Cursor => Some(dir.join(".cursor").join("hooks.json")),
                McpHost::Codex => Some(dir.join(".codex").join("hooks.json")),
                McpHost::Antigravity => Some(dir.join(".gemini").join("hooks.json")),
                McpHost::Hermes => Some(dir.join(".hermes").join("stet-hooks.json")),
                McpHost::Dsh => None,
            };
        }
        let home = PathBuf::from(env::var("HOME").unwrap_or_else(|_| ".".into()));
        match self {
            McpHost::ClaudeCode => Some(home.join(".claude").join("settings.json")),
            McpHost::Cursor => Some(home.join(".cursor").join("hooks.json")),
            McpHost::Codex => Some(home.join(".codex").join("hooks.json")),
            McpHost::Antigravity => Some(home.join(".gemini").join("config").join("hooks.json")),
            McpHost::Hermes => Some(home.join(".hermes").join("stet-hooks.json")),
            McpHost::Dsh => None,
        }
    }

    fn skills_dir(self, target_dir: Option<&Path>) -> Option<PathBuf> {
        if let Some(dir) = target_dir {
            return match self {
                McpHost::ClaudeCode => Some(dir.join(".claude").join("skills")),
                McpHost::Cursor => Some(dir.join(".cursor").join("skills")),
                McpHost::Codex => Some(dir.join(".codex").join("skills")),
                McpHost::Antigravity => Some(dir.join(".gemini").join("skills")),
                McpHost::Hermes => Some(dir.join(".hermes").join("skills")),
                McpHost::Dsh => None,
            };
        }
        let home = PathBuf::from(env::var("HOME").unwrap_or_else(|_| ".".into()));
        match self {
            McpHost::ClaudeCode => Some(home.join(".claude").join("skills")),
            McpHost::Cursor => Some(home.join(".cursor").join("skills")),
            McpHost::Codex => Some(home.join(".codex").join("skills")),
            McpHost::Antigravity => Some(home.join(".gemini").join("config").join("skills")),
            McpHost::Hermes => Some(home.join(".hermes").join("skills")),
            McpHost::Dsh => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SetupOptions {
    pub dry_run: bool,
    pub with_hooks: bool,
    pub with_skills: bool,
    pub advertise: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct HostSetupEntry {
    pub host: String,
    pub config_path: String,
    pub written: bool,
    pub config: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hook_config_path: Option<String>,
    pub hook_written: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills_written: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SetupReport {
    pub dry_run: bool,
    pub with_hooks: bool,
    #[serde(default)]
    pub with_skills: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advertise: Option<String>,
    pub command: String,
    pub vault_db: String,
    pub key_file: String,
    pub ipc_socket: String,
    pub hosts: Vec<HostSetupEntry>,
}

const PORTABLE_SKILLS: &[(&str, &str)] = &[
    (
        "stet-topic-brief",
        "---\nname: stet-topic-brief\ndescription: >-\n  Consult the user's Stet bi-temporal vault for active canon, evolving beliefs,\n  contradictions, and Credo argument webs before answering personal, philosophical,\n  or conceptual questions.\n---\n\n# Stet Topic Brief Workflow\n\n1. Start with one call to `get_topic_brief` (`lens: \"default\"` for active canon, `\"spar\"` for tensions/objections, `\"lineage\"` for supersessions, `\"crossover\"` for structural bridges).\n2. Pass `exclude_session_id` when available to suppress echo of the active turn.\n3. For chronological shifts across time, follow up with `query_timeline` or `get_chronology_findings`; for structured `#meme` entailments, call `get_meme_web`.\n4. Always distinguish provenance honestly (`human_traced` / `human_voiced` vs. `coauthored`, `bot`, or `unverified`) and keep superseded history visible alongside active canon.\n",
    ),
    (
        "stet-voice-edit",
        "---\nname: stet-voice-edit\ndescription: >-\n  Draft, critique, or edit prose in the user's authentic voice using Stet's Author\n  Taste Profile, pinned rules, negative-space contrasts, and margin-only authorship\n  boundaries.\n---\n\n# Stet Voice & Editing Workflow\n\n1. Read negative space and pinned rules first via `get_taste_profile` (and `get_topic_brief` for domain canon and `negative_space_signals`).\n2. Never violate explicit pinned taste rules or re-propose phrasing rejected in `dpo_contrasts` / `ghost_memes`.\n3. Preserve the strict authorship boundary: never silently overwrite human prose; propose margin cards (`propose_margin_card`) or explicit alternatives with grounded evidence IDs.\n",
    ),
    (
        "stet-project-memory",
        "---\nname: stet-project-memory\ndescription: >-\n  Query and update Stet Plane 2 project/engineering memory and Plane 3 local code\n  intelligence (`code_context`, `code_symbol`, `record_project_note`) without\n  polluting the user's personal thought-field.\n---\n\n# Stet Project Memory & Code Context\n\n1. Before refactoring a symbol or subsystem, call `code_context` (joins Plane 3 local definitions/callers/callees with Plane 2 live & superseded architectural decisions).\n2. Scope engineering queries to `slice_id: \"project:<slug>\"` on `get_topic_brief`, `search_field`, or `query_timeline`.\n3. After landing a major decision, invariant, experiment outcome, or retro, record it via `record_project_note` with `code_refs` and optional `supersedes` pointers (stays isolated from Plane 1 `solo` thought-field).\n",
    ),
    (
        "stet-memome-triage",
        "---\nname: stet-memome-triage\ndescription: >-\n  Inspect unread Stet subconscious crawler findings, memome strands, and chromatin\n  flags, and plant soft promote/inhibit binding hints without overwriting human\n  epistasis.\n---\n\n# Stet Memome Triage\n\n1. Call `get_subconscious_inbox` (or `request_tools` with `toolsets: [\"memome\"]` when running in `--advertise core` mode) to review unread findings from `pioneer`, `logician`, `chiasma`, `repair`, `eraser`, and declarative genes like `wen`.\n2. Inspect broader cluster topology via `get_memome_strands` and active marks via `list_memome_flags`.\n3. Plant soft crawler-sourced binding hints via `set_memome_flag` or grounded observations via `propose_node` only when explicitly asked.\n",
    ),
];

fn build_stet_server_entry(
    stet_exe: &Path,
    runtime: &VaultRuntimeConfig,
    advertise: Option<&str>,
) -> Value {
    let mut args = vec![Value::String("mcp".to_owned())];
    if let Some(mode) = advertise {
        if mode == "core" {
            args.push(Value::String("--advertise".to_owned()));
            args.push(Value::String("core".to_owned()));
        }
    }
    json!({
        "command": stet_exe.display().to_string(),
        "args": args,
        "env": {
            "STET_VAULT_DB": runtime.db_path.display().to_string(),
            "STET_VAULT_KEY_FILE": runtime.key_file.display().to_string(),
            "STET_IPC_SOCKET": runtime.socket_path.display().to_string(),
        }
    })
}

fn read_existing_config(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "failed to read existing config file {}: {e}",
            path.display()
        )),
    }
}

fn parse_existing_json_object(existing: Option<&str>, path: &Path) -> Result<Value, String> {
    let Some(raw) = existing else {
        return Ok(json!({}));
    };
    if raw.trim().is_empty() {
        return Ok(json!({}));
    }
    let val = serde_json::from_str::<Value>(raw).map_err(|e| {
        format!(
            "refusing to overwrite non-JSON or malformed config file {}: {e}",
            path.display()
        )
    })?;
    if !val.is_object() {
        return Err(format!(
            "refusing to overwrite non-JSON or malformed config file {}: root value is not a JSON object",
            path.display()
        ));
    }
    Ok(val)
}

fn merge_mcp_config(
    existing: Option<&str>,
    path: &Path,
    server_entry: &Value,
) -> Result<Value, String> {
    let mut root = parse_existing_json_object(existing, path)?;
    let root_obj = root.as_object_mut().expect("object");
    if !root_obj.get("mcpServers").is_some_and(Value::is_object) {
        if let Some(prev) = root_obj.get("mcpServers") {
            if !prev.is_null() {
                return Err(format!(
                    "refusing to overwrite non-JSON or malformed config file {}: `mcpServers` is not a JSON object",
                    path.display()
                ));
            }
        }
        root_obj.insert("mcpServers".to_owned(), json!({}));
    }
    let servers = root_obj
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .expect("mcpServers object");
    servers.insert("stet".to_owned(), server_entry.clone());
    Ok(root)
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn build_hook_ingest_cmd(
    stet_exe: &Path,
    runtime: &VaultRuntimeConfig,
    host_name: &str,
    prompt_hook_mode: bool,
) -> String {
    let key_file = shell_single_quote(&runtime.key_file.display().to_string());
    let exe = shell_single_quote(&stet_exe.display().to_string());
    let db_path = shell_single_quote(&runtime.db_path.display().to_string());
    let source_ref = shell_single_quote(host_name);
    if prompt_hook_mode {
        format!(
            "STET_VAULT_KEY_FILE={key_file} {exe} --vault {db_path} ingest --format turns --prompts-only --hook --source-ref {source_ref} -"
        )
    } else {
        format!(
            "STET_VAULT_KEY_FILE={key_file} {exe} --vault {db_path} ingest --format turns --source-ref {source_ref} -"
        )
    }
}

fn merge_antigravity_hook_config(
    existing: Option<&str>,
    path: &Path,
    hook_cmd: &str,
) -> Result<Value, String> {
    let mut root = parse_existing_json_object(existing, path)?;
    let root_obj = root.as_object_mut().expect("object");
    root_obj.insert(
        "stet-prompt-capture".to_owned(),
        json!({
            "PreInvocation": [{
                "type": "command",
                "command": hook_cmd,
                "timeout": 10
            }]
        }),
    );
    Ok(root)
}

fn merge_hermes_hook_config(
    existing: Option<&str>,
    path: &Path,
    hook_cmd: &str,
) -> Result<Value, String> {
    let mut root = parse_existing_json_object(existing, path)?;
    let root_obj = root.as_object_mut().expect("object");
    root_obj.insert(
        "stet-prompt-capture".to_owned(),
        json!({
            "pre_llm_call": [{
                "type": "command",
                "command": hook_cmd,
                "timeout": 10
            }]
        }),
    );
    Ok(root)
}

fn is_stet_ingest_command(cmd: &str) -> bool {
    cmd.to_ascii_lowercase().contains("stet") && cmd.contains("ingest")
}

fn retain_non_stet_stop_entry(entry: &mut Value) -> bool {
    if entry
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(is_stet_ingest_command)
    {
        return false;
    }
    if let Some(nested) = entry.get_mut("hooks").and_then(Value::as_array_mut) {
        let before = nested.len();
        nested.retain(|h| {
            !h.get("command")
                .and_then(Value::as_str)
                .is_some_and(is_stet_ingest_command)
        });
        if nested.len() < before && nested.is_empty() {
            return false;
        }
    }
    true
}

fn merge_hook_config(existing: Option<&str>, path: &Path, hook_cmd: &str) -> Result<Value, String> {
    let mut root = parse_existing_json_object(existing, path)?;
    let root_obj = root.as_object_mut().expect("object");
    if !root_obj.get("hooks").is_some_and(Value::is_object) {
        if let Some(prev) = root_obj.get("hooks") {
            if !prev.is_null() {
                return Err(format!(
                    "refusing to overwrite non-JSON or malformed config file {}: `hooks` is not a JSON object",
                    path.display()
                ));
            }
        }
        root_obj.insert("hooks".to_owned(), json!({}));
    }
    let hooks = root_obj
        .get_mut("hooks")
        .and_then(Value::as_object_mut)
        .expect("hooks object");
    let mut stop_entries: Vec<Value> = match hooks.get("Stop") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr.clone(),
        Some(_) => {
            return Err(format!(
                "refusing to overwrite non-JSON or malformed config file {}: `hooks.Stop` is not a JSON array",
                path.display()
            ));
        }
    };
    stop_entries.retain_mut(retain_non_stet_stop_entry);
    stop_entries.push(json!({
        "matcher": "*",
        "hooks": [{
            "type": "command",
            "command": hook_cmd,
        }]
    }));
    hooks.insert("Stop".to_owned(), Value::Array(stop_entries));
    Ok(root)
}

fn merge_codex_hook_config(
    existing: Option<&str>,
    path: &Path,
    hook_cmd: &str,
) -> Result<Value, String> {
    let mut root = parse_existing_json_object(existing, path)?;
    let root_obj = root.as_object_mut().expect("object");
    if !root_obj.get("hooks").is_some_and(Value::is_object) {
        if let Some(prev) = root_obj.get("hooks") {
            if !prev.is_null() {
                return Err(format!(
                    "refusing to overwrite non-JSON or malformed config file {}: `hooks` is not a JSON object",
                    path.display()
                ));
            }
        }
        root_obj.insert("hooks".to_owned(), json!({}));
    }
    let hooks = root_obj
        .get_mut("hooks")
        .and_then(Value::as_object_mut)
        .expect("hooks object");

    // Clean out any legacy Stet `Stop` hook entries while preserving user-defined `Stop` hooks.
    if let Some(stop_val) = hooks.get_mut("Stop") {
        if let Some(arr) = stop_val.as_array_mut() {
            arr.retain_mut(retain_non_stet_stop_entry);
            if arr.is_empty() {
                hooks.remove("Stop");
            }
        }
    }

    let mut prompt_entries: Vec<Value> = match hooks.get("UserPromptSubmit") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr.clone(),
        Some(_) => {
            return Err(format!(
                "refusing to overwrite non-JSON or malformed config file {}: `hooks.UserPromptSubmit` is not a JSON array",
                path.display()
            ));
        }
    };
    prompt_entries.retain_mut(retain_non_stet_stop_entry);
    prompt_entries.push(json!({
        "hooks": [{
            "type": "command",
            "command": hook_cmd,
            "timeout": 10,
        }]
    }));
    hooks.insert("UserPromptSubmit".to_owned(), Value::Array(prompt_entries));
    Ok(root)
}

fn merge_claude_hook_config(
    existing: Option<&str>,
    path: &Path,
    stop_cmd: &str,
    prompt_cmd: &str,
) -> Result<Value, String> {
    let mut root = merge_hook_config(existing, path, stop_cmd)?;
    let hooks = root
        .as_object_mut()
        .expect("object")
        .get_mut("hooks")
        .and_then(Value::as_object_mut)
        .expect("hooks object");
    let mut prompt_entries: Vec<Value> = match hooks.get("UserPromptSubmit") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr.clone(),
        Some(_) => {
            return Err(format!(
                "refusing to overwrite non-JSON or malformed config file {}: `hooks.UserPromptSubmit` is not a JSON array",
                path.display()
            ));
        }
    };
    prompt_entries.retain_mut(retain_non_stet_stop_entry);
    prompt_entries.push(json!({
        "matcher": "",
        "hooks": [{
            "type": "command",
            "command": prompt_cmd,
            "timeout": 10,
        }]
    }));
    hooks.insert("UserPromptSubmit".to_owned(), Value::Array(prompt_entries));
    Ok(root)
}

fn merge_cursor_hook_config(
    existing: Option<&str>,
    path: &Path,
    hook_cmd: &str,
) -> Result<Value, String> {
    let mut root = parse_existing_json_object(existing, path)?;
    let root_obj = root.as_object_mut().expect("object");
    if !root_obj.contains_key("version") {
        root_obj.insert("version".to_owned(), json!(1));
    }
    if !root_obj.get("hooks").is_some_and(Value::is_object) {
        if let Some(prev) = root_obj.get("hooks") {
            if !prev.is_null() {
                return Err(format!(
                    "refusing to overwrite non-JSON or malformed config file {}: `hooks` is not a JSON object",
                    path.display()
                ));
            }
        }
        root_obj.insert("hooks".to_owned(), json!({}));
    }
    let hooks = root_obj
        .get_mut("hooks")
        .and_then(Value::as_object_mut)
        .expect("hooks object");
    if let Some(stop_val) = hooks.get_mut("Stop") {
        if let Some(arr) = stop_val.as_array_mut() {
            arr.retain_mut(retain_non_stet_stop_entry);
            if arr.is_empty() {
                hooks.remove("Stop");
            }
        }
    }
    let mut prompt_entries: Vec<Value> = match hooks.get("beforeSubmitPrompt") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr.clone(),
        Some(_) => {
            return Err(format!(
                "refusing to overwrite non-JSON or malformed config file {}: `hooks.beforeSubmitPrompt` is not a JSON array",
                path.display()
            ));
        }
    };
    prompt_entries.retain_mut(retain_non_stet_stop_entry);
    prompt_entries.push(json!({
        "command": hook_cmd,
    }));
    hooks.insert(
        "beforeSubmitPrompt".to_owned(),
        Value::Array(prompt_entries),
    );
    Ok(root)
}

pub fn execute_setup_with_options(
    runtime: &VaultRuntimeConfig,
    hosts: &[McpHost],
    target_dir: Option<&Path>,
    options: SetupOptions,
) -> Result<SetupReport, String> {
    let normalized_advertise = match options.advertise.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(raw) => match raw.to_ascii_lowercase().as_str() {
            "core" => Some("core".to_owned()),
            "full" => Some("full".to_owned()),
            other => {
                return Err(format!(
                    "unknown --advertise `{other}` (expected core|full)"
                ))
            }
        },
    };
    let dry_run = options.dry_run;
    let with_hooks = options.with_hooks;
    let with_skills = options.with_skills;

    let stet_exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("stet"));
    let server_entry = build_stet_server_entry(&stet_exe, runtime, normalized_advertise.as_deref());

    let mut entries = Vec::with_capacity(hosts.len());
    for &host in hosts {
        let path = host.target_path(target_dir);
        let existing = read_existing_config(&path)?;
        let merged = merge_mcp_config(existing.as_deref(), &path, &server_entry)?;

        let written = if dry_run {
            false
        } else {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent).map_err(|e| {
                        format!(
                            "failed to create config directory {}: {e}",
                            parent.display()
                        )
                    })?;
                }
            }
            let rendered = format!(
                "{}\n",
                serde_json::to_string_pretty(&merged).map_err(|e| e.to_string())?
            );
            fs::write(&path, rendered)
                .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
            true
        };

        let mut hook_config_path = None;
        let mut hook_written = false;
        if with_hooks {
            if let Some(hpath) = host.hook_target_path(target_dir) {
                let is_agy = host == McpHost::Antigravity;
                let is_hermes = host == McpHost::Hermes;
                let is_codex = host == McpHost::Codex;
                let is_cursor = host == McpHost::Cursor;
                let is_claude = host == McpHost::ClaudeCode;
                let hook_cmd = build_hook_ingest_cmd(
                    &stet_exe,
                    runtime,
                    host.as_str(),
                    is_agy || is_hermes || is_codex || is_cursor,
                );
                let prev = read_existing_config(&hpath)?;
                let merged_hook = if is_agy {
                    merge_antigravity_hook_config(prev.as_deref(), &hpath, &hook_cmd)?
                } else if is_hermes {
                    merge_hermes_hook_config(prev.as_deref(), &hpath, &hook_cmd)?
                } else if is_codex {
                    merge_codex_hook_config(prev.as_deref(), &hpath, &hook_cmd)?
                } else if is_cursor {
                    merge_cursor_hook_config(prev.as_deref(), &hpath, &hook_cmd)?
                } else if is_claude {
                    let prompt_cmd = build_hook_ingest_cmd(&stet_exe, runtime, host.as_str(), true);
                    merge_claude_hook_config(prev.as_deref(), &hpath, &hook_cmd, &prompt_cmd)?
                } else {
                    merge_hook_config(prev.as_deref(), &hpath, &hook_cmd)?
                };
                if !dry_run {
                    if let Some(parent) = hpath.parent() {
                        if !parent.as_os_str().is_empty() {
                            fs::create_dir_all(parent).map_err(|e| {
                                format!("failed to create hook directory {}: {e}", parent.display())
                            })?;
                        }
                    }
                    let rendered = format!(
                        "{}\n",
                        serde_json::to_string_pretty(&merged_hook).map_err(|e| e.to_string())?
                    );
                    fs::write(&hpath, rendered)
                        .map_err(|e| format!("failed to write {}: {e}", hpath.display()))?;
                    hook_written = true;
                }
                hook_config_path = Some(hpath.display().to_string());
            }
        }

        let mut skills_written = Vec::new();
        if with_skills {
            if let Some(skills_root) = host.skills_dir(target_dir) {
                for &(skill_name, content) in PORTABLE_SKILLS {
                    let skill_file = skills_root.join(skill_name).join("SKILL.md");
                    if !dry_run {
                        if let Some(parent) = skill_file.parent() {
                            fs::create_dir_all(parent).map_err(|e| {
                                format!(
                                    "failed to create skill directory {}: {e}",
                                    parent.display()
                                )
                            })?;
                        }
                        fs::write(&skill_file, content).map_err(|e| {
                            format!("failed to write skill {}: {e}", skill_file.display())
                        })?;
                    }
                    skills_written.push(skill_file.display().to_string());
                }
            }
        }

        entries.push(HostSetupEntry {
            host: host.as_str().to_owned(),
            config_path: path.display().to_string(),
            written,
            config: merged,
            hook_config_path,
            hook_written,
            skills_written,
        });
    }

    Ok(SetupReport {
        dry_run,
        with_hooks,
        with_skills,
        advertise: normalized_advertise,
        command: stet_exe.display().to_string(),
        vault_db: runtime.db_path.display().to_string(),
        key_file: runtime.key_file.display().to_string(),
        ipc_socket: runtime.socket_path.display().to_string(),
        hosts: entries,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        merge_antigravity_hook_config, merge_claude_hook_config, merge_codex_hook_config,
        merge_cursor_hook_config, merge_hook_config, merge_mcp_config, shell_single_quote,
    };
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn shell_single_quote_neutralizes_metacharacters_and_single_quotes() {
        assert_eq!(shell_single_quote("/tmp/a b"), "'/tmp/a b'");
        assert_eq!(
            shell_single_quote("/tmp/$HOME/`id`/o'neil"),
            "'/tmp/$HOME/`id`/o'\\''neil'"
        );
    }

    #[test]
    fn merge_helpers_refuse_malformed_or_non_object_json_and_accept_blank() {
        let p = Path::new("/tmp/settings.json");
        let srv = json!({"command": "stet", "args": ["mcp"]});
        assert!(merge_mcp_config(Some("// jsonc comment\n{}"), p, &srv).is_err());
        assert!(merge_mcp_config(Some("[]"), p, &srv).is_err());
        assert!(merge_mcp_config(Some("   \n"), p, &srv).is_ok());

        assert!(merge_antigravity_hook_config(Some("{bad"), p, "stet ingest -").is_err());
        assert!(merge_hook_config(Some("{bad"), p, "stet ingest -").is_err());
    }

    #[test]
    fn merge_hook_config_preserves_existing_stop_hooks_and_dedups_stet() {
        let p = Path::new("/tmp/settings.json");
        let existing = r#"{
            "hooks": {
                "Stop": [
                    {"matcher": "*", "hooks": [{"type": "command", "command": "notify-done"}]},
                    {"matcher": "*", "hooks": [{"type": "command", "command": "STET_VAULT_KEY_FILE='/old' '/old/stet' ingest --format turns -"}]}
                ]
            }
        }"#;
        let merged = merge_hook_config(
            Some(existing),
            p,
            "STET_VAULT_KEY_FILE='/new' '/new/stet' ingest --format turns -",
        )
        .unwrap();
        let stop = merged["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2);
        assert_eq!(stop[0]["hooks"][0]["command"], "notify-done");
        assert!(stop[1]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .contains("/new/stet"));
    }

    #[test]
    fn merge_codex_hook_config_writes_user_prompt_submit_and_preserves_other_hooks() {
        let p = Path::new("/tmp/hooks.json");
        let existing = r#"{
            "hooks": {
                "Stop": [
                    {"hooks": [{"type": "command", "command": "notify-done"}]},
                    {"matcher": "*", "hooks": [{"type": "command", "command": "STET_VAULT_KEY_FILE='/old' '/old/stet' ingest --format turns -"}]}
                ],
                "UserPromptSubmit": [
                    {"hooks": [{"type": "command", "command": "lint-prompt"}]}
                ]
            }
        }"#;
        let merged = merge_codex_hook_config(
            Some(existing),
            p,
            "STET_VAULT_KEY_FILE='/new' '/new/stet' --vault '/v.db' ingest --format turns --prompts-only --hook --source-ref 'codex' -",
        )
        .unwrap();
        let stop = merged["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 1);
        assert_eq!(stop[0]["hooks"][0]["command"], "notify-done");
        let ups = merged["hooks"]["UserPromptSubmit"].as_array().unwrap();
        assert_eq!(ups.len(), 2);
        assert_eq!(ups[0]["hooks"][0]["command"], "lint-prompt");
        let cmd = ups[1]["hooks"][0]["command"].as_str().unwrap();
        assert!(cmd.contains("--prompts-only --hook --source-ref 'codex'"));
        assert_eq!(ups[1]["hooks"][0]["timeout"], 10);
    }

    #[test]
    fn merge_cursor_and_claude_hooks_write_live_prompt_submit_handlers() {
        let cursor_path = Path::new("/tmp/cursor_hooks.json");
        let cursor_merged = merge_cursor_hook_config(
            None,
            cursor_path,
            "STET_VAULT_KEY_FILE='/k' '/stet' --vault '/v.db' ingest --format turns --prompts-only --hook --source-ref 'cursor' -",
        )
        .unwrap();
        assert_eq!(cursor_merged["version"], 1);
        let bsp = cursor_merged["hooks"]["beforeSubmitPrompt"]
            .as_array()
            .unwrap();
        assert_eq!(bsp.len(), 1);
        assert!(bsp[0]["command"]
            .as_str()
            .unwrap()
            .contains("--prompts-only --hook --source-ref 'cursor'"));

        let claude_path = Path::new("/tmp/settings.json");
        let claude_merged = merge_claude_hook_config(
            None,
            claude_path,
            "STET_VAULT_KEY_FILE='/k' '/stet' --vault '/v.db' ingest --format turns --source-ref 'claude-code' -",
            "STET_VAULT_KEY_FILE='/k' '/stet' --vault '/v.db' ingest --format turns --prompts-only --hook --source-ref 'claude-code' -",
        )
        .unwrap();
        assert_eq!(claude_merged["hooks"]["Stop"].as_array().unwrap().len(), 1);
        let ups = claude_merged["hooks"]["UserPromptSubmit"]
            .as_array()
            .unwrap();
        assert_eq!(ups.len(), 1);
        assert!(ups[0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .contains("--prompts-only --hook --source-ref 'claude-code'"));
    }
}
