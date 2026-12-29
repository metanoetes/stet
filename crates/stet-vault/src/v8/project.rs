//! Plane 2 — Project & Engineering Memory (`v8.2`).
//!
//! Stores project-scoped architectural decisions, experiment outcomes, invariants, retros, plans,
//! and session summaries inside `vault.db` via additive lazy tables (`v8_project_nodes` and
//! `v8_project_code_refs`) while keeping Plane 1 (`solo`) strictly unpolluted by default:
//! - Default `slice_id = "solo"` excludes `v8_project_nodes` rows where `thought_field_visible = 0`.
//! - `slice_id = "project:<slug>"` scopes retrieval, PPR walks, timelines, and topic briefs to one
//!   project (optionally including repo-tagged Plane 1 human prompts).
//! - `slice_id = "all"` merges Plane 1 and Plane 2 on demand.
//! - Author Taste (`collect_v8_taste_corpus`) and Cognitive Profiling (`cognitive_in`) exclude
//!   Plane 2 notes where `thought_field_visible = 0`.
//! - Soft string `code_refs` (`file_path`, `symbol_name`, `commit_sha`) bridge into Plane 3
//!   (`stet-code`) via `project_decisions_for_code` without storing a single AST node in `vault.db`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::lineage::ActiveProfile;
use crate::store::StoreError;

use super::autowire::{autowire_node_in_tx, is_readable_target_in_tx, AutowireReport};
use super::brief::compute_subgraph_watermark;
use super::mcp_tools::McpToolError;
use super::model::{
    Arrow, ArrowRole, ArrowStatus, ArrowType, AuthorRole, NewArrow, NewNode, Node, NodeKind,
    Visibility,
};
use super::posture::{derived_bot_label, normalize_optional_model_id};
use super::protocol::{ensure_meme_with_formula_in_tx, upsert_witness_if_source_node_in_tx};
use super::retrieval::READABLE_PREDICATE;
use super::{
    arrow_in_tx, ensure_derived_actor_in_tx, insert_arrow_returning_id_in_tx,
    insert_node_with_local_meta_in_tx, node_in_tx, now_ms, row_to_node, Vault,
};

const QUALIFIED_NODE_COLUMNS: &str = "\
    n.id, n.kind, n.author_pubkey, n.author_role, n.parent_id, n.span_start, n.span_end, \
    n.content, n.visibility, n.publish_after, n.meta_json, n.created_at, n.author_sig, \
    n.local_meta_json";

/// Maximum project notes a bot actor may append over MCP per trailing hour.
pub const MAX_PROJECT_BOT_NOTES_PER_HOUR: usize = 40;
/// Maximum `code_refs` attached to a single project note.
pub const MAX_CODE_REFS_PER_NOTE: usize = 32;
/// Maximum outgoing relation IDs per relation list (`supersedes`, `contradicts`, `supports`).
pub const MAX_RELATIONS_PER_LIST: usize = 16;
/// Maximum tags attached to a single project note.
pub const MAX_TAGS_PER_NOTE: usize = 16;
/// Trailing hour window (ms).
const ONE_HOUR_MS: i64 = 3_600_000;

/// Lazy DDL for Plane 2 project-memory index tables (strictly additive; never alters `V8_DDL`).
pub const PROJECT_TABLES_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS v8_project_nodes (
  node_id               TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE RESTRICT,
  project_slug          TEXT NOT NULL CHECK (length(trim(project_slug)) BETWEEN 1 AND 128),
  note_kind             TEXT NOT NULL CHECK (note_kind IN
                          ('decision','outcome','retro','invariant','session_summary','plan')),
  title                 TEXT NOT NULL DEFAULT '',
  thought_field_visible INTEGER NOT NULL DEFAULT 0 CHECK (thought_field_visible IN (0,1)),
  created_at            INTEGER NOT NULL CHECK (created_at >= 0)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_v8_project_nodes_slug
  ON v8_project_nodes(project_slug, note_kind, created_at DESC);

CREATE TABLE IF NOT EXISTS v8_project_code_refs (
  node_id      TEXT NOT NULL REFERENCES nodes(id) ON DELETE RESTRICT,
  project_slug TEXT NOT NULL CHECK (length(trim(project_slug)) BETWEEN 1 AND 128),
  file_path    TEXT NOT NULL CHECK (length(trim(file_path)) > 0),
  symbol_name  TEXT NOT NULL DEFAULT '',
  commit_sha   TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (node_id, file_path, symbol_name)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_v8_project_code_refs_lookup
  ON v8_project_code_refs(project_slug, symbol_name, file_path);
CREATE INDEX IF NOT EXISTS idx_v8_project_code_refs_file
  ON v8_project_code_refs(project_slug, file_path);
"#;

/// Ensure Plane 2 tables exist (call ONLY inside writer transactions, never on read-only pools).
pub fn ensure_project_tables(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(PROJECT_TABLES_DDL)?;
    Ok(())
}

/// Read-only probe checking whether Plane 2 tables have been initialized on this vault.
pub(crate) fn project_tables_exist(conn: &Connection) -> Result<bool, StoreError> {
    let found: Option<String> = conn
        .query_row(
            "SELECT type FROM sqlite_master WHERE name = 'v8_project_nodes'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.as_deref() == Some("table"))
}

// ---- Slice scope & slug normalization -----------------------------------------------------

/// Parsed `slice_id` selector controlling Plane 1 vs. Plane 2 retrieval isolation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SliceScope {
    /// Plane 1 personal thought-field (`"solo"`): excludes Plane 2 project notes where
    /// `thought_field_visible = 0`.
    #[default]
    Solo,
    /// Plane 2 scoped to one normalized project slug (`"project:<slug>"`).
    Project(String),
    /// Both Plane 1 and Plane 2 (`"all"`).
    All,
}

impl SliceScope {
    /// Parse `slice_id`, rejecting unknown slice strings with `StoreError::InvalidInput`.
    pub fn parse(raw: Option<&str>) -> Result<Self, StoreError> {
        let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::Solo);
        };
        if trimmed == "solo" {
            return Ok(Self::Solo);
        }
        if trimmed == "all" {
            return Ok(Self::All);
        }
        if let Some(rest) = trimmed.strip_prefix("project:") {
            let slug = normalize_project_slug(rest)?;
            return Ok(Self::Project(slug));
        }
        Err(StoreError::InvalidInput(format!(
            "unsupported slice_id `{trimmed}` (expected `solo`, `all`, or `project:<slug>`)"
        )))
    }

    /// Parse `slice_id` for MCP surfaces where unknown non-project slices map to
    /// [`McpToolError::SliceUnavailable`].
    pub fn parse_mcp(raw: Option<&str>) -> Result<Self, McpToolError> {
        let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::Solo);
        };
        if trimmed == "solo" {
            return Ok(Self::Solo);
        }
        if trimmed == "all" {
            return Ok(Self::All);
        }
        if let Some(rest) = trimmed.strip_prefix("project:") {
            let slug = normalize_project_slug(rest)?;
            return Ok(Self::Project(slug));
        }
        Err(McpToolError::SliceUnavailable)
    }

    /// Canonical wire string representation.
    pub fn as_wire(&self) -> String {
        match self {
            Self::Solo => "solo".to_owned(),
            Self::All => "all".to_owned(),
            Self::Project(slug) => format!("project:{slug}"),
        }
    }

    /// Return the normalized project slug if scoped to a single project.
    pub fn project_slug(&self) -> Option<&str> {
        match self {
            Self::Project(slug) => Some(slug.as_str()),
            Self::Solo | Self::All => None,
        }
    }
}

/// Normalize and validate a project slug (`[a-z0-9][a-z0-9._-]{0,127}`).
pub fn normalize_project_slug(raw: &str) -> Result<String, StoreError> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty() || clean.len() > 128 {
        return Err(StoreError::InvalidInput(
            "project slug must be 1..=128 ASCII characters ([a-z0-9._-])".into(),
        ));
    }
    let bytes = clean.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(StoreError::InvalidInput(format!(
            "project slug `{clean}` must start with an ASCII letter or digit"
        )));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(StoreError::InvalidInput(format!(
            "project slug `{clean}` may contain only [a-z0-9._-]"
        )));
    }
    if clean.contains("..") {
        return Err(StoreError::InvalidInput(format!(
            "project slug `{clean}` must not contain `..`"
        )));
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
            // Worktree `.git` file: `gitdir: /path/to/.git/worktrees/<name>` -> commondir/config
            fs::read_to_string(&git_path).ok().and_then(|s| {
                let gd = s.trim().strip_prefix("gitdir:")?.trim();
                let resolved = if Path::new(gd).is_absolute() {
                    std::path::PathBuf::from(gd)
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

// ---- Data models & DTOs -------------------------------------------------------------------

/// Classification of a Plane 2 engineering/project note.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectNoteKind {
    Decision,
    Outcome,
    Retro,
    Invariant,
    SessionSummary,
    Plan,
}

impl ProjectNoteKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Outcome => "outcome",
            Self::Retro => "retro",
            Self::Invariant => "invariant",
            Self::SessionSummary => "session_summary",
            Self::Plan => "plan",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "decision" | "adr" => Some(Self::Decision),
            "outcome" | "result" => Some(Self::Outcome),
            "retro" | "postmortem" => Some(Self::Retro),
            "invariant" | "rule" => Some(Self::Invariant),
            "session_summary" | "summary" => Some(Self::SessionSummary),
            "plan" | "spec" => Some(Self::Plan),
            _ => None,
        }
    }
}

/// Soft reference linking a Plane 2 decision/note to a Plane 3 source file and/or symbol.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCodeRefInput {
    pub file_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
}

impl ProjectCodeRefInput {
    /// Parse `"path/to/file.rs"`, `"path/to/file.rs#symbol"`, or `"path/to/file.rs#symbol@sha"`.
    pub fn parse_shorthand(raw: &str) -> Result<Self, StoreError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(StoreError::InvalidInput(
                "code_ref must not be empty".into(),
            ));
        }
        let (before_at, commit_sha) = match trimmed.rsplit_once('@') {
            Some((left, sha)) if !sha.is_empty() && sha.chars().all(|c| c.is_ascii_hexdigit()) => {
                (left, Some(sha.to_ascii_lowercase()))
            }
            _ => (trimmed, None),
        };
        let (file_path, symbol_name) = match before_at.split_once('#') {
            Some((path, sym)) => {
                let s = sym.trim();
                (
                    path.trim().to_owned(),
                    if s.is_empty() {
                        None
                    } else {
                        Some(s.to_owned())
                    },
                )
            }
            None => (before_at.trim().to_owned(), None),
        };
        let item = Self {
            file_path,
            symbol_name,
            commit_sha,
        };
        item.sanitized()
    }

    pub fn sanitized(&self) -> Result<Self, StoreError> {
        let fp = self
            .file_path
            .trim()
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_owned();
        if fp.is_empty()
            || fp.len() > 512
            || fp.starts_with('/')
            || fp.split('/').any(|seg| seg == "..")
            || fp.chars().any(char::is_control)
        {
            return Err(StoreError::InvalidInput(format!(
                "invalid code_ref file_path `{}` (must be a clean repo-relative path)",
                self.file_path
            )));
        }
        let sym = match self.symbol_name.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(s) => {
                if s.len() > 256 || s.chars().any(char::is_control) {
                    return Err(StoreError::InvalidInput(
                        "code_ref symbol_name must be <= 256 printable chars".into(),
                    ));
                }
                Some(s.to_owned())
            }
        };
        let sha = match self.commit_sha.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(s) => {
                if s.len() < 7 || s.len() > 64 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(StoreError::InvalidInput(
                        "code_ref commit_sha must be 7..=64 hex chars".into(),
                    ));
                }
                Some(s.to_ascii_lowercase())
            }
        };
        Ok(Self {
            file_path: fp,
            symbol_name: sym,
            commit_sha: sha,
        })
    }
}

/// Request to record a Plane 2 project note (`record_project_note`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordProjectNoteRequest {
    pub project: String,
    pub note_kind: ProjectNoteKind,
    #[serde(default)]
    pub title: Option<String>,
    pub content: String,
    #[serde(default)]
    pub code_refs: Vec<ProjectCodeRefInput>,
    #[serde(default)]
    pub supersedes: Vec<String>,
    #[serde(default)]
    pub contradicts: Vec<String>,
    #[serde(default)]
    pub supports: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub source_ref: Option<String>,
    #[serde(default)]
    pub visibility: Option<Visibility>,
    /// Human-only opt-in to also expose this note in default Plane 1 (`"solo"`) retrieval.
    /// Rejected when `as_human = false` (MCP callers).
    #[serde(default)]
    pub thought_field_visible: Option<bool>,
    /// Human CLI write flag; NEVER accepted from MCP callers.
    #[serde(default)]
    pub as_human: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub created_at: Option<i64>,
}

/// Outcome of [`Vault::record_project_note`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordProjectNoteOutcome {
    pub created: bool,
    pub project: String,
    pub note_kind: ProjectNoteKind,
    pub title: String,
    pub thought_field_visible: bool,
    pub node: Node,
    pub code_refs: Vec<ProjectCodeRefInput>,
    pub arrows: Vec<Arrow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autowire: Option<AutowireReport>,
}

/// Summary of one readable project in [`ListProjectsResponse`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSummaryItem {
    pub project: String,
    pub total_notes: usize,
    pub counts_by_kind: BTreeMap<String, usize>,
    pub code_ref_count: usize,
    pub latest_created_at: i64,
}

/// Outcome of [`Vault::list_projects`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListProjectsResponse {
    pub projects: Vec<ProjectSummaryItem>,
}

/// Request to fetch Plane 2 engineering decisions linked to a file and/or symbol.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCodeDecisionsRequest {
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub symbol_name: Option<String>,
    #[serde(default)]
    pub as_of: Option<i64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// One readable Plane 2 engineering decision/note returned for code context.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDecisionView {
    pub node_id: String,
    pub project: String,
    pub note_kind: ProjectNoteKind,
    pub title: String,
    pub content: String,
    pub author_role: AuthorRole,
    pub created_at: i64,
    pub code_refs: Vec<ProjectCodeRefInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proposed_superseded_by: Vec<String>,
}

/// One active `contradicts` pair touching project decisions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectTensionView {
    pub arrow_id: String,
    pub source_id: String,
    pub target_id: String,
    pub status: ArrowStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    pub source_excerpt: String,
    pub target_excerpt: String,
}

/// Outcome of [`Vault::project_decisions_for_code`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectCodeDecisionsResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_name: Option<String>,
    pub subgraph_watermark: String,
    pub live_decisions: Vec<ProjectDecisionView>,
    pub superseded_decisions: Vec<ProjectDecisionView>,
    pub open_tensions: Vec<ProjectTensionView>,
}

/// Request to render a watermarked read-only Markdown brief for one project.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderProjectMarkdownRequest {
    pub project: String,
    #[serde(default)]
    pub as_of: Option<i64>,
}

/// Outcome of [`Vault::render_project_markdown`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderProjectMarkdownResponse {
    pub project: String,
    pub subgraph_watermark: String,
    pub live_count: usize,
    pub superseded_count: usize,
    pub tension_count: usize,
    pub markdown: String,
}

/// Request to toggle `thought_field_visible` on an existing human-authored project note.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetProjectThoughtFieldVisibilityRequest {
    pub node_id: String,
    pub thought_field_visible: bool,
}

// ---- Implementation -----------------------------------------------------------------------

fn sanitize_id_list(ids: &[String], name: &str) -> Result<Vec<String>, StoreError> {
    if ids.len() > MAX_RELATIONS_PER_LIST {
        return Err(StoreError::InvalidInput(format!(
            "{name} may contain at most {MAX_RELATIONS_PER_LIST} entries"
        )));
    }
    let mut out = Vec::with_capacity(ids.len());
    let mut seen = BTreeSet::new();
    for raw in ids {
        let clean = raw.trim();
        if clean.is_empty() || clean.chars().count() > 4096 {
            return Err(StoreError::InvalidInput(format!(
                "{name} contains an invalid node id"
            )));
        }
        if seen.insert(clean.to_owned()) {
            out.push(clean.to_owned());
        }
    }
    Ok(out)
}

fn excerpt_clean(text: &str, max_chars: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = flat.chars().take(max_chars).collect();
    if flat.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

fn load_code_refs_for_nodes_in_conn(
    conn: &Connection,
    node_ids: &[String],
) -> Result<BTreeMap<String, Vec<ProjectCodeRefInput>>, StoreError> {
    let mut map: BTreeMap<String, Vec<ProjectCodeRefInput>> = BTreeMap::new();
    if node_ids.is_empty() {
        return Ok(map);
    }
    let mut stmt = conn.prepare(
        "SELECT file_path, symbol_name, commit_sha \
         FROM v8_project_code_refs WHERE node_id = ?1 ORDER BY file_path, symbol_name",
    )?;
    for nid in node_ids {
        let rows = stmt.query_map(params![nid], |r| {
            let fp: String = r.get(0)?;
            let sym: String = r.get(1)?;
            let sha: String = r.get(2)?;
            Ok(ProjectCodeRefInput {
                file_path: fp,
                symbol_name: if sym.is_empty() { None } else { Some(sym) },
                commit_sha: if sha.is_empty() { None } else { Some(sha) },
            })
        })?;
        let mut refs = Vec::new();
        for row in rows {
            refs.push(row?);
        }
        if !refs.is_empty() {
            map.insert(nid.clone(), refs);
        }
    }
    Ok(map)
}

fn find_existing_by_source_ref_in_tx(
    tx: &Transaction<'_>,
    project: &str,
    source_ref: &str,
) -> Result<Option<(Node, ProjectNoteKind, String, bool)>, StoreError> {
    let row = tx
        .query_row(
            &format!(
                "SELECT {QUALIFIED_NODE_COLUMNS}, pn.note_kind, pn.title, pn.thought_field_visible \
                 FROM nodes n \
                 JOIN v8_project_nodes pn ON pn.node_id = n.id \
                 WHERE pn.project_slug = ?1 \
                   AND json_extract(n.meta_json, '$.source_ref') = ?2 \
                   AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
                   AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                 ORDER BY n.created_at DESC, n.id ASC LIMIT 1"
            ),
            params![project, source_ref],
            |r| {
                let node = row_to_node(r)?;
                let nk_raw: String = r.get(14)?;
                let title: String = r.get(15)?;
                let tfv: i64 = r.get(16)?;
                Ok((node, nk_raw, title, tfv != 0))
            },
        )
        .optional()?;
    Ok(row.and_then(|(node, nk_raw, title, tfv)| {
        ProjectNoteKind::parse(&nk_raw).map(|nk| (node, nk, title, tfv))
    }))
}

impl Vault {
    /// Record an immutable Plane 2 project note (`decision`, `outcome`, `retro`, `invariant`,
    /// `session_summary`, `plan`) with optional soft `code_refs` and bi-temporal `supersedes` /
    /// `contradicts` / `supports` links.
    pub fn record_project_note(
        &self,
        request: RecordProjectNoteRequest,
    ) -> Result<RecordProjectNoteOutcome, McpToolError> {
        let project = normalize_project_slug(&request.project)?;
        let content = request.content.trim().to_owned();
        if content.is_empty() || content.chars().count() > 32_768 {
            return Err(StoreError::InvalidInput(
                "project note content must be 1..=32768 non-whitespace characters".into(),
            )
            .into());
        }
        let title = match request.title.as_deref().map(str::trim) {
            None | Some("") => String::new(),
            Some(t) => {
                if t.chars().count() > 256 || t.chars().any(char::is_control) {
                    return Err(StoreError::InvalidInput(
                        "project note title must be <= 256 printable characters".into(),
                    )
                    .into());
                }
                t.to_owned()
            }
        };
        if request.code_refs.len() > MAX_CODE_REFS_PER_NOTE {
            return Err(StoreError::InvalidInput(format!(
                "code_refs may contain at most {MAX_CODE_REFS_PER_NOTE} entries"
            ))
            .into());
        }
        let mut code_refs = Vec::with_capacity(request.code_refs.len());
        let mut seen_refs = BTreeSet::new();
        for cr in &request.code_refs {
            let clean = cr.sanitized()?;
            let key = (
                clean.file_path.clone(),
                clean.symbol_name.clone().unwrap_or_default(),
            );
            if seen_refs.insert(key) {
                code_refs.push(clean);
            }
        }
        let supersedes = sanitize_id_list(&request.supersedes, "supersedes")?;
        let contradicts = sanitize_id_list(&request.contradicts, "contradicts")?;
        let supports = sanitize_id_list(&request.supports, "supports")?;
        if request.tags.len() > MAX_TAGS_PER_NOTE {
            return Err(StoreError::InvalidInput(format!(
                "tags may contain at most {MAX_TAGS_PER_NOTE} entries"
            ))
            .into());
        }
        let mut tags = Vec::new();
        let mut seen_tags = BTreeSet::new();
        for raw_tag in &request.tags {
            let clean = raw_tag.trim().trim_start_matches('#').to_ascii_lowercase();
            if clean.is_empty() || clean.len() > 64 {
                return Err(StoreError::InvalidInput(format!("invalid tag `{raw_tag}`")).into());
            }
            if seen_tags.insert(clean.clone()) {
                tags.push(clean);
            }
        }
        let source_ref = match request.source_ref.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(sr) => {
                if sr.chars().count() > 256 || sr.chars().any(char::is_control) {
                    return Err(StoreError::InvalidInput(
                        "source_ref must be <= 256 printable characters".into(),
                    )
                    .into());
                }
                Some(sr.to_owned())
            }
        };

        let as_human = request.as_human;
        let thought_field_visible = request.thought_field_visible.unwrap_or(false);
        if !as_human && thought_field_visible {
            return Err(StoreError::BotCannotAuthorChange.into());
        }
        let visibility = match (as_human, request.visibility) {
            (false, None | Some(Visibility::Staged)) => Visibility::Staged,
            (false, Some(_)) => {
                return Err(StoreError::VisibilityRequiresHuman.into());
            }
            (true, Some(v)) => v,
            (true, None) => Visibility::Staged,
        };
        let clean_model = normalize_optional_model_id(request.model.as_deref())?;
        let bot_label = derived_bot_label("stet-project", clean_model.as_deref())?;
        let note_kind = request.note_kind;
        let created_at_override = request.created_at;
        if let Some(ts) = created_at_override {
            if ts < 0 {
                return Err(StoreError::InvalidInput("created_at must be >= 0".into()).into());
            }
        }

        let outer = self.writer.write_value(
            move |tx| -> Result<Result<RecordProjectNoteOutcome, McpToolError>, StoreError> {
                ensure_project_tables(tx)?;
                let now = created_at_override.unwrap_or_else(now_ms);

                // Idempotency check on `(project, source_ref)` before minting.
                if let Some(ref sr) = source_ref {
                    if let Some((existing_node, existing_kind, existing_title, existing_tfv)) =
                        find_existing_by_source_ref_in_tx(tx, &project, sr)?
                    {
                        let existing_refs =
                            load_code_refs_for_nodes_in_conn(tx, std::slice::from_ref(&existing_node.id))?
                                .remove(&existing_node.id)
                                .unwrap_or_default();
                        return Ok(Ok(RecordProjectNoteOutcome {
                            created: false,
                            project,
                            note_kind: existing_kind,
                            title: existing_title,
                            thought_field_visible: existing_tfv,
                            node: existing_node,
                            code_refs: existing_refs,
                            arrows: Vec::new(),
                            autowire: None,
                        }));
                    }
                }

                // Fail-closed readability check on all target node IDs.
                for tid in supersedes
                    .iter()
                    .chain(contradicts.iter())
                    .chain(supports.iter())
                {
                    if !is_readable_target_in_tx(tx, tid)? {
                        return Ok(Err(McpToolError::Store(StoreError::PostNotFound(
                            tid.clone(),
                        ))));
                    }
                }

                // Resolve actor & enforce bot posture + trailing-hour ceiling when `!as_human`.
                let (author_pubkey, author_role, arrow_status, origin_tag) = if as_human {
                    let root_pk: String = tx.query_row(
                        "SELECT root_pubkey FROM vault_identity WHERE id = 1",
                        [],
                        |r| r.get(0),
                    )?;
                    (root_pk, AuthorRole::Human, ArrowStatus::Canon, "stet-project-cli")
                } else {
                    let bot = ensure_derived_actor_in_tx(tx, AuthorRole::Bot, &bot_label)?;
                    let cap_for_eff = |eff: &super::posture::EffectiveModelPolicy| -> usize {
                        if eff.auto_adapted {
                            if eff.effective_profile == "summoned" {
                                0
                            } else {
                                10
                            }
                        } else if eff.effective_profile == "summoned" {
                            10
                        } else {
                            MAX_PROJECT_BOT_NOTES_PER_HOUR
                        }
                    };
                    let hourly_cap = if let Some(ref m_id) = clean_model {
                        let eff = super::posture::resolve_effective_model_policy_in(
                            tx,
                            ActiveProfile::Revising,
                            m_id,
                        )?;
                        cap_for_eff(&eff)
                    } else {
                        let mut cap = MAX_PROJECT_BOT_NOTES_PER_HOUR;
                        for eff in super::posture::resolve_all_effective_model_policies_in(
                            tx,
                            ActiveProfile::Revising,
                        )? {
                            cap = cap.min(cap_for_eff(&eff));
                        }
                        cap
                    };
                    let since = now.saturating_sub(ONE_HOUR_MS);
                    let recent_count: i64 = tx.query_row(
                        "SELECT count(*) FROM nodes n \
                         JOIN v8_project_nodes pn ON pn.node_id = n.id \
                         WHERE n.author_role = 'bot' AND n.created_at >= ?1 \
                           AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
                           AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned'",
                        params![since],
                        |r| r.get(0),
                    )?;
                    if recent_count.max(0) as usize >= hourly_cap {
                        return Ok(Err(McpToolError::OverBudget {
                            node_id: bot_label.clone(),
                            open: recent_count.max(0) as usize,
                            max: hourly_cap,
                        }));
                    }
                    (bot.pubkey, AuthorRole::Bot, ArrowStatus::Proposed, "stet-project-mcp")
                };

                let mut signed_meta = serde_json::Map::new();
                signed_meta.insert("origin".into(), json!(origin_tag));
                signed_meta.insert("plane".into(), json!("project"));
                signed_meta.insert("project".into(), json!(project));
                signed_meta.insert("note_kind".into(), json!(note_kind.as_str()));
                if !title.is_empty() {
                    signed_meta.insert("title".into(), json!(title));
                }
                if !code_refs.is_empty() {
                    signed_meta.insert(
                        "code_refs".into(),
                        serde_json::to_value(&code_refs)
                            .map_err(|e| StoreError::Internal(e.to_string()))?,
                    );
                }
                if let Some(ref sr) = source_ref {
                    signed_meta.insert("source_ref".into(), json!(sr));
                }
                if !as_human {
                    signed_meta.insert("proposed_by".into(), json!(bot_label));
                }

                let local_meta = json!({
                    "plane": "project",
                    "project": project,
                    "note_kind": note_kind.as_str(),
                    "title": title,
                    "taste_exclude": !thought_field_visible,
                    "thought_field_visible": thought_field_visible,
                })
                .to_string();

                let body_for_search = if title.is_empty() || content.starts_with(&title) {
                    content.clone()
                } else {
                    format!("{title}\n\n{content}")
                };

                let mut new_node = NewNode {
                    id: String::new(),
                    kind: NodeKind::Block,
                    author_pubkey: author_pubkey.clone(),
                    parent_id: None,
                    span: None,
                    content: body_for_search,
                    visibility,
                    publish_after: None,
                    heads: Vec::new(),
                    meta_json: Some(Value::Object(signed_meta).to_string()),
                    created_at: now,
                };
                let canonical = super::model::canonical_heads(&new_node.heads);
                let merged_meta = super::merge_meta(
                    json!({"head_hash": canonical.head_hash, "heads": canonical.heads}),
                    new_node.meta_json.as_deref(),
                )?;
                let expected_id =
                    super::signing::compute_node_id(&new_node, author_role, &merged_meta);
                let (node_id, created) = if node_in_tx(tx, &expected_id)?.is_some() {
                    (expected_id, false)
                } else {
                    new_node.id.clear();
                    (
                        insert_node_with_local_meta_in_tx(tx, &new_node, &local_meta)?,
                        true,
                    )
                };

                tx.execute(
                    "INSERT INTO v8_project_nodes \
                       (node_id, project_slug, note_kind, title, thought_field_visible, created_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                     ON CONFLICT(node_id) DO UPDATE SET \
                       project_slug = excluded.project_slug, \
                       note_kind = excluded.note_kind, \
                       title = excluded.title",
                    params![
                        node_id,
                        project,
                        note_kind.as_str(),
                        title,
                        if thought_field_visible { 1i64 } else { 0i64 },
                        now
                    ],
                )?;

                for cr in &code_refs {
                    tx.execute(
                        "INSERT INTO v8_project_code_refs \
                           (node_id, project_slug, file_path, symbol_name, commit_sha) \
                         VALUES (?1, ?2, ?3, ?4, ?5) \
                         ON CONFLICT(node_id, file_path, symbol_name) DO UPDATE SET \
                           commit_sha = CASE WHEN excluded.commit_sha <> '' \
                                             THEN excluded.commit_sha \
                                             ELSE v8_project_code_refs.commit_sha END",
                        params![
                            node_id,
                            project,
                            cr.file_path,
                            cr.symbol_name.as_deref().unwrap_or(""),
                            cr.commit_sha.as_deref().unwrap_or(""),
                        ],
                    )?;
                }

                // Wire explicit associative arrows (`supersedes`, `contradicts`, `supports`).
                let mut out_arrows = Vec::new();
                let relation_sets: [(ArrowType, &[String], &str); 3] = [
                    (
                        ArrowType::Supersedes,
                        &supersedes,
                        "project decision supersedes prior note",
                    ),
                    (
                        ArrowType::Contradicts,
                        &contradicts,
                        "project decision conflicts with prior note",
                    ),
                    (
                        ArrowType::Supports,
                        &supports,
                        "project decision supports prior note",
                    ),
                ];
                for (atype, targets, rationale) in relation_sets {
                    for tid in targets {
                        if tid == &node_id {
                            continue;
                        }
                        let existing_aid: Option<String> = tx
                            .query_row(
                                "SELECT id FROM arrows \
                                 WHERE source_id = ?1 AND target_id = ?2 AND role = 'associative' \
                                   AND type = ?3 AND status <> 'pruned' AND valid_until IS NULL \
                                 ORDER BY created_at, id LIMIT 1",
                                params![node_id, tid, atype.as_str()],
                                |r| r.get(0),
                            )
                            .optional()?;
                        let aid = match existing_aid {
                            Some(id) => id,
                            None => insert_arrow_returning_id_in_tx(
                                tx,
                                &NewArrow {
                                    id: String::new(),
                                    source_id: node_id.clone(),
                                    target_id: tid.clone(),
                                    role: ArrowRole::Associative,
                                    arrow_type: atype.clone(),
                                    author_pubkey: author_pubkey.clone(),
                                    status: arrow_status,
                                    rationale: Some(rationale.to_owned()),
                                    meta_json: Some(json!({"project": project}).to_string()),
                                    valid_from: now,
                                    valid_until: None,
                                    created_at: now,
                                },
                            )?,
                        };
                        upsert_witness_if_source_node_in_tx(tx, &node_id, &aid, true, now)?;
                        if let Some(a) = arrow_in_tx(tx, &aid)? {
                            out_arrows.push(a);
                        }
                    }
                }

                // Wire explicit `#tag` meme anchors.
                for tag in &tags {
                    let meme_id = ensure_meme_with_formula_in_tx(
                        tx,
                        tag,
                        as_human,
                        None,
                        now,
                    )?
                    .node
                    .id;
                    let existing_aid: Option<String> = tx
                        .query_row(
                            "SELECT id FROM arrows \
                             WHERE source_id = ?1 AND target_id = ?2 AND role = 'associative' \
                               AND type = 'tagged_with' AND status <> 'pruned' \
                             ORDER BY created_at, id LIMIT 1",
                            params![node_id, meme_id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    let aid = match existing_aid {
                        Some(id) => id,
                        None => insert_arrow_returning_id_in_tx(
                            tx,
                            &NewArrow {
                                id: String::new(),
                                source_id: node_id.clone(),
                                target_id: meme_id,
                                role: ArrowRole::Associative,
                                arrow_type: ArrowType::TaggedWith,
                                author_pubkey: author_pubkey.clone(),
                                status: arrow_status,
                                rationale: Some(format!("project:{project} tag #{tag}")),
                                meta_json: Some(json!({"project": project}).to_string()),
                                valid_from: now,
                                valid_until: None,
                                created_at: now,
                            },
                        )?,
                    };
                    upsert_witness_if_source_node_in_tx(tx, &node_id, &aid, true, now)?;
                    if let Some(a) = arrow_in_tx(tx, &aid)? {
                        out_arrows.push(a);
                    }
                }

                let autowire = autowire_node_in_tx(tx, &node_id, now)?;
                let node = node_in_tx(tx, &node_id)?
                    .ok_or_else(|| StoreError::Internal("project note vanished after insert".into()))?;

                Ok(Ok(RecordProjectNoteOutcome {
                    created,
                    project,
                    note_kind,
                    title,
                    thought_field_visible,
                    node,
                    code_refs,
                    arrows: out_arrows,
                    autowire: Some(autowire),
                }))
            },
        );

        match outer {
            Err(err) => Err(McpToolError::Store(err)),
            Ok(inner) => inner,
        }
    }

    /// Human-only toggle controlling whether an existing project note is also surfaced in default
    /// Plane 1 (`"solo"`) retrieval. Never exposed on MCP.
    pub fn set_project_thought_field_visibility(
        &self,
        request: SetProjectThoughtFieldVisibilityRequest,
    ) -> Result<Node, StoreError> {
        let nid = request.node_id.trim().to_owned();
        if nid.is_empty() {
            return Err(StoreError::InvalidInput("node_id must not be empty".into()));
        }
        let visible = request.thought_field_visible;
        self.writer.write_value(move |tx| {
            ensure_project_tables(tx)?;
            let updated = tx.execute(
                "UPDATE v8_project_nodes SET thought_field_visible = ?1 WHERE node_id = ?2",
                params![if visible { 1i64 } else { 0i64 }, nid],
            )?;
            if updated == 0 {
                return Err(StoreError::PostNotFound(nid));
            }
            let current_local: String = tx.query_row(
                "SELECT local_meta_json FROM nodes WHERE id = ?1",
                params![nid],
                |r| r.get(0),
            )?;
            let mut map = serde_json::from_str::<serde_json::Map<String, Value>>(&current_local)
                .unwrap_or_default();
            map.insert("thought_field_visible".into(), json!(visible));
            map.insert("taste_exclude".into(), json!(!visible));
            let new_local = Value::Object(map).to_string();
            tx.execute(
                "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                params![new_local, nid],
            )?;
            node_in_tx(tx, &nid)?.ok_or_else(|| StoreError::PostNotFound(nid))
        })
    }

    /// List all readable Plane 2 projects with per-kind note counts and code-ref counts.
    pub fn list_projects(&self) -> Result<ListProjectsResponse, StoreError> {
        self.read_only(|conn| {
            if !project_tables_exist(conn)? {
                return Ok(ListProjectsResponse {
                    projects: Vec::new(),
                });
            }
            let sql = format!(
                "SELECT pn.project_slug, pn.note_kind, count(*), max(n.created_at) \
                 FROM v8_project_nodes pn \
                 JOIN nodes n ON n.id = pn.node_id \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE {READABLE_PREDICATE} \
                 GROUP BY pn.project_slug, pn.note_kind \
                 ORDER BY pn.project_slug, pn.note_kind"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            let mut by_slug: BTreeMap<String, ProjectSummaryItem> = BTreeMap::new();
            for row in rows {
                let (slug, kind, cnt, max_ts) = row?;
                let entry = by_slug
                    .entry(slug.clone())
                    .or_insert_with(|| ProjectSummaryItem {
                        project: slug,
                        total_notes: 0,
                        counts_by_kind: BTreeMap::new(),
                        code_ref_count: 0,
                        latest_created_at: 0,
                    });
                let c = cnt.max(0) as usize;
                entry.total_notes += c;
                entry.counts_by_kind.insert(kind, c);
                entry.latest_created_at = entry.latest_created_at.max(max_ts);
            }

            let ref_sql = format!(
                "SELECT cr.project_slug, count(*) \
                 FROM v8_project_code_refs cr \
                 JOIN nodes n ON n.id = cr.node_id \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE {READABLE_PREDICATE} \
                 GROUP BY cr.project_slug"
            );
            let mut ref_stmt = conn.prepare(&ref_sql)?;
            let ref_rows =
                ref_stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for row in ref_rows {
                let (slug, cnt) = row?;
                if let Some(entry) = by_slug.get_mut(&slug) {
                    entry.code_ref_count = cnt.max(0) as usize;
                }
            }

            Ok(ListProjectsResponse {
                projects: by_slug.into_values().collect(),
            })
        })
    }

    /// Read-only cross-plane lookup returning Plane 2 engineering decisions, supersession trails,
    /// and open tensions referencing `file_path` and/or `symbol_name`. Strictly fail-closed
    /// against `vault_only`, `off_the_record`, `shredded`, and pruned notes.
    pub fn project_decisions_for_code(
        &self,
        request: ProjectCodeDecisionsRequest,
    ) -> Result<ProjectCodeDecisionsResponse, StoreError> {
        let project = match request.project.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(raw) => Some(normalize_project_slug(raw)?),
        };
        let file_path = request
            .file_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.replace('\\', "/").trim_start_matches("./").to_owned());
        let symbol_name = request
            .symbol_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if file_path.is_none() && symbol_name.is_none() {
            return Err(StoreError::InvalidInput(
                "project_decisions_for_code requires at least one of file_path or symbol_name"
                    .into(),
            ));
        }
        let as_of = request.as_of.unwrap_or_else(now_ms);
        let limit = request.limit.unwrap_or(20).clamp(1, 100);

        self.read_only(move |conn| {
            if !project_tables_exist(conn)? {
                return Ok(ProjectCodeDecisionsResponse {
                    project,
                    file_path,
                    symbol_name,
                    subgraph_watermark: compute_subgraph_watermark(
                        &BTreeSet::new(),
                        &BTreeSet::new(),
                        None,
                    ),
                    live_decisions: Vec::new(),
                    superseded_decisions: Vec::new(),
                    open_tensions: Vec::new(),
                });
            }

            // Collect readable candidate node IDs whose `code_refs` match file_path and/or symbol.
            let mut matched_ids: BTreeSet<String> = BTreeSet::new();
            let sql = format!(
                "SELECT DISTINCT cr.node_id, cr.file_path, cr.symbol_name \
                 FROM v8_project_code_refs cr \
                 JOIN nodes n ON n.id = cr.node_id \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE {READABLE_PREDICATE} \
                   AND n.created_at <= ?1 \
                   AND (?2 IS NULL OR cr.project_slug = ?2)"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![as_of, project], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            let bare_symbol = symbol_name.as_deref().map(|s| {
                s.rsplit([':', '.', '/'])
                    .next()
                    .unwrap_or(s)
                    .to_ascii_lowercase()
            });
            let full_symbol = symbol_name.as_deref().map(str::to_ascii_lowercase);
            for row in rows {
                let (nid, cr_file, cr_sym) = row?;
                let file_hit = file_path.as_deref().is_some_and(|want| {
                    cr_file == want
                        || cr_file.ends_with(&format!("/{want}"))
                        || want.ends_with(&format!("/{cr_file}"))
                });
                let sym_hit = if cr_sym.is_empty() {
                    false
                } else {
                    let cr_lower = cr_sym.to_ascii_lowercase();
                    let cr_bare = cr_lower.rsplit([':', '.', '/']).next().unwrap_or(&cr_lower);
                    full_symbol.as_deref() == Some(cr_lower.as_str())
                        || bare_symbol.as_deref() == Some(cr_bare)
                };
                if sym_hit || file_hit {
                    matched_ids.insert(nid);
                }
            }

            if matched_ids.is_empty() {
                return Ok(ProjectCodeDecisionsResponse {
                    project,
                    file_path,
                    symbol_name,
                    subgraph_watermark: compute_subgraph_watermark(
                        &BTreeSet::new(),
                        &BTreeSet::new(),
                        None,
                    ),
                    live_decisions: Vec::new(),
                    superseded_decisions: Vec::new(),
                    open_tensions: Vec::new(),
                });
            }

            // Expand forward along readable `supersedes` chains so terminal replacements surface.
            let mut expanded_ids = matched_ids.clone();
            let mut frontier: Vec<String> = matched_ids.iter().cloned().collect();
            let mut sup_stmt = conn.prepare(
                "SELECT a.id, a.source_id, a.target_id, a.status, a.valid_from \
                 FROM arrows a \
                 JOIN nodes src ON src.id = a.source_id \
                 JOIN node_effective_visibility ev ON ev.node_id = src.id \
                 WHERE a.target_id = ?1 \
                   AND a.role = 'associative' AND a.type = 'supersedes' \
                   AND a.status <> 'pruned' AND a.valid_from <= ?2 \
                   AND src.created_at <= ?2 \
                   AND ev.effective_visibility <> 'vault_only' \
                   AND COALESCE(json_extract(src.meta_json, '$.ui_state'), '') <> 'pruned' \
                   AND COALESCE(json_extract(src.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                   AND COALESCE(json_extract(src.local_meta_json, '$.off_the_record'), 0) = 0 \
                   AND COALESCE(json_extract(src.local_meta_json, '$.shredded'), 0) = 0",
            )?;
            let mut canon_superseded_by: BTreeMap<String, (String, i64)> = BTreeMap::new();
            let mut proposed_superseded_by: BTreeMap<String, Vec<String>> = BTreeMap::new();
            let mut arrow_ids: BTreeSet<String> = BTreeSet::new();

            while let Some(cur) = frontier.pop() {
                let srows = sup_stmt.query_map(params![cur, as_of], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                })?;
                for r in srows {
                    let (aid, newer, older, status, valid_from) = r?;
                    arrow_ids.insert(aid);
                    if status == "canon" {
                        canon_superseded_by
                            .entry(older)
                            .and_modify(|prev| {
                                if valid_from >= prev.1 {
                                    *prev = (newer.clone(), valid_from);
                                }
                            })
                            .or_insert((newer.clone(), valid_from));
                    } else {
                        let list = proposed_superseded_by.entry(older).or_default();
                        if !list.contains(&newer) {
                            list.push(newer.clone());
                        }
                    }
                    if expanded_ids.insert(newer.clone()) {
                        frontier.push(newer);
                    }
                }
            }
            drop(sup_stmt);

            let id_vec: Vec<String> = expanded_ids.iter().cloned().collect();
            let refs_map = load_code_refs_for_nodes_in_conn(conn, &id_vec)?;
            let mut hydrated: BTreeMap<String, (Node, String, ProjectNoteKind, String)> =
                BTreeMap::new();
            let hydrate_sql = format!(
                "SELECT {QUALIFIED_NODE_COLUMNS}, pn.project_slug, pn.note_kind, pn.title \
                 FROM nodes n \
                 JOIN v8_project_nodes pn ON pn.node_id = n.id \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE n.id = ?1 AND {READABLE_PREDICATE}"
            );
            let mut h_stmt = conn.prepare(&hydrate_sql)?;
            for nid in &id_vec {
                if let Some((node, slug, nk_raw, title)) = h_stmt
                    .query_row(params![nid], |r| {
                        Ok((
                            row_to_node(r)?,
                            r.get::<_, String>(14)?,
                            r.get::<_, String>(15)?,
                            r.get::<_, String>(16)?,
                        ))
                    })
                    .optional()?
                {
                    if let Some(nk) = ProjectNoteKind::parse(&nk_raw) {
                        hydrated.insert(nid.clone(), (node, slug, nk, title));
                    }
                }
            }
            drop(h_stmt);

            let mut live_decisions = Vec::new();
            let mut superseded_decisions = Vec::new();
            for (nid, (node, slug, nk, title)) in &hydrated {
                let (sup_by, sup_at) = canon_superseded_by
                    .get(nid)
                    .map(|(s, t)| (Some(s.clone()), Some(*t)))
                    .unwrap_or((None, None));
                let prop_sup = proposed_superseded_by.get(nid).cloned().unwrap_or_default();
                let view = ProjectDecisionView {
                    node_id: nid.clone(),
                    project: slug.clone(),
                    note_kind: *nk,
                    title: title.clone(),
                    content: node.content.clone(),
                    author_role: node.author_role,
                    created_at: node.created_at,
                    code_refs: refs_map.get(nid).cloned().unwrap_or_default(),
                    superseded_by: sup_by.clone(),
                    superseded_at: sup_at,
                    proposed_superseded_by: prop_sup,
                };
                if sup_by.is_some() {
                    superseded_decisions.push(view);
                } else {
                    live_decisions.push(view);
                }
            }
            live_decisions.sort_by(|a, b| {
                b.created_at
                    .cmp(&a.created_at)
                    .then_with(|| a.node_id.cmp(&b.node_id))
            });
            superseded_decisions.sort_by(|a, b| {
                b.created_at
                    .cmp(&a.created_at)
                    .then_with(|| a.node_id.cmp(&b.node_id))
            });
            live_decisions.truncate(limit);
            superseded_decisions.truncate(limit);

            // Open tensions (`contradicts`) among visible hydrated nodes.
            let mut open_tensions = Vec::new();
            let mut t_stmt = conn.prepare(
                "SELECT id, source_id, target_id, status, json_extract(meta_json, '$.rationale') \
                 FROM arrows \
                 WHERE role = 'associative' AND type = 'contradicts' \
                   AND status <> 'pruned' AND valid_from <= ?1 \
                   AND (valid_until IS NULL OR valid_until > ?1) \
                   AND (source_id = ?2 OR target_id = ?2) \
                 ORDER BY created_at DESC, id ASC",
            )?;
            let mut seen_tensions = BTreeSet::new();
            for nid in hydrated.keys() {
                let rows = t_stmt.query_map(params![as_of, nid], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                })?;
                for row in rows {
                    let (aid, src, dst, status_raw, rationale) = row?;
                    if !seen_tensions.insert(aid.clone()) {
                        continue;
                    }
                    let (Some((s_node, _, _, _)), Some((t_node, _, _, _))) =
                        (hydrated.get(&src), hydrated.get(&dst))
                    else {
                        continue;
                    };
                    let status =
                        ArrowStatus::from_stored(&status_raw).unwrap_or(ArrowStatus::Proposed);
                    arrow_ids.insert(aid.clone());
                    open_tensions.push(ProjectTensionView {
                        arrow_id: aid,
                        source_id: src,
                        target_id: dst,
                        status,
                        rationale,
                        source_excerpt: excerpt_clean(&s_node.content, 160),
                        target_excerpt: excerpt_clean(&t_node.content, 160),
                    });
                }
            }

            let wm_nodes: BTreeSet<String> = hydrated.keys().cloned().collect();
            let subgraph_watermark = compute_subgraph_watermark(&wm_nodes, &arrow_ids, None);

            Ok(ProjectCodeDecisionsResponse {
                project,
                file_path,
                symbol_name,
                subgraph_watermark,
                live_decisions,
                superseded_decisions,
                open_tensions,
            })
        })
    }

    /// Render a deterministic, read-only watermarked Markdown brief for one Plane 2 project.
    pub fn render_project_markdown(
        &self,
        request: RenderProjectMarkdownRequest,
    ) -> Result<RenderProjectMarkdownResponse, StoreError> {
        let project = normalize_project_slug(&request.project)?;
        let as_of = request.as_of.unwrap_or_else(now_ms);
        if as_of < 0 {
            return Err(StoreError::InvalidInput("as_of must be >= 0".into()));
        }

        self.read_only(move |conn| {
            if !project_tables_exist(conn)? {
                let wm = compute_subgraph_watermark(&BTreeSet::new(), &BTreeSet::new(), None);
                let markdown = format!(
                    "---\nproject: {project}\nsubgraph_watermark: {wm}\ngenerated_by: stet-v8.2\nread_only: true\nlive_count: 0\nsuperseded_count: 0\n---\n\n# Project Brief: `{project}`\n\n_No readable project notes recorded yet._\n"
                );
                return Ok(RenderProjectMarkdownResponse {
                    project,
                    subgraph_watermark: wm,
                    live_count: 0,
                    superseded_count: 0,
                    tension_count: 0,
                    markdown,
                });
            }

            let sql = format!(
                "SELECT {QUALIFIED_NODE_COLUMNS}, pn.note_kind, pn.title \
                 FROM nodes n \
                 JOIN v8_project_nodes pn ON pn.node_id = n.id \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE pn.project_slug = ?1 AND n.created_at <= ?2 AND {READABLE_PREDICATE} \
                 ORDER BY n.created_at DESC, n.id ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![project, as_of], |r| {
                Ok((
                    row_to_node(r)?,
                    r.get::<_, String>(14)?,
                    r.get::<_, String>(15)?,
                ))
            })?;
            let mut nodes_by_id: BTreeMap<String, (Node, ProjectNoteKind, String)> = BTreeMap::new();
            for row in rows {
                let (node, nk_raw, title) = row?;
                if let Some(nk) = ProjectNoteKind::parse(&nk_raw) {
                    nodes_by_id.insert(node.id.clone(), (node, nk, title));
                }
            }
            drop(stmt);

            let node_ids: Vec<String> = nodes_by_id.keys().cloned().collect();
            let refs_map = load_code_refs_for_nodes_in_conn(conn, &node_ids)?;

            // Collect canon `supersedes` and active `contradicts` arrows among these nodes.
            let mut superseded_by: BTreeMap<String, (String, i64)> = BTreeMap::new();
            let mut arrow_ids: BTreeSet<String> = BTreeSet::new();
            let mut tensions: Vec<ProjectTensionView> = Vec::new();
            let mut seen_tensions: BTreeSet<String> = BTreeSet::new();

            let mut a_stmt = conn.prepare(
                "SELECT id, source_id, target_id, type, status, valid_from, valid_until, \
                        json_extract(meta_json, '$.rationale') \
                 FROM arrows \
                 WHERE role = 'associative' AND type IN ('supersedes', 'contradicts') \
                   AND status <> 'pruned' AND valid_from <= ?1 \
                 ORDER BY created_at DESC, id ASC",
            )?;
            let a_rows = a_stmt.query_map(params![as_of], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                ))
            })?;
            for row in a_rows {
                let (aid, src, dst, atype, status_raw, valid_from, valid_until, rationale) = row?;
                let (Some((s_node, _, _)), Some((t_node, _, _))) =
                    (nodes_by_id.get(&src), nodes_by_id.get(&dst))
                else {
                    continue;
                };
                if atype == "supersedes" && status_raw == "canon" {
                    arrow_ids.insert(aid);
                    superseded_by
                        .entry(dst)
                        .and_modify(|prev| {
                            if valid_from >= prev.1 {
                                *prev = (src.clone(), valid_from);
                            }
                        })
                        .or_insert((src, valid_from));
                } else if atype == "contradicts"
                    && valid_until.is_none_or(|u| u > as_of)
                    && seen_tensions.insert(aid.clone())
                {
                    arrow_ids.insert(aid.clone());
                    let status = ArrowStatus::from_stored(&status_raw)
                        .unwrap_or(ArrowStatus::Proposed);
                    tensions.push(ProjectTensionView {
                        arrow_id: aid,
                        source_id: src,
                        target_id: dst,
                        status,
                        rationale,
                        source_excerpt: excerpt_clean(&s_node.content, 160),
                        target_excerpt: excerpt_clean(&t_node.content, 160),
                    });
                }
            }
            drop(a_stmt);

            let mut live_by_kind: BTreeMap<ProjectNoteKind, Vec<&(Node, ProjectNoteKind, String)>> =
                BTreeMap::new();
            let mut superseded_items: Vec<(&Node, ProjectNoteKind, &str, &str, i64)> = Vec::new();
            let mut live_count = 0usize;
            for (nid, tuple) in &nodes_by_id {
                if let Some((newer, ts)) = superseded_by.get(nid) {
                    superseded_items.push((&tuple.0, tuple.1, &tuple.2, newer.as_str(), *ts));
                } else {
                    live_count += 1;
                    live_by_kind.entry(tuple.1).or_default().push(tuple);
                }
            }
            for items in live_by_kind.values_mut() {
                items.sort_by(|a, b| {
                    b.0.created_at
                        .cmp(&a.0.created_at)
                        .then_with(|| a.0.id.cmp(&b.0.id))
                });
            }
            superseded_items.sort_by(|a, b| {
                b.4.cmp(&a.4).then_with(|| a.0.id.cmp(&b.0.id))
            });

            let wm_nodes: BTreeSet<String> = nodes_by_id.keys().cloned().collect();
            let wm = compute_subgraph_watermark(&wm_nodes, &arrow_ids, None);

            let mut md = String::new();
            md.push_str(&format!(
                "---\nproject: {project}\nsubgraph_watermark: {wm}\ngenerated_by: stet-v8.2\nread_only: true\nlive_count: {live_count}\nsuperseded_count: {}\n---\n\n# Project Brief: `{project}`\n\n> Read-only watermarked projection from encrypted `stet` Plane 2 (`slice_id: project:{project}`).\n\n",
                superseded_items.len()
            ));

            let section_order: [(&str, &[ProjectNoteKind]); 4] = [
                ("Invariants", &[ProjectNoteKind::Invariant]),
                ("Live Decisions", &[ProjectNoteKind::Decision]),
                (
                    "Outcomes & Plans",
                    &[ProjectNoteKind::Outcome, ProjectNoteKind::Plan],
                ),
                (
                    "Retros & Session Summaries",
                    &[ProjectNoteKind::Retro, ProjectNoteKind::SessionSummary],
                ),
            ];
            for (heading, kinds) in section_order {
                let mut entries: Vec<&(Node, ProjectNoteKind, String)> = Vec::new();
                for k in kinds {
                    if let Some(list) = live_by_kind.get(k) {
                        entries.extend(list.iter().copied());
                    }
                }
                if entries.is_empty() {
                    continue;
                }
                entries.sort_by(|a, b| {
                    b.0.created_at
                        .cmp(&a.0.created_at)
                        .then_with(|| a.0.id.cmp(&b.0.id))
                });
                md.push_str(&format!("## {heading}\n\n"));
                for (node, nk, title) in entries {
                    let date_iso = super::routing::format_epoch_ms_iso_date(node.created_at);
                    let short_id = &node.id[..node.id.len().min(12)];
                    let header_title = if title.is_empty() {
                        excerpt_clean(&node.content, 72)
                    } else {
                        title.clone()
                    };
                    md.push_str(&format!(
                        "### {header_title}\n- **ID:** `{short_id}` | **Kind:** `{}` | **Author:** `{}` | **Date:** `{date_iso}`\n",
                        nk.as_str(),
                        node.author_role.as_str()
                    ));
                    if let Some(crs) = refs_map.get(&node.id) {
                        let rendered: Vec<String> = crs
                            .iter()
                            .map(|c| match &c.symbol_name {
                                Some(sym) => format!("`{}#{sym}`", c.file_path),
                                None => format!("`{}`", c.file_path),
                            })
                            .collect();
                        md.push_str(&format!("- **Code refs:** {}\n", rendered.join(", ")));
                    }
                    md.push('\n');
                    md.push_str(node.content.trim());
                    md.push_str("\n\n");
                }
            }

            if !tensions.is_empty() {
                md.push_str("## Open Tensions\n\n");
                for t in &tensions {
                    let s_short = &t.source_id[..t.source_id.len().min(12)];
                    let t_short = &t.target_id[..t.target_id.len().min(12)];
                    md.push_str(&format!(
                        "- `{s_short}` contradicts `{t_short}` (`{}`): {} ⚔ {}\n",
                        t.status.as_str(),
                        t.source_excerpt,
                        t.target_excerpt
                    ));
                }
                md.push('\n');
            }

            if !superseded_items.is_empty() {
                md.push_str("## Superseded Pivot Trail\n\n");
                for (node, nk, title, newer_id, ts) in &superseded_items {
                    let old_short = &node.id[..node.id.len().min(12)];
                    let new_short = &newer_id[..newer_id.len().min(12)];
                    let date_iso = super::routing::format_epoch_ms_iso_date(*ts);
                    let label = if title.is_empty() {
                        excerpt_clean(&node.content, 80)
                    } else {
                        (*title).to_owned()
                    };
                    md.push_str(&format!(
                        "- `{old_short}` (`{}` — {label}) superseded by `{new_short}` on `{date_iso}`\n",
                        nk.as_str()
                    ));
                }
                md.push('\n');
            }

            Ok(RenderProjectMarkdownResponse {
                project,
                subgraph_watermark: wm,
                live_count,
                superseded_count: superseded_items.len(),
                tension_count: tensions.len(),
                markdown: md,
            })
        })
    }
}
