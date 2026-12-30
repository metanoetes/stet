//! Unified vault, code-engine, socket, and `.stet-project` path discovery.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Resolve the default `vault.db` path when no explicit CLI override is given.
pub fn resolve_default_vault_db_path() -> PathBuf {
    if let Ok(value) = env::var("STET_VAULT_DB") {
        if !value.trim().is_empty() {
            return PathBuf::from(value.trim());
        }
    }
    if let Ok(profile) = env::var("DSH_PROFILE_DIR").or_else(|_| env::var("DSH_HOME")) {
        if !profile.trim().is_empty() {
            return PathBuf::from(profile.trim()).join("stet").join("vault.db");
        }
    }
    if let Ok(stet_home) = env::var("STET_HOME") {
        if !stet_home.trim().is_empty() {
            return PathBuf::from(stet_home.trim()).join("vault.db");
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| ".".into());
    let home_path = PathBuf::from(home);
    let standalone_db = home_path.join(".stet").join("vault.db");
    let dsh_web_db = home_path
        .join(".dsh")
        .join("profiles")
        .join("web")
        .join("stet")
        .join("vault.db");
    let dsh_db = home_path.join(".dsh").join("stet").join("vault.db");
    if !standalone_db.exists() {
        if dsh_web_db.exists() {
            return dsh_web_db;
        }
        if dsh_db.exists() {
            return dsh_db;
        }
    }
    standalone_db
}

/// Resolve the default `vault.sock` path matching `resolve_default_vault_db_path` (also
/// honoring an existing `vault.sock` even before `vault.db` is probed).
pub fn resolve_default_vault_socket_path() -> PathBuf {
    if let Ok(sock) = env::var("STET_IPC_SOCKET") {
        if !sock.trim().is_empty() {
            return PathBuf::from(sock.trim());
        }
    }
    if let Ok(value) = env::var("STET_VAULT_DB") {
        if !value.trim().is_empty() {
            return Path::new(value.trim())
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .join("vault.sock");
        }
    }
    if let Ok(profile) = env::var("DSH_PROFILE_DIR").or_else(|_| env::var("DSH_HOME")) {
        if !profile.trim().is_empty() {
            return PathBuf::from(profile.trim())
                .join("stet")
                .join("vault.sock");
        }
    }
    if let Ok(stet_home) = env::var("STET_HOME") {
        if !stet_home.trim().is_empty() {
            return PathBuf::from(stet_home.trim()).join("vault.sock");
        }
    }
    let home = PathBuf::from(env::var("HOME").unwrap_or_else(|_| ".".into()));
    let standalone_dir = home.join(".stet");
    let dsh_web_dir = home.join(".dsh").join("profiles").join("web").join("stet");
    let dsh_dir = home.join(".dsh").join("stet");
    if !standalone_dir.join("vault.sock").exists() && !standalone_dir.join("vault.db").exists() {
        if dsh_web_dir.join("vault.sock").exists() || dsh_web_dir.join("vault.db").exists() {
            return dsh_web_dir.join("vault.sock");
        }
        if dsh_dir.join("vault.sock").exists() || dsh_dir.join("vault.db").exists() {
            return dsh_dir.join("vault.sock");
        }
    }
    standalone_dir.join("vault.sock")
}

/// Resolve the Plane 3 disposable code-index directory (`~/.stet/code`).
pub fn resolve_default_code_dir() -> PathBuf {
    if let Ok(v) = env::var("STET_CODE_DIR") {
        if !v.trim().is_empty() {
            return PathBuf::from(v.trim());
        }
    }
    if let Ok(home) = env::var("STET_HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home.trim()).join("code");
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".stet").join("code")
}

/// Resolve the Plane 3 Unix socket path (`~/.stet/code/code.sock`).
pub fn resolve_default_code_socket_path() -> PathBuf {
    if let Ok(v) = env::var("STET_CODE_IPC_SOCKET") {
        if !v.trim().is_empty() {
            return PathBuf::from(v.trim());
        }
    }
    resolve_default_code_dir().join("code.sock")
}

/// Normalize and validate a project slug (`[a-z0-9][a-z0-9._-]{0,127}`).
pub fn normalize_project_slug(raw: &str) -> Result<String, String> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty() || clean.len() > 128 {
        return Err("project slug must be 1..=128 ASCII characters ([a-z0-9._-])".into());
    }
    let bytes = clean.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(format!(
            "project slug `{clean}` must start with an ASCII letter or digit"
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "project slug `{clean}` may contain only [a-z0-9._-]"
        ));
    }
    if clean.contains("..") {
        return Err(format!("project slug `{clean}` must not contain `..`"));
    }
    Ok(clean)
}

/// Best-effort slug sanitization from arbitrary directory or git-remote names.
pub fn sanitize_slug_candidate(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches(".git");
    let tail = trimmed
        .rsplit(['/', ':'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let mut out = String::with_capacity(tail.len());
    for ch in tail.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out
        .trim_matches(|c: char| !c.is_ascii_alphanumeric())
        .replace("..", "-");
    let truncated: String = out.chars().take(128).collect();
    normalize_project_slug(&truncated).ok()
}

/// Discover the pinned `.stet-project` slug walking upward from `start_dir`, falling back to
/// `.git/config` `origin` URL repo name or the git/directory basename.
pub fn discover_project_slug_from_dir(start_dir: &Path) -> Option<String> {
    let mut cur = if start_dir.is_file() {
        start_dir.parent()?
    } else {
        start_dir
    };
    let mut git_root: Option<&Path> = None;
    loop {
        let pin = cur.join(".stet-project");
        if pin.is_file() {
            if let Ok(text) = fs::read_to_string(&pin) {
                if let Some(first) = text
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty() && !l.starts_with('#'))
                {
                    if let Ok(slug) = normalize_project_slug(first) {
                        return Some(slug);
                    }
                }
            }
        }
        if git_root.is_none() && cur.join(".git").exists() {
            git_root = Some(cur);
        }
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent,
            _ => break,
        }
    }

    if let Some(root) = git_root {
        let git_path = root.join(".git");
        let git_config = if git_path.is_dir() {
            Some(git_path.join("config"))
        } else if git_path.is_file() {
            fs::read_to_string(&git_path).ok().and_then(|s| {
                let gd = s.trim().strip_prefix("gitdir:")?.trim();
                let resolved = if Path::new(gd).is_absolute() {
                    PathBuf::from(gd)
                } else {
                    root.join(gd)
                };
                let direct = resolved.join("config");
                if direct.is_file() {
                    return Some(direct);
                }
                let commondir = resolved.join("commondir");
                if let Ok(rel) = fs::read_to_string(&commondir) {
                    let common = resolved.join(rel.trim());
                    let cfg = common.join("config");
                    if cfg.is_file() {
                        return Some(cfg);
                    }
                }
                None
            })
        } else {
            None
        };
        if let Some(cfg_path) = git_config {
            if let Ok(cfg) = fs::read_to_string(&cfg_path) {
                let mut in_origin = false;
                for line in cfg.lines() {
                    let t = line.trim();
                    if t.starts_with('[') {
                        in_origin = t.eq_ignore_ascii_case("[remote \"origin\"]");
                    } else if in_origin {
                        if let Some(url) = t.strip_prefix("url") {
                            if let Some((_, val)) = url.split_once('=') {
                                if let Some(slug) = sanitize_slug_candidate(val) {
                                    return Some(slug);
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(name) = root.file_name().and_then(|n| n.to_str()) {
            if let Some(slug) = sanitize_slug_candidate(name) {
                return Some(slug);
            }
        }
    }

    start_dir
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(sanitize_slug_candidate)
}
