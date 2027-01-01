//! MCP tool schemas, surface/advertisement options, and progressive-disclosure toolsets.

use std::collections::BTreeSet;
use std::env;
use std::path::PathBuf;

use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum McpSurface {
    Thought,
    Code,
    #[default]
    All,
}

impl McpSurface {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "thought" | "vault" => Some(Self::Thought),
            "code" => Some(Self::Code),
            "all" | "" => Some(Self::All),
            _ => None,
        }
    }

    pub(crate) fn includes_thought(self) -> bool {
        matches!(self, Self::Thought | Self::All)
    }

    pub(crate) fn includes_code(self) -> bool {
        matches!(self, Self::Code | Self::All)
    }
}

/// Tool advertisement mode for `tools/list` (progressive disclosure).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum McpAdvertiseMode {
    /// Advertise the full canonical tool surface upfront (default; preserves full compatibility).
    #[default]
    Full,
    /// Advertise only high-leverage core tools plus `request_tools` to expand named toolsets
    /// (`writing`, `memome`, `graph`, `code`, `peer`, `all`) on demand via
    /// `notifications/tools/list_changed`.
    Core,
}

impl McpAdvertiseMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" | "all" | "" => Some(Self::Full),
            "core" | "compact" | "progressive" => Some(Self::Core),
            _ => None,
        }
    }
}

/// Runtime options for [`run_mcp_stdio_with_options`].
#[derive(Clone, Debug, Default)]
pub struct McpRunOptions {
    pub vault_socket: Option<PathBuf>,
    pub code_socket: Option<PathBuf>,
    /// Optional remote `stet serve` HTTPS (or loopback HTTP) base URL for Planes 1–2.
    /// Plane 3 (`code_*`) always remains strictly local on `code.sock`.
    pub remote_url: Option<String>,
    /// POSIX env var name holding the Bearer token for `remote_url` (default `STET_REMOTE_TOKEN`).
    pub remote_token_env: Option<String>,
    pub surface: McpSurface,
    pub advertise: McpAdvertiseMode,
}

impl McpRunOptions {
    pub fn from_env() -> Self {
        let surface = env::var("STET_MCP_SURFACE")
            .ok()
            .and_then(|s| McpSurface::parse(&s))
            .unwrap_or(McpSurface::All);
        let advertise = env::var("STET_MCP_ADVERTISE")
            .ok()
            .and_then(|s| McpAdvertiseMode::parse(&s))
            .unwrap_or(McpAdvertiseMode::Full);
        let code_socket = env::var("STET_CODE_IPC_SOCKET")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let remote_url = env::var("STET_REMOTE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let remote_token_env = env::var("STET_REMOTE_TOKEN_ENV")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Self {
            vault_socket: None,
            code_socket,
            remote_url,
            remote_token_env,
            surface,
            advertise,
        }
    }

    /// Parse standard CLI flags shared by `stet mcp` and the standalone `stet-mcp` binary.
    pub fn apply_cli_args(&mut self, program_name: &str, args: &[String]) -> Result<(), String> {
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--surface" => {
                    let Some(val) = args.get(i + 1) else {
                        return Err(format!(
                            "{program_name}: --surface requires thought|code|all"
                        ));
                    };
                    let Some(surf) = McpSurface::parse(val) else {
                        return Err(format!(
                            "{program_name}: unknown --surface `{val}` (expected thought|code|all)"
                        ));
                    };
                    self.surface = surf;
                    i += 2;
                }
                "--advertise" => {
                    let Some(val) = args.get(i + 1) else {
                        return Err(format!("{program_name}: --advertise requires core|full"));
                    };
                    let Some(mode) = McpAdvertiseMode::parse(val) else {
                        return Err(format!(
                            "{program_name}: unknown --advertise `{val}` (expected core|full)"
                        ));
                    };
                    self.advertise = mode;
                    i += 2;
                }
                "--code-socket" => {
                    let Some(val) = args.get(i + 1) else {
                        return Err(format!("{program_name}: --code-socket requires a path"));
                    };
                    self.code_socket = Some(PathBuf::from(val));
                    i += 2;
                }
                "--remote" => {
                    let Some(val) = args.get(i + 1) else {
                        return Err(format!(
                            "{program_name}: --remote requires an https:// (or loopback http://) URL"
                        ));
                    };
                    self.remote_url = Some(val.clone());
                    i += 2;
                }
                "--token-env" => {
                    let Some(val) = args.get(i + 1) else {
                        return Err(format!(
                            "{program_name}: --token-env requires an env var name"
                        ));
                    };
                    self.remote_token_env = Some(val.clone());
                    i += 2;
                }
                other => {
                    return Err(format!("{program_name}: unknown argument `{other}`"));
                }
            }
        }
        Ok(())
    }
}

/// Per-session state tracking progressively unlocked tools in `McpAdvertiseMode::Core`.
#[derive(Clone, Debug, Default)]
pub(crate) struct McpSessionState {
    pub(crate) unlocked_tools: BTreeSet<String>,
}

pub(crate) const CORE_THOUGHT_TOOLS: &[&str] = &[
    "search_field",
    "query_timeline",
    "get_nodes",
    "get_topic_brief",
    "propose_node",
    "record_project_note",
];
pub(crate) const CORE_CODE_TOOLS: &[&str] = &["code_search", "code_context"];
pub(crate) const TOOLSET_NAMES: &[&str] = &["writing", "memome", "graph", "code", "peer", "all"];

pub(crate) fn toolset_members(name: &str, surface: McpSurface) -> Option<Vec<&'static str>> {
    let raw: &[&'static str] = match name {
        "writing" => &[
            "get_taste_profile",
            "get_cognitive_profile",
            "propose_margin_card",
            "replay_node_lineage",
            "get_recent_friction_events",
        ],
        "memome" => &[
            "get_subconscious_inbox",
            "get_memome_strands",
            "list_memome_flags",
            "set_memome_flag",
            "get_meme_web",
            "get_chronology_findings",
        ],
        "graph" => &[
            "walk_arrows",
            "get_node_subgraph",
            "get_session_turns",
            "propose_arrow",
            "audit_epistemic_topology",
        ],
        "code" => &["code_search", "code_symbol", "code_context", "code_sync"],
        "peer" => &["compute_superposition"],
        "all" => &[
            "search_field",
            "query_timeline",
            "get_session_turns",
            "get_nodes",
            "walk_arrows",
            "get_node_subgraph",
            "get_topic_brief",
            "propose_arrow",
            "propose_node",
            "replay_node_lineage",
            "get_recent_friction_events",
            "get_taste_profile",
            "get_cognitive_profile",
            "compute_superposition",
            "propose_margin_card",
            "get_meme_web",
            "get_chronology_findings",
            "get_subconscious_inbox",
            "get_memome_strands",
            "list_memome_flags",
            "audit_epistemic_topology",
            "record_project_note",
            "set_memome_flag",
            "code_search",
            "code_symbol",
            "code_context",
            "code_sync",
        ],
        _ => return None,
    };
    let filtered = raw
        .iter()
        .copied()
        .filter(|tool| {
            let is_code = matches!(
                *tool,
                "code_search" | "code_symbol" | "code_context" | "code_sync"
            );
            (is_code && surface.includes_code()) || (!is_code && surface.includes_thought())
        })
        .collect();
    Some(filtered)
}

fn request_tools_schema() -> Value {
    json!({
        "name": "request_tools",
        "description": "Progressively unlock specialized Stet MCP toolsets (`writing`, `memome`, `graph`, `code`, `peer`, `all`) or specific tool names into `tools/list` for this session (emits `notifications/tools/list_changed`).",
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "toolsets": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 6,
                    "uniqueItems": true,
                    "items": {"enum": TOOLSET_NAMES}
                },
                "tools": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 32,
                    "uniqueItems": true,
                    "items": {"type": "string", "minLength": 1, "maxLength": 64}
                }
            }
        },
        "annotations": {"readOnlyHint": true, "openWorldHint": false}
    })
}

pub(crate) const SERVER_NAME: &str = "stet-mcp";
pub(crate) const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const LATEST_PROTOCOL: &str = "2025-11-25";
pub(crate) const SUPPORTED_PROTOCOLS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
pub(crate) const SERVER_INSTRUCTIONS: &str = "\
Stet is a local, bi-temporal ontological memory vault with isolated project-memory and code-intelligence planes. Prefer 1-2 targeted calls over broad sweeps:\n\
- Topic synthesis & active canon: call `get_topic_brief` (returns verified human canon, `human_decisions` for canon user↔LLM agreements/disagreements/refinements, and `tentative_decisions` for high-confidence LLM-classified agreements/disagreements/refinements with rationales; pass `exclude_session_id` to skip the active session; use `slice_id: \"project:<slug>\"` for repo engineering memory or `\"solo\"` for personal thought-field; `lens: \"spar\"` for tensions, `\"lineage\"` for supersessions, `\"crossover\"` for cross-domain bridges).\n\
- Position shifts, LLM turns & chronological arcs: call `query_timeline` (deduplicated chronological matches plus adjacent ±N session turns, preceding/following LLM replies, and both canon `human_stance` and high-confidence `tentative_stance` agreement/disagreement/refinement badges in one call).\n\
- Full back-and-forth inside a known session: call `get_session_turns` (supports `around_node_id`, `window`, `dedup`, `compact`, `include_assistant`, returning both user and LLM turns with `model`, canon `human_stance`, and high-confidence `tentative_stance` agreement/disagreement/refinement annotations).\n\
- Targeted lookups: call `search_field` with `compact: true` (pass `include_assistant_context: true` or `kinds: [\"turn_assistant\"]` to search dialogue-context LLM replies alongside user turns, with stance annotations attached; plus optional `slice_id`, `since`, `session_id`, `exclude_session_id`, `provenance_role`, `sort`, `dedup`).\n\
- Project/engineering decisions: call `record_project_note` (keeps Plane 2 decisions/outcomes/retros isolated from Plane 1 personal thought-field, with soft `code_refs` and `supersedes`).\n\
- Codebase search, symbol/call graphs & cross-plane context: call `code_search`, `code_symbol` (`def|refs|callers|callees|blast|summary`), `code_context` (merges local code graph with Plane 2 engineering decisions), and `code_sync` (Plane 3 runs on disposable per-worktree WAL DBs, never touching the thought-field).\n\
- Full untruncated hydration: call `get_nodes` with specific IDs from compact search/timeline hits.\n\
- Credo argument webs & diachronic shifts: call `get_meme_web` and `get_chronology_findings`.";

pub(crate) const NODE_KINDS: &[&str] = &[
    "turn_user",
    "turn_assistant",
    "block",
    "span",
    "tool_run",
    "snapshot",
    "trace_gloss",
    "meme",
    "motif",
];
pub(crate) const ARROW_ROLES: &[&str] = &[
    "causal",
    "structural",
    "compilation",
    "associative",
    "preference",
];
pub(crate) const PROPOSE_ARROW_ROLES: &[&str] =
    &["causal", "compilation", "associative", "preference"];
pub(crate) const PROPOSE_NODE_ARROW_ROLES: &[&str] = &["causal", "compilation", "associative"];
pub(crate) const TOPOLOGY_LENSES: &[&str] = &["default", "spar", "crossover", "lineage"];
pub(crate) const PROVENANCE_ROLES: &[&str] = &[
    "human",
    "bot",
    "unverified",
    "human_accepted_ai",
    "external",
    "proxy_sim",
];
pub(crate) const SEARCH_SORTS: &[&str] = &["relevance", "chronological", "newest"];
pub(crate) const PROJECT_NOTE_KINDS: &[&str] = &[
    "decision",
    "outcome",
    "retro",
    "invariant",
    "session_summary",
    "plan",
];
const ARROW_TYPE_PATTERN: &str = "^(replies_to|forks_from|merges|contains|span_of|member_of|compiles_from|interprets|distills|tagged_with|aliases|supports|contradicts|synthesizes|abstracts|supersedes|prefers|rejects|[a-z][a-z0-9_-]*:[a-z][a-z0-9_-]*)$";
const PROPOSE_ARROW_TYPE_PATTERN: &str = "^(forks_from|merges|compiles_from|interprets|distills|tagged_with|aliases|supports|contradicts|synthesizes|abstracts|supersedes|prefers|rejects|[a-z][a-z0-9_-]*:[a-z][a-z0-9_-]*)$";

pub(crate) const CODE_SYMBOL_VIEWS: &[&str] =
    &["def", "refs", "callers", "callees", "blast", "summary"];
pub(crate) const CODE_REF_KINDS: &[&str] = &["call", "import", "type_ref", "impl", "export"];

fn code_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "code_search",
            "description": "Search symbols, signatures, doc comments, and snippets in the current worktree's Plane 3 disposable SQLite WAL code index (identifier-aware FTS5 BM25 + optional semantic code_vec RRF fusion). Never touches vault.db or the personal thought-field.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["query"],
                "properties": {
                    "query": {"type": "string", "minLength": 1, "maxLength": 1024},
                    "path": {"type": "string", "minLength": 1, "maxLength": 1024},
                    "lang": {"type": "string", "minLength": 1, "maxLength": 32},
                    "kind": {"type": "string", "minLength": 1, "maxLength": 32},
                    "path_prefix": {"type": "string", "minLength": 1, "maxLength": 512},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 15}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "code_symbol",
            "description": "Inspect a code symbol in the Plane 3 per-worktree code index: definitions (`def`), all references (`refs`), callers (`callers`), callees (`callees`), transitive impact & affected test files (`blast`), or compact `summary`.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["symbol"],
                "properties": {
                    "symbol": {"type": "string", "minLength": 1, "maxLength": 512},
                    "view": {"enum": CODE_SYMBOL_VIEWS, "default": "def"},
                    "path": {"type": "string", "minLength": 1, "maxLength": 1024},
                    "path_hint": {"type": "string", "minLength": 1, "maxLength": 512},
                    "ref_kind": {"enum": CODE_REF_KINDS},
                    "depth": {"type": "integer", "minimum": 1, "maximum": 5, "default": 2},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200, "default": 30}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "code_context",
            "description": "Cross-plane symbol context: joins Plane 3 code definition/callers/callees (`code.sock`) with Plane 2 live & superseded project decisions and open tensions referencing that symbol or file (`vault.sock`, fail-closed against vault_only). Zero AST rows enter vault.db.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["symbol"],
                "properties": {
                    "symbol": {"type": "string", "minLength": 1, "maxLength": 512},
                    "path": {"type": "string", "minLength": 1, "maxLength": 1024},
                    "project": {"type": "string", "minLength": 1, "maxLength": 128}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "code_sync",
            "description": "Incrementally refresh (or full-rebuild) the current worktree's Plane 3 disposable SQLite WAL code index under ~/.stet/code/. Triggers throttled automatic pruning of deleted/stale worktrees.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": {"type": "string", "minLength": 1, "maxLength": 1024},
                    "full": {"type": "boolean", "default": false},
                    "project_slug": {"type": "string", "minLength": 1, "maxLength": 128},
                    "embed": {"type": "boolean", "default": false}
                }
            },
            "annotations": {"readOnlyHint": false, "openWorldHint": false}
        }),
    ]
}

pub(crate) fn tools_for_session(opts: &McpRunOptions, session: &McpSessionState) -> Value {
    let mut all = Vec::new();
    if opts.surface.includes_thought() {
        if let Value::Array(items) = tools() {
            all.extend(items);
        }
    }
    if opts.surface.includes_code() {
        all.extend(code_tools());
    }
    if opts.advertise == McpAdvertiseMode::Full {
        return Value::Array(all);
    }

    // Core progressive disclosure: emit deterministic canonical subset + unlocked tools +
    // `request_tools`, preserving stable tool ordering for KV prompt-cache efficiency.
    let mut out = Vec::new();
    for tool in all {
        let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
        let is_core = (opts.surface.includes_thought() && CORE_THOUGHT_TOOLS.contains(&name))
            || (opts.surface.includes_code() && CORE_CODE_TOOLS.contains(&name));
        if is_core || session.unlocked_tools.contains(name) {
            out.push(tool);
        }
    }
    out.push(request_tools_schema());
    Value::Array(out)
}

fn tools() -> Value {
    json!([
        {
            "name": "search_field",
            "description": "3-way hybrid entry (FTS5 BM25 + homogeneous sqlite-vec KNN + active meme tags) fused with RRF over macro/semantic nodes (excludes raw l2_burst snapshots and tool_run logs unless explicitly requested in kinds). Supports optional temporal (`since`/`as_of`), `session_id`, `exclude_session_id`, `provenance_role`, `include_assistant_context` (to include dialogue-context LLM replies alongside default kinds), `sort` (`relevance`|`chronological`|`newest`), `dedup`, and `compact` projection (800-char content cap with model and user-agreement/disagreement stance badges, omitting signatures/raw metadata). Applies the vault_only/prune gates and abstains below min_score.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["query"],
                "properties": {
                    "query": {"type": "string", "minLength": 1, "maxLength": 4096},
                    "slice_id": {"type": "string", "default": "solo"},
                    "include_human_prompts": {"type": "boolean", "default": false},
                    "include_assistant_context": {"type": "boolean", "default": false},
                    "kinds": {"type": "array", "minItems": 1, "maxItems": 9, "uniqueItems": true,
                               "items": {"enum": NODE_KINDS}},
                    "since": {"type": "integer", "minimum": 0},
                    "as_of": {"type": "integer", "minimum": 0},
                    "session_id": {"type": "string", "minLength": 1, "maxLength": 256},
                    "exclude_session_id": {"type": "string", "minLength": 1, "maxLength": 256},
                    "provenance_role": {"enum": PROVENANCE_ROLES},
                    "sort": {"enum": SEARCH_SORTS, "default": "relevance"},
                    "dedup": {"type": "boolean", "default": false},
                    "compact": {"type": "boolean", "default": false},
                    "min_score": {"type": "number", "minimum": 0, "maximum": 1, "default": 0.20},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 10}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "query_timeline",
            "description": "Chronological arc, LLM-exchange & position-shift retrieval in one call: runs 3-way hybrid search (including matching LLM turns when permitted) with self-echo guard and deduplication, expands ±N adjacent readable TurnUser neighbors plus preceding/following TurnAssistant replies, and pairs both canon (`human_stance`) and high-confidence LLM-classified (`tentative_stance`) user agreements, disagreements, and refinements with rationales. Strictly fail-closed against vault_only, off_the_record, shredded, and pruned nodes.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["query"],
                "properties": {
                    "query": {"type": "string", "minLength": 1, "maxLength": 4096},
                    "slice_id": {"type": "string", "default": "solo"},
                    "include_human_prompts": {"type": "boolean", "default": false},
                    "since": {"type": "integer", "minimum": 0},
                    "until": {"type": "integer", "minimum": 0},
                    "kinds": {"type": "array", "minItems": 1, "maxItems": 9, "uniqueItems": true,
                              "items": {"enum": NODE_KINDS}},
                    "provenance_role": {"enum": PROVENANCE_ROLES},
                    "exclude_session_id": {"type": "string", "minLength": 1, "maxLength": 256},
                    "expand_session_neighbors": {"type": "integer", "minimum": 0, "maximum": 3, "default": 1},
                    "dedup": {"type": "boolean", "default": true},
                    "min_score": {"type": "number", "minimum": 0, "maximum": 1, "default": 0.05},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 25}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "get_session_turns",
            "description": "Fetch readable user and LLM turns from one conversation session in chronological order with agreement/disagreement/refinement stance links (`human_stance` / `tentative_stance` in compact mode; `prefers`/`rejects`/`stet:refines`/`replies_to`/`tagged_with` arrows in full mode). Supports `around_node_id`, `window`, `dedup`, `compact`, and `include_assistant`. Strictly excludes vault_only, off_the_record, shredded, and pruned turns.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["session_id"],
                "properties": {
                    "session_id": {"type": "string", "minLength": 1, "maxLength": 256},
                    "around_node_id": {"type": "string", "minLength": 1, "maxLength": 4096},
                    "window": {"type": "integer", "minimum": 1, "maximum": 50, "default": 5},
                    "dedup": {"type": "boolean", "default": false},
                    "compact": {"type": "boolean", "default": false},
                    "include_assistant": {"type": "boolean", "default": true},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 500, "default": 200}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "get_nodes",
            "description": "Hydrate full untruncated content and metadata for up to 50 readable nodes by ID, with optional incident readable arrows. Fail-closed: vault_only, off_the_record, shredded, pruned, and unknown IDs are silently omitted.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["ids"],
                "properties": {
                    "ids": {"type": "array", "minItems": 1, "maxItems": 50, "uniqueItems": true,
                            "items": {"type": "string", "minLength": 1, "maxLength": 4096}},
                    "include_arrows": {"type": "boolean", "default": false}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "walk_arrows",
            "description": "Stance-aware bi-temporal Personalized PageRank over active weighted arrows from content-node seeds, with optional topological lens (`default` | `spar` | `crossover` | `lineage`). Returns nodes with stance polarity, path provenance, arrow witnesses, and unbacked claims (under `spar`). Applies the vault_only/prune gates and abstains below min_score.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["seed_ids"],
                "properties": {
                    "seed_ids": {"type": "array", "minItems": 1, "maxItems": 16, "uniqueItems": true,
                                 "items": {"type": "string", "minLength": 1}},
                    "roles": {"type": "array", "uniqueItems": true, "items": {"enum": ARROW_ROLES}},
                    "types": {"type": "array", "maxItems": 64, "uniqueItems": true,
                              "items": {"type": "string", "maxLength": 128, "pattern": ARROW_TYPE_PATTERN}},
                    "lens": {"enum": TOPOLOGY_LENSES, "default": "default"},
                    "slice_id": {"type": "string", "default": "solo"},
                    "include_human_prompts": {"type": "boolean", "default": false},
                    "as_of": {"type": "integer", "minimum": 0},
                    "min_score": {"type": "number", "minimum": 0, "maximum": 1, "default": 0.01},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 30}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "get_node_subgraph",
            "description": "Reconstruct one visible node's local directional meme-graph from incident arrows and arrow_witnesses, including witness session days.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["content_node_id"],
                "properties": {"content_node_id": {"type": "string", "minLength": 1}}
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "get_topic_brief",
            "description": "Fold a topic neighborhood in one call into a witness-cited epistemic brief: verified human live_canon (automatically walking forward past supersedes chains and excluding unverified imports), active #memes with grounding status (human_traced/human_voiced/coauthored/model_only/unverified), verbatim quote provenance, typed argument relations, open_tensions, chronology_findings, matching human prompt_quotes, canon human_decisions and high-confidence tentative_decisions (pairing LLM proposals with user agreement/disagreement/refinement and rationales), negative_space_signals, pivot_trail, voice_and_posture rules, and a subgraph_watermark-validated distills cache.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["query"],
                "properties": {
                    "query": {"type": "string", "minLength": 1, "maxLength": 4096},
                    "slice_id": {"type": "string", "default": "solo"},
                    "include_human_prompts": {"type": "boolean", "default": false},
                    "peer_slice_id": {"type": "string", "minLength": 1, "maxLength": 256},
                    "lens": {"enum": TOPOLOGY_LENSES, "default": "default"},
                    "as_of": {"type": "integer", "minimum": 0},
                    "max_canon": {"type": "integer", "minimum": 1, "maximum": 20, "default": 5},
                    "model": {"type": "string", "minLength": 1, "maxLength": 128},
                    "exclude_session_id": {"type": "string", "minLength": 1, "maxLength": 256}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "propose_arrow",
            "description": "Create a proposal-only Arrow authored by the local derived bot key (`stet-mcp:<model>`). Always writes status=proposed; forbids `structural` containment and `replies_to` arrows (bot replies belong in `propose_node`); enforces per-model posture and trailing-hour/open-proposal caps; never canonizes, prunes or edits human text.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["source_id", "target_id", "role", "type", "rationale"],
                "properties": {
                    "source_id": {"type": "string", "minLength": 1},
                    "target_id": {"type": "string", "minLength": 1},
                    "role": {"enum": PROPOSE_ARROW_ROLES},
                    "type": {"type": "string", "maxLength": 128, "pattern": PROPOSE_ARROW_TYPE_PATTERN},
                    "rationale": {"type": "string", "minLength": 1, "maxLength": 2048},
                    "model": {"type": "string", "minLength": 1, "maxLength": 128}
                }
            },
            "annotations": {"readOnlyHint": false, "openWorldHint": false}
        },
        {
            "name": "propose_node",
            "description": "Append an immutable bot-signed observation or synthesis node (`stet-mcp:<model>`, author_role=bot) linked strictly via status=proposed arrows to readable targets. Rate-limited by model_posture_policies, excluded from positive human voice taste profiling, and never mutates human prose.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "content", "proposed_arrows"],
                "properties": {
                    "kind": {"enum": ["turn_assistant", "block"]},
                    "content": {"type": "string", "minLength": 1, "maxLength": 16384},
                    "parent_id": {"type": "string", "minLength": 1, "maxLength": 4096},
                    "model": {"type": "string", "minLength": 1, "maxLength": 128},
                    "proposed_arrows": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 8,
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["target_id", "role", "type", "rationale"],
                            "properties": {
                                "target_id": {"type": "string", "minLength": 1, "maxLength": 4096},
                                "role": {"enum": PROPOSE_NODE_ARROW_ROLES},
                                "type": {"type": "string", "maxLength": 128, "pattern": ARROW_TYPE_PATTERN},
                                "rationale": {"type": "string", "minLength": 1, "maxLength": 1024}
                            }
                        }
                    }
                }
            },
            "annotations": {"readOnlyHint": false, "openWorldHint": false}
        },
        {
            "name": "replay_node_lineage",
            "description": "Replay one visible document block's semantic lineage (v8 burst snapshots, trace_gloss classifications, and write anchors). Returns current_anchor.value for use as propose_margin_card.anchor_tx_id. A vault_only, pruned or unknown document is not_found.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["doc_id", "block_id"],
                "properties": {
                    "doc_id": {"type": "string", "minLength": 1, "maxLength": 4096},
                    "block_id": {"type": "string", "minLength": 1, "maxLength": 4096}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "get_recent_friction_events",
            "description": "Newest stored v8 writing-friction bursts and trace_gloss classifications for one visible document. A vault_only, pruned or unknown document is not_found.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["doc_id"],
                "properties": {
                    "doc_id": {"type": "string", "minLength": 1, "maxLength": 4096},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 20}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "get_taste_profile",
            "description": "The latest deterministic Author Taste Profile snapshot(s), active pinned taste_rules, and evidence counts. Document-scoped rows and post-linked evidence are cited only when their document is visible.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {}
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "get_cognitive_profile",
            "description": "Deterministic 5-axis witness-cited cognitive profile (divergence_vs_convergence, epistemic_friction, editorial_instinct, ai_posture / ai_posture_by_model, temporal_plasticity). scope=self is the vault owner (omit pubkey); scope=peer requires a 64-hex actor pubkey. vault_only rows are never counted or cited.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["scope"],
                "properties": {
                    "scope": {"enum": ["self", "peer"]},
                    "pubkey": {"type": "string", "pattern": "^[0-9a-f]{64}$"},
                    "model": {"type": "string", "minLength": 1, "maxLength": 128}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "compute_superposition",
            "description": "Overlay two slice views of the visible graph (`solo` or an imported verified peer slice from `peer_slice_records`), returning constructive consensus memes, destructive fault_lines, A - B differentials, and witness-cited coherence.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["slice_a"],
                "properties": {
                    "slice_a": {"type": "string", "minLength": 1},
                    "slice_b": {"type": "string", "minLength": 1},
                    "seed_meme": {"type": "string", "minLength": 1, "maxLength": 4096},
                    "time_window": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "since": {"type": "integer", "minimum": 0},
                            "until": {"type": "integer", "minimum": 0}
                        }
                    }
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "propose_margin_card",
            "description": "Create a proposal-only margin card authored by the local derived bot key. Never alters node text or live projections; a human decides later. node_id is the document, target_block_id its live projection block, anchor_tx_id must equal replay_node_lineage.current_anchor.value (a stale anchor is stale_anchor). A vault_only, pruned or unknown document or block is not_found.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["node_id", "target_block_id", "anchor_tx_id", "action", "rationale", "body"],
                "properties": {
                    "node_id": {"type": "string", "minLength": 1, "maxLength": 4096},
                    "target_block_id": {"type": "string", "minLength": 1, "maxLength": 4096},
                    "anchor_tx_id": {"type": "integer", "minimum": 1},
                    "action": {"enum": ["COMMENT", "INLINE_EDIT"]},
                    "rationale": {"type": "string", "minLength": 1, "maxLength": 2048},
                    "body": {"type": "string", "minLength": 1, "maxLength": 16384},
                    "model": {"type": "string", "minLength": 1, "maxLength": 128}
                }
            },
            "annotations": {"readOnlyHint": false, "openWorldHint": false}
        },
        {
            "name": "get_meme_web",
            "description": "Query the Layer 2 pure-#meme argument & Credo web across readable essays (including Mermaid Credo DAGs): returns standalone #memes with verified verbatim quotes, quote-level speaker/model provenance, grounding status (human_traced|human_voiced|coauthored|model_only|external_only|unverified), directed argument/entailment edges (stet:entails, stet:premise_of, stet:objection_to, contradicts, supersedes, etc.), chronology_findings, and optional matching human prompt_quotes. Fail-closed against vault_only.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "essay_filters": {"type": "array", "maxItems": 32, "items": {"type": "string", "minLength": 1, "maxLength": 256}},
                    "grounding": {"enum": ["human_traced", "human_voiced", "coauthored", "model_only", "external_only", "unverified"]},
                    "query": {"type": "string", "minLength": 1, "maxLength": 1024},
                    "include_prompt_quotes": {"type": "boolean"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200, "default": 50}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "get_chronology_findings",
            "description": "List diachronic contradictions, explicit mind-changes (supersedes), and scope refinements across readable essays with speaker/model provenance pairs (e.g. human vs unverified, human vs bot). Fail-closed against vault_only.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "essay": {"type": "string", "minLength": 1, "maxLength": 256},
                    "kind": {"enum": ["contradiction", "supersession", "refinement"]},
                    "provenance_pair": {"type": "string", "minLength": 1, "maxLength": 128},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200, "default": 50}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "get_subconscious_inbox",
            "description": "Read unread/surfaced salient findings raised by Stet's Markov crawlers (built-in kinds: logic_issue, unexplored_relation, graph_anomaly, forgotten_thread, chinese_gloss, or custom `[a-z][a-z0-9_-]{0,63}` kinds — including stacked peer-memome crossover introductions), ranked by habituation-adjusted salience. Fail-closed against vault_only.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "species": {"type": "string", "minLength": 1, "maxLength": 64},
                    "finding_kind": {"type": "string", "minLength": 1, "maxLength": 64, "pattern": "^[a-z][a-z0-9_-]{0,63}$"},
                    "anchor_id": {"type": "string", "minLength": 1, "maxLength": 4096},
                    "include_resolved": {"type": "boolean", "default": false},
                    "min_salience": {"type": "number", "minimum": 0, "maximum": 1},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200, "default": 30}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "get_memome_strands",
            "description": "Decompose `solo` or an imported verified peer slice into its empirical memosomes (connected components of #meme and motif nodes) and per-memosome Hasse-diagram DAG transitive reductions.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "slice_id": {"type": "string", "minLength": 1, "maxLength": 256, "default": "solo"},
                    "include_singletons": {"type": "boolean", "default": false},
                    "limit_strands": {"type": "integer", "minimum": 1, "maximum": 500, "default": 50}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "list_memome_flags",
            "description": "List active epigenetic binding flags (accessibility, affinity, insulator, poised, refractory) controlling crawler binding across readable non-vault_only memome targets.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "target_id": {"type": "string", "minLength": 1, "maxLength": 4096},
                    "species": {"type": "string", "minLength": 1, "maxLength": 64},
                    "mark_kind": {"enum": ["accessibility", "affinity", "insulator", "poised", "refractory"]},
                    "include_expired": {"type": "boolean", "default": false},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 500, "default": 100}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "audit_epistemic_topology",
            "description": "Strictly read-only discrete Weiqi-Gauge epistemic integrity & topology audit over Plane 1 (`solo`), Plane 2 (`project:<slug>`), or `all`: computes Signed Z2 Harary Sheaf Laplacian flatness (`max_lambda0` before/after), localizes 2..6-hop frustrated contradiction cycles, identifies the Sybil-proof Menger Two-Eyed anchored core, emits Protected-Vortex scope-splits on core paradoxes without excising canon, flags provenance-weighted non-core suspect edges and Ko-threat disambiguation suggestions, and captures zero-liberty zombie beliefs behind retired `supersedes` boundary walls with `aji` traces. Fail-closed against `vault_only` and zero writes.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "slice_id": {"type": "string", "default": "solo"},
                    "as_of": {"type": "integer", "minimum": 0},
                    "include_proposed": {"type": "boolean", "default": true},
                    "include_rebuttals": {"type": "boolean", "default": true},
                    "max_cycle_len": {"type": "integer", "minimum": 2, "maximum": 6, "default": 6},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200, "default": 50}
                }
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        },
        {
            "name": "record_project_note",
            "description": "Record a Plane 2 project/engineering note (decision, outcome, retro, invariant, session_summary, or plan) scoped to `project:<slug>`. Signed by a derived bot actor (`stet-project:<model>`), strictly isolated from Plane 1 personal thought-field (`solo`) and Author Taste, and supporting soft `code_refs` plus `supersedes`/`contradicts`/`supports` arrows.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["project", "note_kind", "content"],
                "properties": {
                    "project": {"type": "string", "minLength": 1, "maxLength": 128},
                    "note_kind": {"enum": PROJECT_NOTE_KINDS},
                    "title": {"type": "string", "minLength": 1, "maxLength": 256},
                    "content": {"type": "string", "minLength": 1, "maxLength": 32768},
                    "code_refs": {
                        "type": "array",
                        "maxItems": 32,
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["file_path"],
                            "properties": {
                                "file_path": {"type": "string", "minLength": 1, "maxLength": 512},
                                "symbol_name": {"type": "string", "minLength": 1, "maxLength": 256},
                                "commit_sha": {"type": "string", "minLength": 7, "maxLength": 64}
                            }
                        }
                    },
                    "supersedes": {"type": "array", "maxItems": 16, "items": {"type": "string", "minLength": 1, "maxLength": 4096}},
                    "contradicts": {"type": "array", "maxItems": 16, "items": {"type": "string", "minLength": 1, "maxLength": 4096}},
                    "supports": {"type": "array", "maxItems": 16, "items": {"type": "string", "minLength": 1, "maxLength": 4096}},
                    "tags": {"type": "array", "maxItems": 16, "items": {"type": "string", "minLength": 1, "maxLength": 64}},
                    "source_ref": {"type": "string", "minLength": 1, "maxLength": 256},
                    "model": {"type": "string", "minLength": 1, "maxLength": 128}
                }
            },
            "annotations": {"readOnlyHint": false, "openWorldHint": false}
        },
        {
            "name": "set_memome_flag",
            "description": "Plant a soft crawler-sourced epigenetic binding hint (promote/inhibit) on a readable non-vault_only memome target. Never overwrites human flags and never overrides human epistasis.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["target_id", "polarity"],
                "properties": {
                    "target_id": {"type": "string", "minLength": 1, "maxLength": 4096},
                    "species": {"type": "string", "minLength": 1, "maxLength": 64, "default": "*"},
                    "mark_kind": {"enum": ["accessibility", "affinity", "insulator", "poised", "refractory"], "default": "affinity"},
                    "polarity": {"enum": ["promote", "inhibit"]},
                    "strength": {"type": "number", "exclusiveMinimum": 0, "maximum": 4, "default": 1},
                    "reason": {"type": "string", "maxLength": 512},
                    "half_life_ms": {"type": "integer", "minimum": 1},
                    "ttl_ms": {"type": "integer", "minimum": 1}
                }
            },
            "annotations": {"readOnlyHint": false, "openWorldHint": false}
        }
    ])
}
