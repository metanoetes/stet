//! `stet setup` — one-command MCP registration across AI hosts (`claude-code`, `cursor`,
//! `antigravity`, `codex`, `dsh`).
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
}

impl McpHost {
    pub const ALL: &'static [McpHost] = &[
        McpHost::ClaudeCode,
        McpHost::Cursor,
        McpHost::Antigravity,
        McpHost::Codex,
        McpHost::Dsh,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            McpHost::ClaudeCode => "claude-code",
            McpHost::Cursor => "cursor",
            McpHost::Antigravity => "antigravity",
            McpHost::Codex => "codex",
            McpHost::Dsh => "dsh",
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
            other => Err(format!(
                "unknown --host `{other}` (expected all|claude-code|cursor|antigravity|codex|dsh)"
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
            };
        }
        let home = PathBuf::from(env::var("HOME").unwrap_or_else(|_| ".".into()));
        match self {
            McpHost::ClaudeCode => home.join(".claude.json"),
            McpHost::Cursor => home.join(".cursor").join("mcp.json"),
            McpHost::Antigravity => home
                .join(".gemini")
                .join("antigravity")
                .join("mcp_config.json"),
            McpHost::Codex => home.join(".codex").join("mcp.json"),
            McpHost::Dsh => home.join(".dsh").join("stet-mcp.json"),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct HostSetupEntry {
    pub host: String,
    pub config_path: String,
    pub written: bool,
    pub config: Value,
}

#[derive(Clone, Debug, Serialize)]
pub struct SetupReport {
    pub dry_run: bool,
    pub command: String,
    pub vault_db: String,
    pub key_file: String,
    pub ipc_socket: String,
    pub hosts: Vec<HostSetupEntry>,
}

fn build_stet_server_entry(stet_exe: &Path, runtime: &VaultRuntimeConfig) -> Value {
    json!({
        "command": stet_exe.display().to_string(),
        "args": ["mcp"],
        "env": {
            "STET_VAULT_DB": runtime.db_path.display().to_string(),
            "STET_VAULT_KEY_FILE": runtime.key_file.display().to_string(),
            "STET_IPC_SOCKET": runtime.socket_path.display().to_string(),
        }
    })
}

fn merge_mcp_config(existing: Option<&str>, server_entry: &Value) -> Value {
    let mut root = existing
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let root_obj = root.as_object_mut().expect("object");
    if !root_obj.get("mcpServers").is_some_and(Value::is_object) {
        root_obj.insert("mcpServers".to_owned(), json!({}));
    }
    let servers = root_obj
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .expect("mcpServers object");
    servers.insert("stet".to_owned(), server_entry.clone());
    root
}

pub fn execute_setup(
    runtime: &VaultRuntimeConfig,
    hosts: &[McpHost],
    target_dir: Option<&Path>,
    dry_run: bool,
) -> Result<SetupReport, String> {
    let stet_exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("stet"));
    let server_entry = build_stet_server_entry(&stet_exe, runtime);

    let mut entries = Vec::with_capacity(hosts.len());
    for &host in hosts {
        let path = host.target_path(target_dir);
        let existing = fs::read_to_string(&path).ok();
        let merged = merge_mcp_config(existing.as_deref(), &server_entry);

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

        entries.push(HostSetupEntry {
            host: host.as_str().to_owned(),
            config_path: path.display().to_string(),
            written,
            config: merged,
        });
    }

    Ok(SetupReport {
        dry_run,
        command: stet_exe.display().to_string(),
        vault_db: runtime.db_path.display().to_string(),
        key_file: runtime.key_file.display().to_string(),
        ipc_socket: runtime.socket_path.display().to_string(),
        hosts: entries,
    })
}
