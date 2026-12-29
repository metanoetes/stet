//! `stet-mcp` — the fail-closed stdio MCP gatekeeper for Stet's v8 vault.
//!
//! This library is deliberately thin: it never links or opens SQLCipher, never reads a vault key,
//! never talks to the network, and exposes no human-decision operations. Both the standalone
//! `stet-mcp` binary and `stet mcp` invoke [`run_mcp_stdio`].

#![recursion_limit = "256"]

use std::collections::BTreeSet;
use std::env;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{IpAddr, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Tool surface advertised by `stet-mcp`.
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

    fn includes_thought(self) -> bool {
        matches!(self, Self::Thought | Self::All)
    }

    fn includes_code(self) -> bool {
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
}

/// Per-session state tracking progressively unlocked tools in `McpAdvertiseMode::Core`.
#[derive(Clone, Debug, Default)]
struct McpSessionState {
    unlocked_tools: BTreeSet<String>,
}

const CORE_THOUGHT_TOOLS: &[&str] = &[
    "search_field",
    "query_timeline",
    "get_nodes",
    "get_topic_brief",
    "propose_node",
    "record_project_note",
];
const CORE_CODE_TOOLS: &[&str] = &["code_search", "code_context"];
const TOOLSET_NAMES: &[&str] = &["writing", "memome", "graph", "code", "peer", "all"];

fn toolset_members(name: &str, surface: McpSurface) -> Option<Vec<&'static str>> {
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

const SERVER_NAME: &str = "stet-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST_PROTOCOL: &str = "2025-11-25";
const SUPPORTED_PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const SERVER_INSTRUCTIONS: &str = "\
Stet is a local, bi-temporal ontological memory vault with isolated project-memory and code-intelligence planes. Prefer 1-2 targeted calls over broad sweeps:\n\
- Topic synthesis & active canon: call `get_topic_brief` (pass `exclude_session_id` to skip the active session; use `slice_id: \"project:<slug>\"` for repo engineering memory or `\"solo\"` for personal thought-field; `lens: \"spar\"` for tensions, `\"lineage\"` for supersessions, `\"crossover\"` for cross-domain bridges).\n\
- Position shifts & chronological arcs: call `query_timeline` (deduplicated chronological matches plus adjacent ±N session neighbors in one call).\n\
- Adjacent turns inside a known session: call `get_session_turns` (supports `around_node_id`, `window`, `dedup`, `compact`, `include_assistant`).\n\
- Targeted lookups: call `search_field` with `compact: true` (plus optional `slice_id`, `since`, `session_id`, `exclude_session_id`, `provenance_role`, `sort`, `dedup`).\n\
- Project/engineering decisions: call `record_project_note` (keeps Plane 2 decisions/outcomes/retros isolated from Plane 1 personal thought-field, with soft `code_refs` and `supersedes`).\n\
- Codebase search, symbol/call graphs & cross-plane context: call `code_search`, `code_symbol` (`def|refs|callers|callees|blast|summary`), `code_context` (merges local code graph with Plane 2 engineering decisions), and `code_sync` (Plane 3 runs on disposable per-worktree WAL DBs, never touching the thought-field).\n\
- Full untruncated hydration: call `get_nodes` with specific IDs from compact search/timeline hits.\n\
- Credo argument webs & diachronic shifts: call `get_meme_web` and `get_chronology_findings`.";

const NODE_KINDS: &[&str] = &[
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
const ARROW_ROLES: &[&str] = &[
    "causal",
    "structural",
    "compilation",
    "associative",
    "preference",
];
const PROPOSE_ARROW_ROLES: &[&str] = &["causal", "compilation", "associative", "preference"];
const PROPOSE_NODE_ARROW_ROLES: &[&str] = &["causal", "compilation", "associative"];
const TOPOLOGY_LENSES: &[&str] = &["default", "spar", "crossover", "lineage"];
const PROVENANCE_ROLES: &[&str] = &[
    "human",
    "bot",
    "unverified",
    "human_accepted_ai",
    "external",
    "proxy_sim",
];
const SEARCH_SORTS: &[&str] = &["relevance", "chronological", "newest"];
const PROJECT_NOTE_KINDS: &[&str] = &[
    "decision",
    "outcome",
    "retro",
    "invariant",
    "session_summary",
    "plan",
];
const ARROW_TYPE_PATTERN: &str = "^(replies_to|forks_from|merges|contains|span_of|member_of|compiles_from|interprets|distills|tagged_with|aliases|supports|contradicts|synthesizes|abstracts|supersedes|prefers|rejects|[a-z][a-z0-9_-]*:[a-z][a-z0-9_-]*)$";
const PROPOSE_ARROW_TYPE_PATTERN: &str = "^(forks_from|merges|compiles_from|interprets|distills|tagged_with|aliases|supports|contradicts|synthesizes|abstracts|supersedes|prefers|rejects|[a-z][a-z0-9_-]*:[a-z][a-z0-9_-]*)$";

const CODE_SYMBOL_VIEWS: &[&str] = &["def", "refs", "callers", "callees", "blast", "summary"];
const CODE_REF_KINDS: &[&str] = &["call", "import", "type_ref", "impl", "export"];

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

fn tools_for_session(opts: &McpRunOptions, session: &McpSessionState) -> Value {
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
            "description": "3-way hybrid entry (FTS5 BM25 + homogeneous sqlite-vec KNN + active meme tags) fused with RRF over macro/semantic nodes (excludes raw l2_burst snapshots and tool_run logs unless explicitly requested in kinds). Supports optional temporal (`since`/`as_of`), `session_id`, `exclude_session_id`, and `provenance_role` filters, `sort` (`relevance`|`chronological`|`newest`), `dedup`, and `compact` projection (800-char content cap, omitting signatures/raw metadata). Applies the vault_only/prune gates and abstains below min_score.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["query"],
                "properties": {
                    "query": {"type": "string", "minLength": 1, "maxLength": 4096},
                    "slice_id": {"type": "string", "default": "solo"},
                    "include_human_prompts": {"type": "boolean", "default": false},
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
            "description": "Chronological arc & position-shift retrieval in one call: runs 3-way hybrid search (BM25 + vector KNN + meme tags) with self-echo guard and deduplication, optionally expands ±N adjacent readable TurnUser neighbors from matched sessions (catching short follow-ups), and returns compact chronological records. Strictly fail-closed against vault_only, off_the_record, shredded, and pruned nodes.",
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
            "description": "Fetch readable turns from one conversation session in chronological order, optionally windowed around a node_id (`around_node_id`/`window`), deduplicated (`dedup`), projected compactly (`compact`), or filtered to user turns only (`include_assistant: false`). Strictly excludes vault_only, off_the_record, shredded, and pruned turns.",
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
            "description": "Fold a topic neighborhood in one call into a witness-cited epistemic brief: verified human live_canon (automatically walking forward past supersedes chains and excluding unverified imports), active #memes with grounding status (human_traced/human_voiced/coauthored/model_only/unverified), verbatim quote provenance, typed argument relations, open_tensions, chronology_findings, matching human prompt_quotes, negative_space_signals, pivot_trail, voice_and_posture rules, and a subgraph_watermark-validated distills cache.",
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

fn protocol_version(requested: Option<&str>) -> String {
    requested
        .filter(|version| SUPPORTED_PROTOCOLS.contains(version))
        .unwrap_or(LATEST_PROTOCOL)
        .to_owned()
}

fn rpc_error(id: &Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message.into()}
    })
}

fn error_recovery_hint(code: &str, message: &str) -> Option<(&'static str, &'static str)> {
    match code {
        "slice_unavailable" => Some((
            "Use slice_id \"solo\", \"all\", or \"project:<slug>\" (lowercase [a-z0-9._-]).",
            "get_topic_brief",
        )),
        "stale_anchor" => Some((
            "The target document or block changed since your last read. Refresh current state and retry with the latest head_hash/content.",
            "get_node_subgraph",
        )),
        "over_budget" => Some((
            "Rate or open-proposal cap reached. Review existing proposals or wait before proposing again.",
            "get_subconscious_inbox",
        )),
        "peer_unavailable" => Some((
            "The requested peer_slice_id is not imported in this vault. Omit peer_slice_id or import a verified .stet.jsonl peer slice first.",
            "get_topic_brief",
        )),
        "not_found" => Some((
            "Target not found or hidden by fail-closed vault_only/pruned visibility. Verify readable IDs via search_field or query_timeline.",
            "search_field",
        )),
        "daemon_timeout" => Some((
            "The daemon request exceeded the socket read timeout. Retry with a narrower query, compact: true, or smaller limit (or increase STET_MCP_TIMEOUT_SECS).",
            "search_field",
        )),
        "vault_unavailable" => Some((
            "Ensure stet-vaultd is running or vault.db / vault.key paths are accessible.",
            "search_field",
        )),
        "authorship_forbidden" => Some((
            "Strict authorship boundary: bots may only propose arrows, nodes, or margin cards and never mutate human prose or canon directly.",
            "propose_node",
        )),
        "unknown_tool" if message.contains("code_") => Some((
            "Code intelligence tools require Plane 3 `--surface code` or `--surface all`.",
            "search_field",
        )),
        _ => None,
    }
}

fn tool_error(id: &Value, message: impl Into<String>, code: &str) -> Value {
    let message = message.into();
    let mut payload = json!({"code": code, "message": message});
    if let Some((hint, suggested_tool)) = error_recovery_hint(code, &message) {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("hint".into(), json!(hint));
            obj.insert("suggested_tool".into(), json!(suggested_tool));
        }
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "isError": true,
            "content": [{"type": "text", "text": payload.to_string()}]
        }
    })
}

fn ok_result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn tool_success(id: &Value, value: &Value) -> Value {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "null".into());
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "isError": false,
            "content": [{"type": "text", "text": text}],
            "structuredContent": value
        }
    })
}

fn invalid_params(id: &Value, message: impl Into<String>) -> Value {
    rpc_error(id, -32602, message)
}

fn is_string_list(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_string))
}

fn validate_string(value: &Value, name: &str, max_len: usize) -> Result<(), String> {
    match value.as_str() {
        Some(text) if !text.trim().is_empty() && text.chars().count() <= max_len => Ok(()),
        Some(_) => Err(format!(
            "{name} must be a non-empty string of at most {max_len} characters"
        )),
        None => Err(format!("{name} must be a string")),
    }
}

fn parse_non_neg_i64(value: &Value, name: &str) -> Result<i64, String> {
    match value.as_i64() {
        Some(v) if v >= 0 => Ok(v),
        _ => Err(format!("{name} must be a non-negative integer")),
    }
}

fn validate_slice_id_arg(value: &Value) -> Validation {
    let s = value
        .as_str()
        .ok_or_else(|| invalid("slice_id must be a string"))?;
    let trimmed = s.trim();
    if trimmed == "solo" || trimmed == "all" {
        return Ok(());
    }
    if let Some(slug) = trimmed.strip_prefix("project:") {
        let bytes = slug.as_bytes();
        if !bytes.is_empty()
            && bytes.len() <= 128
            && bytes[0].is_ascii_alphanumeric()
            && !slug.contains("..")
            && bytes.iter().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
            })
        {
            return Ok(());
        }
        return Err(invalid(
            "project slice slug must be 1..=128 lowercase ASCII chars [a-z0-9._-]",
        ));
    }
    Err((
        "slice_unavailable",
        "slice_id must be \"solo\", \"all\", or \"project:<slug>\"".into(),
    ))
}

fn validate_search(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "query",
            "slice_id",
            "include_human_prompts",
            "kinds",
            "since",
            "as_of",
            "session_id",
            "exclude_session_id",
            "provenance_role",
            "sort",
            "dedup",
            "compact",
            "min_score",
            "limit",
        ],
    )?;
    validate_string(
        object
            .get("query")
            .ok_or_else(|| invalid("query is required"))?,
        "query",
        4096,
    )
    .map_err(invalid)?;
    if let Some(slice) = object.get("slice_id") {
        validate_slice_id_arg(slice)?;
    }
    if let Some(flag) = object.get("include_human_prompts") {
        if !flag.is_boolean() {
            return Err(invalid("include_human_prompts must be a boolean"));
        }
    }
    if let Some(kinds) = object.get("kinds") {
        let items = kinds
            .as_array()
            .ok_or_else(|| invalid("kinds must be an array"))?;
        if items.is_empty()
            || items.len() > 9
            || items
                .iter()
                .any(|v| v.as_str().is_none_or(|s| !NODE_KINDS.contains(&s)))
        {
            return Err(invalid("kinds contains an unknown node kind"));
        }
    }
    let since_val = match object.get("since") {
        Some(v) => Some(parse_non_neg_i64(v, "since").map_err(invalid)?),
        None => None,
    };
    let as_of_val = match object.get("as_of") {
        Some(v) => Some(parse_non_neg_i64(v, "as_of").map_err(invalid)?),
        None => None,
    };
    if let (Some(since), Some(as_of)) = (since_val, as_of_val) {
        if since > as_of {
            return Err(invalid("since must be <= as_of"));
        }
    }
    if let Some(sid) = object.get("session_id") {
        validate_string(sid, "session_id", 256).map_err(invalid)?;
    }
    if let Some(ex) = object.get("exclude_session_id") {
        validate_string(ex, "exclude_session_id", 256).map_err(invalid)?;
    }
    if let Some(prov) = object.get("provenance_role") {
        let s = prov
            .as_str()
            .ok_or_else(|| invalid("provenance_role must be a string"))?;
        if !PROVENANCE_ROLES.contains(&s) {
            return Err(invalid(format!("unknown provenance_role `{s}`")));
        }
    }
    if let Some(sort) = object.get("sort") {
        let s = sort
            .as_str()
            .ok_or_else(|| invalid("sort must be a string"))?;
        if !SEARCH_SORTS.contains(&s) {
            return Err(invalid(
                "sort must be one of relevance, chronological, newest",
            ));
        }
    }
    if let Some(dedup) = object.get("dedup") {
        if !dedup.is_boolean() {
            return Err(invalid("dedup must be a boolean"));
        }
    }
    if let Some(compact) = object.get("compact") {
        if !compact.is_boolean() {
            return Err(invalid("compact must be a boolean"));
        }
    }
    if let Some(min_score) = object.get("min_score") {
        let Some(value) = min_score.as_f64() else {
            return Err(invalid("min_score must be a number"));
        };
        if !(value.is_finite() && (0.0..=1.0).contains(&value)) {
            return Err(invalid("min_score must be in [0, 1]"));
        }
    }
    if let Some(limit) = object.get("limit") {
        let Some(value) = limit.as_u64() else {
            return Err(invalid("limit must be an integer"));
        };
        if !(1..=100).contains(&value) {
            return Err(invalid("limit must be in 1..=100"));
        }
    }
    Ok(())
}

fn validate_query_timeline(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "query",
            "slice_id",
            "include_human_prompts",
            "since",
            "until",
            "kinds",
            "provenance_role",
            "exclude_session_id",
            "expand_session_neighbors",
            "dedup",
            "min_score",
            "limit",
        ],
    )?;
    validate_string(
        object
            .get("query")
            .ok_or_else(|| invalid("query is required"))?,
        "query",
        4096,
    )
    .map_err(invalid)?;
    if let Some(slice) = object.get("slice_id") {
        validate_slice_id_arg(slice)?;
    }
    if let Some(flag) = object.get("include_human_prompts") {
        if !flag.is_boolean() {
            return Err(invalid("include_human_prompts must be a boolean"));
        }
    }
    let since_val = match object.get("since") {
        Some(v) => Some(parse_non_neg_i64(v, "since").map_err(invalid)?),
        None => None,
    };
    let until_val = match object.get("until") {
        Some(v) => Some(parse_non_neg_i64(v, "until").map_err(invalid)?),
        None => None,
    };
    if let (Some(since), Some(until)) = (since_val, until_val) {
        if since > until {
            return Err(invalid("since must be <= until"));
        }
    }
    if let Some(kinds) = object.get("kinds") {
        let items = kinds
            .as_array()
            .ok_or_else(|| invalid("kinds must be an array"))?;
        if items.is_empty()
            || items.len() > 9
            || items
                .iter()
                .any(|v| v.as_str().is_none_or(|s| !NODE_KINDS.contains(&s)))
        {
            return Err(invalid("kinds contains an unknown node kind"));
        }
    }
    if let Some(prov) = object.get("provenance_role") {
        let s = prov
            .as_str()
            .ok_or_else(|| invalid("provenance_role must be a string"))?;
        if !PROVENANCE_ROLES.contains(&s) {
            return Err(invalid(format!("unknown provenance_role `{s}`")));
        }
    }
    if let Some(ex) = object.get("exclude_session_id") {
        validate_string(ex, "exclude_session_id", 256).map_err(invalid)?;
    }
    if let Some(expand) = object.get("expand_session_neighbors") {
        match expand.as_u64() {
            Some(v) if v <= 3 => {}
            _ => {
                return Err(invalid(
                    "expand_session_neighbors must be an integer in 0..=3",
                ));
            }
        }
    }
    if let Some(dedup) = object.get("dedup") {
        if !dedup.is_boolean() {
            return Err(invalid("dedup must be a boolean"));
        }
    }
    if let Some(min_score) = object.get("min_score") {
        match min_score.as_f64() {
            Some(v) if v.is_finite() && (0.0..=1.0).contains(&v) => {}
            _ => return Err(invalid("min_score must be in [0, 1]")),
        }
    }
    if let Some(limit) = object.get("limit") {
        match limit.as_u64() {
            Some(v) if (1..=50).contains(&v) => {}
            _ => return Err(invalid("limit must be an integer in 1..=50")),
        }
    }
    Ok(())
}

fn validate_session_turns(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "session_id",
            "around_node_id",
            "window",
            "dedup",
            "compact",
            "include_assistant",
            "limit",
        ],
    )?;
    validate_string(
        object
            .get("session_id")
            .ok_or_else(|| invalid("session_id is required"))?,
        "session_id",
        256,
    )
    .map_err(invalid)?;
    if let Some(around) = object.get("around_node_id") {
        validate_string(around, "around_node_id", 4096).map_err(invalid)?;
    }
    if let Some(window) = object.get("window") {
        match window.as_u64() {
            Some(v) if (1..=50).contains(&v) => {}
            _ => return Err(invalid("window must be an integer in 1..=50")),
        }
    }
    for flag in ["dedup", "compact", "include_assistant"] {
        if let Some(val) = object.get(flag) {
            if !val.is_boolean() {
                return Err(invalid(format!("{flag} must be a boolean")));
            }
        }
    }
    if let Some(limit) = object.get("limit") {
        match limit.as_u64() {
            Some(v) if (1..=500).contains(&v) => {}
            _ => return Err(invalid("limit must be an integer in 1..=500")),
        }
    }
    Ok(())
}

fn validate_get_nodes(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["ids", "include_arrows"])?;
    let ids = object
        .get("ids")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("ids is required and must be an array of strings"))?;
    if ids.is_empty() || ids.len() > 50 {
        return Err(invalid("ids must contain between 1 and 50 entries"));
    }
    for item in ids {
        validate_string(item, "ids[]", 4096).map_err(invalid)?;
    }
    if let Some(flag) = object.get("include_arrows") {
        if !flag.is_boolean() {
            return Err(invalid("include_arrows must be a boolean"));
        }
    }
    Ok(())
}

fn validate_walk(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "seed_ids",
            "roles",
            "types",
            "lens",
            "slice_id",
            "include_human_prompts",
            "as_of",
            "min_score",
            "limit",
        ],
    )?;
    let seeds = object
        .get("seed_ids")
        .ok_or_else(|| invalid("seed_ids is required"))?;
    if !is_string_list(seeds) {
        return Err(invalid("seed_ids must be an array of strings"));
    }
    let items = seeds.as_array().unwrap();
    if items.is_empty() || items.len() > 16 {
        return Err(invalid("seed_ids must contain between 1 and 16 ids"));
    }
    if items
        .iter()
        .any(|v| v.as_str().map(str::trim).unwrap_or("").is_empty())
    {
        return Err(invalid("seed_ids entries must be non-empty"));
    }
    if let Some(roles) = object.get("roles") {
        let items = roles
            .as_array()
            .ok_or_else(|| invalid("roles must be an array"))?;
        if items.iter().any(|v| {
            v.as_str()
                .map(|s| !ARROW_ROLES.contains(&s))
                .unwrap_or(true)
        }) {
            return Err(invalid("roles contains an unknown role"));
        }
    }
    if let Some(types) = object.get("types") {
        if !is_string_list(types) {
            return Err(invalid("types must be an array of strings"));
        }
        if types.as_array().unwrap().len() > 64 {
            return Err(invalid("types may contain at most 64 entries"));
        }
    }
    if let Some(lens) = object.get("lens") {
        let s = lens
            .as_str()
            .ok_or_else(|| invalid("lens must be a string"))?;
        if !TOPOLOGY_LENSES.contains(&s) {
            return Err(invalid(
                "lens must be one of default, spar, crossover, lineage",
            ));
        }
    }
    if let Some(slice) = object.get("slice_id") {
        validate_slice_id_arg(slice)?;
    }
    if let Some(flag) = object.get("include_human_prompts") {
        if !flag.is_boolean() {
            return Err(invalid("include_human_prompts must be a boolean"));
        }
    }
    if let Some(as_of) = object.get("as_of") {
        if as_of.as_u64().is_none() {
            return Err(invalid("as_of must be a non-negative integer"));
        }
    }
    if let Some(min_score) = object.get("min_score") {
        let Some(value) = min_score.as_f64() else {
            return Err(invalid("min_score must be a number"));
        };
        if !(0.0..=1.0).contains(&value) {
            return Err(invalid("min_score must be in [0, 1]"));
        }
    }
    if let Some(limit) = object.get("limit") {
        let Some(value) = limit.as_u64() else {
            return Err(invalid("limit must be an integer"));
        };
        if !(1..=100).contains(&value) {
            return Err(invalid("limit must be in 1..=100"));
        }
    }
    Ok(())
}

fn validate_subgraph(args: &Value) -> Result<(), String> {
    let object = args.as_object().ok_or("arguments must be an object")?;
    for key in object.keys() {
        if key != "content_node_id" {
            return Err(format!("unknown argument: {key}"));
        }
    }
    validate_string(
        object
            .get("content_node_id")
            .ok_or("content_node_id is required")?,
        "content_node_id",
        4096,
    )
}

fn validate_model_arg(value: &Value) -> Result<(), String> {
    validate_string(value, "model", 128)?;
    if let Some(s) = value.as_str() {
        if s.trim()
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err("model must not contain whitespace or control characters".into());
        }
    }
    Ok(())
}

fn validate_propose_arrow(args: &Value) -> Result<(), String> {
    let object = args.as_object().ok_or("arguments must be an object")?;
    for key in object.keys() {
        if ![
            "source_id",
            "target_id",
            "role",
            "type",
            "rationale",
            "model",
        ]
        .contains(&key.as_str())
        {
            return Err(format!("unknown argument: {key}"));
        }
    }
    for (key, max) in [
        ("source_id", 4096),
        ("target_id", 4096),
        ("rationale", 2048),
    ] {
        validate_string(
            object.get(key).ok_or(format!("{key} is required"))?,
            key,
            max,
        )?;
    }
    let role = object
        .get("role")
        .and_then(Value::as_str)
        .ok_or("role is required")?;
    if role == "structural" {
        return Err(
            "propose_arrow forbids role `structural`; structural containment belongs to human canon writes"
                .into(),
        );
    }
    if !PROPOSE_ARROW_ROLES.contains(&role) {
        return Err("role contains an unknown role".into());
    }
    validate_string(object.get("type").ok_or("type is required")?, "type", 128)?;
    if object.get("type").and_then(Value::as_str).map(str::trim) == Some("replies_to") {
        return Err(
            "propose_arrow forbids arrow type `replies_to`; bot replies belong in `propose_node`"
                .into(),
        );
    }
    if let Some(model) = object.get("model") {
        validate_model_arg(model)?;
    }
    Ok(())
}

// ---- §10.2 tools: validators return `(code, message)` so a slice refusal keeps its own code ----

type Validation = Result<(), (&'static str, String)>;

fn invalid(message: impl Into<String>) -> (&'static str, String) {
    ("invalid_params", message.into())
}

fn only_keys(
    object: &serde_json::Map<String, Value>,
    allowed: &[&str],
) -> Result<(), (&'static str, String)> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(invalid(format!("unknown argument: {key}")));
        }
    }
    Ok(())
}

fn require_id(
    object: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<(), (&'static str, String)> {
    validate_string(
        object
            .get(key)
            .ok_or(invalid(format!("{key} is required")))?,
        key,
        4096,
    )
    .map_err(invalid)
}

fn validate_lineage(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["doc_id", "block_id"])?;
    require_id(object, "doc_id")?;
    require_id(object, "block_id")?;
    Ok(())
}

fn validate_friction(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["doc_id", "limit"])?;
    require_id(object, "doc_id")?;
    if let Some(limit) = object.get("limit") {
        match limit.as_u64() {
            Some(value) if (1..=100).contains(&value) => {}
            Some(_) => return Err(invalid("limit must be in 1..=100")),
            None => return Err(invalid("limit must be an integer in 1..=100")),
        }
    }
    Ok(())
}

fn validate_taste(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &[])?;
    Ok(())
}

fn validate_cognitive(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["scope", "pubkey", "model"])?;
    if let Some(model) = object.get("model") {
        validate_model_arg(model).map_err(invalid)?;
    }
    let scope = object
        .get("scope")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("scope is required and must be \"self\" or \"peer\""))?;
    if scope != "self" && scope != "peer" {
        return Err(invalid("scope must be \"self\" or \"peer\""));
    }
    match (scope, object.get("pubkey")) {
        ("peer", None) => return Err(invalid("scope \"peer\" requires pubkey")),
        ("peer", Some(pubkey)) => {
            let pubkey = pubkey
                .as_str()
                .ok_or_else(|| invalid("pubkey must be a string of 64 lowercase hex characters"))?;
            if pubkey.len() != 64
                || !pubkey
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Err(invalid("pubkey must be 64 lowercase hex characters"));
            }
        }
        ("self", Some(_)) => return Err(invalid("scope \"self\" must omit pubkey")),
        ("self", None) => {}
        _ => {}
    }
    Ok(())
}

fn validate_propose_node(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &["kind", "content", "parent_id", "model", "proposed_arrows"],
    )?;
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("kind is required and must be \"turn_assistant\" or \"block\""))?;
    if kind != "turn_assistant" && kind != "block" {
        return Err(invalid("kind must be \"turn_assistant\" or \"block\""));
    }
    validate_string(
        object
            .get("content")
            .ok_or_else(|| invalid("content is required"))?,
        "content",
        16384,
    )
    .map_err(invalid)?;
    if let Some(pid) = object.get("parent_id") {
        validate_string(pid, "parent_id", 4096).map_err(invalid)?;
    }
    if let Some(model) = object.get("model") {
        validate_model_arg(model).map_err(invalid)?;
    }
    let arrows = object
        .get("proposed_arrows")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("proposed_arrows must be an array"))?;
    if arrows.is_empty() || arrows.len() > 8 {
        return Err(invalid("proposed_arrows must contain 1..=8 entries"));
    }
    for item in arrows {
        let map = item
            .as_object()
            .ok_or_else(|| invalid("each proposed_arrows item must be an object"))?;
        only_keys(map, &["target_id", "role", "type", "rationale"])?;
        require_id(map, "target_id")?;
        let role = map
            .get("role")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("proposed_arrows.role is required"))?;
        if !PROPOSE_NODE_ARROW_ROLES.contains(&role) {
            return Err(invalid(
                "proposed_arrows.role must be causal, compilation, or associative",
            ));
        }
        validate_string(
            map.get("type")
                .ok_or_else(|| invalid("proposed_arrows.type is required"))?,
            "type",
            128,
        )
        .map_err(invalid)?;
        validate_string(
            map.get("rationale")
                .ok_or_else(|| invalid("proposed_arrows.rationale is required"))?,
            "rationale",
            1024,
        )
        .map_err(invalid)?;
    }
    Ok(())
}

fn validate_topic_brief(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "query",
            "slice_id",
            "include_human_prompts",
            "peer_slice_id",
            "lens",
            "as_of",
            "max_canon",
            "model",
            "exclude_session_id",
        ],
    )?;
    validate_string(
        object
            .get("query")
            .ok_or_else(|| invalid("query is required"))?,
        "query",
        4096,
    )
    .map_err(invalid)?;
    if let Some(slice) = object.get("slice_id") {
        validate_slice_id_arg(slice)?;
    }
    if let Some(flag) = object.get("include_human_prompts") {
        if !flag.is_boolean() {
            return Err(invalid("include_human_prompts must be a boolean"));
        }
    }
    if let Some(peer) = object.get("peer_slice_id") {
        validate_string(peer, "peer_slice_id", 256).map_err(invalid)?;
    }
    if let Some(lens) = object.get("lens") {
        let s = lens
            .as_str()
            .ok_or_else(|| invalid("lens must be a string"))?;
        if !TOPOLOGY_LENSES.contains(&s) {
            return Err(invalid(
                "lens must be one of default, spar, crossover, lineage",
            ));
        }
    }
    if let Some(as_of) = object.get("as_of") {
        parse_non_neg_i64(as_of, "as_of").map_err(invalid)?;
    }
    if let Some(max_canon) = object.get("max_canon") {
        match max_canon.as_u64() {
            Some(n) if (1..=20).contains(&n) => {}
            _ => return Err(invalid("max_canon must be an integer in 1..=20")),
        }
    }
    if let Some(model) = object.get("model") {
        validate_model_arg(model).map_err(invalid)?;
    }
    if let Some(ex) = object.get("exclude_session_id") {
        validate_string(ex, "exclude_session_id", 256).map_err(invalid)?;
    }
    Ok(())
}

fn validate_superposition(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["slice_a", "slice_b", "seed_meme", "time_window"])?;
    validate_string(
        object
            .get("slice_a")
            .ok_or_else(|| invalid("slice_a is required"))?,
        "slice_a",
        256,
    )
    .map_err(invalid)?;
    if let Some(slice_b) = object.get("slice_b") {
        validate_string(slice_b, "slice_b", 256).map_err(invalid)?;
    }
    if let Some(seed) = object.get("seed_meme") {
        validate_string(seed, "seed_meme", 4096).map_err(invalid)?;
    }
    if let Some(window) = object.get("time_window") {
        let window = window
            .as_object()
            .ok_or_else(|| invalid("time_window must be an object"))?;
        only_keys(window, &["since", "until"])?;
        for key in ["since", "until"] {
            if let Some(bound) = window.get(key) {
                if bound.as_u64().is_none() {
                    return Err(invalid(format!(
                        "time_window.{key} must be a non-negative integer"
                    )));
                }
            }
        }
        if let (Some(since), Some(until)) = (
            window.get("since").and_then(Value::as_u64),
            window.get("until").and_then(Value::as_u64),
        ) {
            if since > until {
                return Err(invalid("time_window.since must be <= time_window.until"));
            }
        }
    }
    Ok(())
}

fn validate_margin_card(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "node_id",
            "target_block_id",
            "anchor_tx_id",
            "action",
            "rationale",
            "body",
            "model",
        ],
    )?;
    if let Some(model) = object.get("model") {
        validate_model_arg(model).map_err(invalid)?;
    }
    require_id(object, "node_id")?;
    require_id(object, "target_block_id")?;
    match object.get("anchor_tx_id").and_then(Value::as_u64) {
        Some(value) if value >= 1 => {}
        Some(_) => return Err(invalid("anchor_tx_id must be >= 1")),
        None => return Err(invalid("anchor_tx_id must be an integer >= 1")),
    }
    let action = object
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("action must be \"COMMENT\" or \"INLINE_EDIT\""))?;
    if action != "COMMENT" && action != "INLINE_EDIT" {
        return Err(invalid("action must be \"COMMENT\" or \"INLINE_EDIT\""));
    }
    validate_string(
        object
            .get("rationale")
            .ok_or(invalid("rationale is required"))?,
        "rationale",
        2048,
    )
    .map_err(invalid)?;
    validate_string(
        object.get("body").ok_or(invalid("body is required"))?,
        "body",
        16384,
    )
    .map_err(invalid)?;
    Ok(())
}

fn validate_meme_web(args: &Value) -> Result<(), (&'static str, String)> {
    fn invalid(msg: impl Into<String>) -> (&'static str, String) {
        ("invalid_params", msg.into())
    }
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    for key in object.keys() {
        if ![
            "essay_filters",
            "grounding",
            "query",
            "include_prompt_quotes",
            "limit",
        ]
        .contains(&key.as_str())
        {
            return Err(invalid(format!("unknown argument: {key}")));
        }
    }
    if let Some(filters) = object.get("essay_filters") {
        let arr = filters
            .as_array()
            .ok_or_else(|| invalid("essay_filters must be an array of strings"))?;
        if arr.len() > 32 {
            return Err(invalid("essay_filters may contain at most 32 entries"));
        }
        for item in arr {
            validate_string(item, "essay_filters[]", 256).map_err(invalid)?;
        }
    }
    if let Some(g) = object.get("grounding") {
        let s = g
            .as_str()
            .ok_or_else(|| invalid("grounding must be a string"))?;
        if ![
            "human_traced",
            "human_voiced",
            "coauthored",
            "model_only",
            "external_only",
            "unverified",
        ]
        .contains(&s)
        {
            return Err(invalid(format!("unknown grounding `{s}`")));
        }
    }
    if let Some(q) = object.get("query") {
        validate_string(q, "query", 1024).map_err(invalid)?;
    }
    if let Some(flag) = object.get("include_prompt_quotes") {
        if !flag.is_boolean() {
            return Err(invalid("include_prompt_quotes must be a boolean"));
        }
    }
    if let Some(lim) = object.get("limit") {
        match lim.as_u64() {
            Some(v) if (1..=200).contains(&v) => {}
            _ => return Err(invalid("limit must be an integer between 1 and 200")),
        }
    }
    Ok(())
}

fn validate_chronology_findings(args: &Value) -> Result<(), (&'static str, String)> {
    fn invalid(msg: impl Into<String>) -> (&'static str, String) {
        ("invalid_params", msg.into())
    }
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    for key in object.keys() {
        if !["essay", "kind", "provenance_pair", "limit"].contains(&key.as_str()) {
            return Err(invalid(format!("unknown argument: {key}")));
        }
    }
    if let Some(e) = object.get("essay") {
        validate_string(e, "essay", 256).map_err(invalid)?;
    }
    if let Some(k) = object.get("kind") {
        let s = k.as_str().ok_or_else(|| invalid("kind must be a string"))?;
        if !["contradiction", "supersession", "refinement"].contains(&s) {
            return Err(invalid(format!(
                "kind must be contradiction, supersession, or refinement (got `{s}`)"
            )));
        }
    }
    if let Some(pp) = object.get("provenance_pair") {
        validate_string(pp, "provenance_pair", 128).map_err(invalid)?;
    }
    if let Some(lim) = object.get("limit") {
        match lim.as_u64() {
            Some(v) if (1..=200).contains(&v) => {}
            _ => return Err(invalid("limit must be an integer between 1 and 200")),
        }
    }
    Ok(())
}

fn validate_subconscious_inbox(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "species",
            "finding_kind",
            "anchor_id",
            "include_resolved",
            "min_salience",
            "limit",
        ],
    )?;
    if let Some(sp) = object.get("species") {
        validate_string(sp, "species", 64).map_err(invalid)?;
    }
    if let Some(fk) = object.get("finding_kind") {
        let s = fk
            .as_str()
            .ok_or_else(|| invalid("finding_kind must be a string"))?;
        let bytes = s.as_bytes();
        let valid_slug = !bytes.is_empty()
            && bytes.len() <= 64
            && bytes[0].is_ascii_lowercase()
            && bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-');
        if !valid_slug {
            return Err(invalid(format!(
                "invalid finding_kind `{s}` (expected `[a-z][a-z0-9_-]{{0,63}}`)"
            )));
        }
    }
    if let Some(anc) = object.get("anchor_id") {
        validate_string(anc, "anchor_id", 4096).map_err(invalid)?;
    }
    if let Some(ir) = object.get("include_resolved") {
        if !ir.is_boolean() {
            return Err(invalid("include_resolved must be a boolean"));
        }
    }
    if let Some(ms) = object.get("min_salience") {
        match ms.as_f64() {
            Some(v) if (0.0..=1.0).contains(&v) => {}
            _ => return Err(invalid("min_salience must be in [0, 1]")),
        }
    }
    if let Some(lim) = object.get("limit") {
        match lim.as_u64() {
            Some(v) if (1..=200).contains(&v) => {}
            _ => return Err(invalid("limit must be an integer between 1 and 200")),
        }
    }
    Ok(())
}

fn validate_memome_strands(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["slice_id", "include_singletons", "limit_strands"])?;
    if let Some(s) = object.get("slice_id") {
        validate_string(s, "slice_id", 256).map_err(invalid)?;
    }
    if let Some(b) = object.get("include_singletons") {
        if !b.is_boolean() {
            return Err(invalid("include_singletons must be a boolean"));
        }
    }
    if let Some(lim) = object.get("limit_strands") {
        match lim.as_u64() {
            Some(v) if (1..=500).contains(&v) => {}
            _ => return Err(invalid("limit_strands must be in 1..=500")),
        }
    }
    Ok(())
}

fn validate_list_memome_flags(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "target_id",
            "species",
            "mark_kind",
            "include_expired",
            "limit",
        ],
    )?;
    if let Some(t) = object.get("target_id") {
        validate_string(t, "target_id", 4096).map_err(invalid)?;
    }
    if let Some(s) = object.get("species") {
        validate_string(s, "species", 64).map_err(invalid)?;
    }
    if let Some(mk) = object.get("mark_kind") {
        let s = mk
            .as_str()
            .ok_or_else(|| invalid("mark_kind must be a string"))?;
        if ![
            "accessibility",
            "affinity",
            "insulator",
            "poised",
            "refractory",
        ]
        .contains(&s)
        {
            return Err(invalid(format!("unknown mark_kind `{s}`")));
        }
    }
    if let Some(b) = object.get("include_expired") {
        if !b.is_boolean() {
            return Err(invalid("include_expired must be a boolean"));
        }
    }
    if let Some(lim) = object.get("limit") {
        match lim.as_u64() {
            Some(v) if (1..=500).contains(&v) => {}
            _ => return Err(invalid("limit must be in 1..=500")),
        }
    }
    Ok(())
}

fn validate_record_project_note(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "project",
            "note_kind",
            "title",
            "content",
            "code_refs",
            "supersedes",
            "contradicts",
            "supports",
            "tags",
            "source_ref",
            "model",
        ],
    )?;
    let project = object
        .get("project")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("project is required"))?;
    validate_slice_id_arg(&Value::String(format!(
        "project:{}",
        project.trim().to_ascii_lowercase()
    )))?;
    let note_kind = object
        .get("note_kind")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("note_kind is required"))?;
    if !PROJECT_NOTE_KINDS.contains(&note_kind) {
        return Err(invalid(
            "note_kind must be decision, outcome, retro, invariant, session_summary, or plan",
        ));
    }
    validate_string(
        object
            .get("content")
            .ok_or_else(|| invalid("content is required"))?,
        "content",
        32768,
    )
    .map_err(invalid)?;
    if let Some(title) = object.get("title") {
        validate_string(title, "title", 256).map_err(invalid)?;
    }
    if let Some(sr) = object.get("source_ref") {
        validate_string(sr, "source_ref", 256).map_err(invalid)?;
    }
    if let Some(model) = object.get("model") {
        validate_model_arg(model).map_err(invalid)?;
    }
    if let Some(code_refs) = object.get("code_refs") {
        let items = code_refs
            .as_array()
            .ok_or_else(|| invalid("code_refs must be an array"))?;
        if items.len() > 32 {
            return Err(invalid("code_refs may contain at most 32 entries"));
        }
        for item in items {
            let map = item
                .as_object()
                .ok_or_else(|| invalid("each code_refs item must be an object"))?;
            only_keys(map, &["file_path", "symbol_name", "commit_sha"])?;
            validate_string(
                map.get("file_path")
                    .ok_or_else(|| invalid("code_refs[].file_path is required"))?,
                "file_path",
                512,
            )
            .map_err(invalid)?;
            if let Some(sym) = map.get("symbol_name") {
                validate_string(sym, "symbol_name", 256).map_err(invalid)?;
            }
            if let Some(sha) = map.get("commit_sha") {
                validate_string(sha, "commit_sha", 64).map_err(invalid)?;
            }
        }
    }
    for key in ["supersedes", "contradicts", "supports"] {
        if let Some(list) = object.get(key) {
            let items = list
                .as_array()
                .ok_or_else(|| invalid(format!("{key} must be an array")))?;
            if items.len() > 16 {
                return Err(invalid(format!("{key} may contain at most 16 entries")));
            }
            for item in items {
                validate_string(item, key, 4096).map_err(invalid)?;
            }
        }
    }
    if let Some(tags) = object.get("tags") {
        let items = tags
            .as_array()
            .ok_or_else(|| invalid("tags must be an array"))?;
        if items.len() > 16 {
            return Err(invalid("tags may contain at most 16 entries"));
        }
        for item in items {
            validate_string(item, "tags[]", 64).map_err(invalid)?;
        }
    }
    Ok(())
}

fn validate_set_memome_flag(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "target_id",
            "species",
            "mark_kind",
            "polarity",
            "strength",
            "reason",
            "half_life_ms",
            "ttl_ms",
        ],
    )?;
    require_id(object, "target_id")?;
    let pol = object
        .get("polarity")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("polarity is required and must be \"promote\" or \"inhibit\""))?;
    if pol != "promote" && pol != "inhibit" {
        return Err(invalid("polarity must be \"promote\" or \"inhibit\""));
    }
    if let Some(s) = object.get("species") {
        validate_string(s, "species", 64).map_err(invalid)?;
    }
    if let Some(mk) = object.get("mark_kind") {
        let s = mk
            .as_str()
            .ok_or_else(|| invalid("mark_kind must be a string"))?;
        if ![
            "accessibility",
            "affinity",
            "insulator",
            "poised",
            "refractory",
        ]
        .contains(&s)
        {
            return Err(invalid(format!("unknown mark_kind `{s}`")));
        }
    }
    if let Some(st) = object.get("strength") {
        match st.as_f64() {
            Some(v) if v.is_finite() && v > 0.0 && v <= 4.0 => {}
            _ => return Err(invalid("strength must be in (0, 4]")),
        }
    }
    if let Some(r) = object.get("reason") {
        match r.as_str() {
            Some(text) if text.chars().count() <= 512 => {}
            _ => return Err(invalid("reason must be a string of at most 512 characters")),
        }
    }
    if let Some(hl) = object.get("half_life_ms") {
        if hl.as_u64().is_none_or(|v| v < 1) {
            return Err(invalid("half_life_ms must be a positive integer"));
        }
    }
    if let Some(ttl) = object.get("ttl_ms") {
        if ttl.as_u64().is_none_or(|v| v < 1) {
            return Err(invalid("ttl_ms must be a positive integer"));
        }
    }
    Ok(())
}

fn validate_code_search(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &["query", "path", "lang", "kind", "path_prefix", "limit"],
    )?;
    validate_string(
        object
            .get("query")
            .ok_or_else(|| invalid("query is required"))?,
        "query",
        1024,
    )
    .map_err(invalid)?;
    if let Some(v) = object.get("path") {
        validate_string(v, "path", 1024).map_err(invalid)?;
    }
    if let Some(v) = object.get("lang") {
        validate_string(v, "lang", 32).map_err(invalid)?;
    }
    if let Some(v) = object.get("kind") {
        validate_string(v, "kind", 32).map_err(invalid)?;
    }
    if let Some(v) = object.get("path_prefix") {
        validate_string(v, "path_prefix", 512).map_err(invalid)?;
    }
    if let Some(lim) = object.get("limit") {
        match lim.as_u64() {
            Some(n) if (1..=100).contains(&n) => {}
            _ => return Err(invalid("limit must be an integer in 1..=100")),
        }
    }
    Ok(())
}

fn validate_code_symbol(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "symbol",
            "view",
            "path",
            "path_hint",
            "ref_kind",
            "depth",
            "limit",
        ],
    )?;
    validate_string(
        object
            .get("symbol")
            .ok_or_else(|| invalid("symbol is required"))?,
        "symbol",
        512,
    )
    .map_err(invalid)?;
    if let Some(v) = object.get("view") {
        let s = v.as_str().ok_or_else(|| invalid("view must be a string"))?;
        if !CODE_SYMBOL_VIEWS.contains(&s) {
            return Err(invalid(
                "view must be one of def, refs, callers, callees, blast, summary",
            ));
        }
    }
    if let Some(v) = object.get("path") {
        validate_string(v, "path", 1024).map_err(invalid)?;
    }
    if let Some(v) = object.get("path_hint") {
        validate_string(v, "path_hint", 512).map_err(invalid)?;
    }
    if let Some(v) = object.get("ref_kind") {
        let s = v
            .as_str()
            .ok_or_else(|| invalid("ref_kind must be a string"))?;
        if !CODE_REF_KINDS.contains(&s) {
            return Err(invalid(
                "ref_kind must be one of call, import, type_ref, impl, export",
            ));
        }
    }
    if let Some(d) = object.get("depth") {
        match d.as_u64() {
            Some(n) if (1..=5).contains(&n) => {}
            _ => return Err(invalid("depth must be an integer in 1..=5")),
        }
    }
    if let Some(lim) = object.get("limit") {
        match lim.as_u64() {
            Some(n) if (1..=200).contains(&n) => {}
            _ => return Err(invalid("limit must be an integer in 1..=200")),
        }
    }
    Ok(())
}

fn validate_code_context(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["symbol", "path", "project"])?;
    validate_string(
        object
            .get("symbol")
            .ok_or_else(|| invalid("symbol is required"))?,
        "symbol",
        512,
    )
    .map_err(invalid)?;
    if let Some(v) = object.get("path") {
        validate_string(v, "path", 1024).map_err(invalid)?;
    }
    if let Some(v) = object.get("project") {
        let p = v
            .as_str()
            .ok_or_else(|| invalid("project must be a string"))?;
        validate_slice_id_arg(&Value::String(format!(
            "project:{}",
            p.trim().to_ascii_lowercase()
        )))?;
    }
    Ok(())
}

fn validate_code_sync(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["path", "full", "project_slug", "embed"])?;
    if let Some(v) = object.get("path") {
        validate_string(v, "path", 1024).map_err(invalid)?;
    }
    for flag in ["full", "embed"] {
        if let Some(v) = object.get(flag) {
            if !v.is_boolean() {
                return Err(invalid(format!("{flag} must be a boolean")));
            }
        }
    }
    if let Some(v) = object.get("project_slug") {
        let p = v
            .as_str()
            .ok_or_else(|| invalid("project_slug must be a string"))?;
        validate_slice_id_arg(&Value::String(format!(
            "project:{}",
            p.trim().to_ascii_lowercase()
        )))?;
    }
    Ok(())
}

fn default_code_socket_path() -> PathBuf {
    if let Ok(value) = env::var("STET_CODE_IPC_SOCKET") {
        if !value.trim().is_empty() {
            return PathBuf::from(value.trim());
        }
    }
    if let Ok(dir) = env::var("STET_CODE_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir.trim()).join("code.sock");
        }
    }
    if let Ok(stet_home) = env::var("STET_HOME") {
        if !stet_home.trim().is_empty() {
            return PathBuf::from(stet_home.trim())
                .join("code")
                .join("code.sock");
        }
    }
    let home = PathBuf::from(env::var("HOME").unwrap_or_else(|_| ".".into()));
    home.join(".stet").join("code").join("code.sock")
}

fn code_daemon_command() -> Option<PathBuf> {
    if let Ok(explicit) = env::var("STET_BIN") {
        if !explicit.trim().is_empty() {
            let p = PathBuf::from(explicit.trim());
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let exe = env::current_exe().ok()?;
    if exe
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| stem == "stet")
        && exe.is_file()
    {
        return Some(exe);
    }
    let sibling_stet = exe.with_file_name("stet");
    if sibling_stet.is_file() {
        return Some(sibling_stet);
    }
    None
}

fn ensure_code_daemon(socket: &Path) -> Result<UnixStream, String> {
    if let Some(stream) = connect_once(socket) {
        return Ok(stream);
    }
    let Some(stet_bin) = code_daemon_command() else {
        return Err(
            "stet code daemon is not running and no `stet` binary was found to spawn it".into(),
        );
    };
    let mut command = Command::new(stet_bin);
    command
        .args(["code", "daemon", "--idle-timeout-ms", "300000", "--socket"])
        .arg(socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(parent) = socket.parent() {
        if !parent.as_os_str().is_empty()
            && env::var("STET_CODE_DIR")
                .unwrap_or_default()
                .trim()
                .is_empty()
        {
            command.args(["--code-dir"]).arg(parent);
        }
    }
    let _child = command
        .spawn()
        .map_err(|error| format!("could not start stet code daemon: {error}"))?;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        if let Some(stream) = connect_once(socket) {
            return Ok(stream);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err("stet code daemon did not start within 5 seconds".into())
}

fn code_daemon_call(
    code_socket_override: Option<&Path>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let socket = code_socket_override
        .map(Path::to_path_buf)
        .unwrap_or_else(default_code_socket_path);
    let stream = ensure_code_daemon(&socket)?;
    let mut writer = stream
        .try_clone()
        .map_err(|e| format!("code daemon socket clone: {e}"))?;
    let mut reader = BufReader::new(stream);
    let request = json!({"id": 1, "method": method, "params": params});
    let mut text = serde_json::to_string(&request).map_err(|e| e.to_string())?;
    text.push('\n');
    writer
        .write_all(text.as_bytes())
        .and_then(|_| writer.flush())
        .map_err(|error| format!("code daemon write failed: {error}"))?;
    let mut line = String::new();
    let bytes = reader.read_line(&mut line).map_err(|error| {
        if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) {
            format!(
                "daemon_timeout: stet code daemon did not respond within {}s ({error})",
                socket_io_timeout().as_secs()
            )
        } else {
            format!("code daemon read failed: {error}")
        }
    })?;
    if bytes == 0 {
        return Err("stet code daemon closed the connection".into());
    }
    let response: Value = serde_json::from_str(&line)
        .map_err(|error| format!("code daemon returned invalid JSON: {error}"))?;
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(response.get("value").cloned().unwrap_or(Value::Null))
    } else {
        let error = response.get("error").cloned().unwrap_or_else(|| json!({}));
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("internal");
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("stet code daemon refused the request");
        Err(format!("{code}: {message}"))
    }
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn validate_remote_url(raw: &str) -> Result<String, String> {
    let base = raw.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("invalid_params: remote URL must not be empty".into());
    }
    if base.chars().any(char::is_control) {
        return Err("invalid_params: remote URL must not contain control characters".into());
    }
    let endpoint = if base.ends_with("/mcp") {
        base.to_owned()
    } else {
        format!("{base}/mcp")
    };
    if endpoint.starts_with("https://") {
        return Ok(endpoint);
    }
    if let Some(rest) = endpoint.strip_prefix("http://") {
        let host_port = match rest.find('/') {
            Some(idx) => &rest[..idx],
            None => rest,
        };
        let host = if let Some(end) = host_port.find(']') {
            &host_port[1..end]
        } else if let Some((h, p)) = host_port.rsplit_once(':') {
            p.parse::<u16>()
                .map_err(|_| "invalid_params: invalid remote port".to_owned())?;
            h
        } else {
            host_port
        };
        if !is_loopback_host(host) {
            return Err(
                "invalid_params: refusing plaintext http:// for non-loopback remote vault (use https://)"
                    .into(),
            );
        }
        return Ok(endpoint);
    }
    Err("invalid_params: remote URL must use https:// (or loopback http://)".into())
}

fn remote_vault_call(
    remote_url: &str,
    token_env_name: Option<&str>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let endpoint = validate_remote_url(remote_url)?;
    let env_name = token_env_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("STET_REMOTE_TOKEN");
    let token = env::var(env_name)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let body = serde_json::to_vec(&json!({"method": method, "params": params}))
        .map_err(|e| format!("encode remote RPC: {e}"))?;

    let resp: Value = if endpoint.starts_with("https://") {
        let mut cfg = format!(
            "silent\nshow-error\nfail-with-body\nproto =https\nproto-redir =https\nmax-time = 30\nrequest = \"POST\"\nheader = \"Content-Type: application/json\"\nurl = \"{}\"\n",
            endpoint.replace('\\', "\\\\").replace('"', "\\\"")
        );
        if let Some(ref tok) = token {
            if tok.chars().any(char::is_control) {
                return Err("invalid_params: remote token contains control chars".into());
            }
            cfg.push_str(&format!(
                "header = \"Authorization: Bearer {}\"\n",
                tok.replace('\\', "\\\\").replace('"', "\\\"")
            ));
        }
        let mut tmp_path = env::temp_dir();
        tmp_path.push(format!(
            "stet-mcp-remote-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::write(&tmp_path, &body)
            .map_err(|e| format!("remote RPC tempfile write failed: {e}"))?;
        cfg.push_str(&format!(
            "data-binary = \"@{}\"\n",
            tmp_path
                .to_string_lossy()
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
        ));
        let mut child = Command::new("curl")
            .args(["--config", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("vault_unavailable: spawn curl failed: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(cfg.as_bytes());
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("vault_unavailable: curl wait failed: {e}"))?;
        let _ = std::fs::remove_file(&tmp_path);
        if !out.status.success() {
            return Err(format!(
                "vault_unavailable: remote HTTPS request failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        serde_json::from_slice(&out.stdout)
            .map_err(|e| format!("internal: invalid remote JSON response: {e}"))?
    } else if let Some(rest) = endpoint.strip_prefix("http://") {
        let (host_port, req_path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/mcp"),
        };
        let (host, port) = if let Some(end) = host_port.find(']') {
            let h = host_port[1..end].to_owned();
            let p = host_port[end + 1..]
                .strip_prefix(':')
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(80);
            (h, p)
        } else if let Some((h, p)) = host_port.rsplit_once(':') {
            let port = p
                .parse::<u16>()
                .map_err(|_| "invalid_params: invalid remote port".to_owned())?;
            (h.to_owned(), port)
        } else {
            (host_port.to_owned(), 80)
        };
        if !is_loopback_host(&host) {
            return Err(
                "invalid_params: refusing plaintext http:// for non-loopback remote vault (use https://)"
                    .into(),
            );
        }
        let addr = format!("{host}:{port}");
        let mut stream = TcpStream::connect(&addr)
            .map_err(|e| format!("vault_unavailable: connect {addr}: {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
        let host_hdr = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let mut header = format!(
            "POST {req_path} HTTP/1.1\r\nHost: {host_hdr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        if let Some(ref tok) = token {
            header.push_str(&format!("Authorization: Bearer {tok}\r\n"));
        }
        header.push_str("\r\n");
        let mut req_bytes = header.into_bytes();
        req_bytes.extend_from_slice(&body);
        stream
            .write_all(&req_bytes)
            .and_then(|_| stream.flush())
            .map_err(|e| format!("vault_unavailable: remote write failed: {e}"))?;
        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .map_err(|e| format!("vault_unavailable: remote read failed: {e}"))?;
        let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
            return Err("internal: malformed remote HTTP response".into());
        };
        let status_code = String::from_utf8_lossy(&raw[..split])
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        if status_code == 401 || status_code == 403 {
            return Err("unauthorized: remote vault rejected Bearer token".into());
        }
        serde_json::from_slice(&raw[split + 4..])
            .map_err(|e| format!("internal: invalid remote JSON (HTTP {status_code}): {e}"))?
    } else {
        return Err(
            "invalid_params: remote_url must start with https:// (or loopback http://)".into(),
        );
    };

    if resp.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(resp.get("value").cloned().unwrap_or(Value::Null))
    } else {
        let err = resp.get("error").cloned().unwrap_or_else(|| json!({}));
        let code = err
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("internal");
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("remote vault refused request");
        Err(format!("{code}: {msg}"))
    }
}

fn vault_call(opts: &McpRunOptions, method: &str, params: Value) -> Result<Value, String> {
    let mut ignored = Vec::new();
    vault_call_with_progress(opts, method, params, None, &mut ignored)
}

fn discover_project_slug_from_path(raw_path: Option<&str>) -> Option<String> {
    let start = match raw_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => env::current_dir().ok()?,
    };
    let mut cur = if start.is_file() {
        start.parent()?.to_path_buf()
    } else {
        start
    };
    loop {
        let pin = cur.join(".stet-project");
        if pin.is_file() {
            if let Ok(text) = std::fs::read_to_string(&pin) {
                if let Some(first) = text
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty() && !l.starts_with('#'))
                {
                    return Some(first.to_ascii_lowercase());
                }
            }
        }
        if cur.join(".git").exists() {
            return cur
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_ascii_lowercase());
        }
        match cur.parent() {
            Some(p) if p != cur.as_path() => cur = p.to_path_buf(),
            _ => break,
        }
    }
    None
}

fn default_socket_path() -> PathBuf {
    if let Ok(value) = env::var("STET_IPC_SOCKET") {
        if !value.trim().is_empty() {
            return PathBuf::from(value.trim());
        }
    }
    if let Ok(value) = env::var("STET_VAULT_DB") {
        if !value.trim().is_empty() {
            return Path::new(value.trim())
                .parent()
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

fn socket_io_timeout() -> Duration {
    let secs = env::var("STET_MCP_TIMEOUT_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|s| s.clamp(5, 300))
        .unwrap_or(60);
    Duration::from_secs(secs)
}

fn connect_once(socket: &Path) -> Option<UnixStream> {
    let stream = UnixStream::connect(socket).ok()?;
    let timeout = socket_io_timeout();
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    Some(stream)
}

fn daemon_command() -> Option<(PathBuf, Vec<&'static str>)> {
    if let Ok(explicit) = env::var("STET_VAULTD_BIN") {
        if !explicit.trim().is_empty() {
            let path = PathBuf::from(explicit);
            if path.is_file() {
                return Some((path, Vec::new()));
            }
        }
    }
    if let Ok(explicit_stet) = env::var("STET_BIN") {
        if !explicit_stet.trim().is_empty() {
            let path = PathBuf::from(explicit_stet);
            if path.is_file() {
                return Some((path, vec!["daemon"]));
            }
        }
    }
    let exe = env::current_exe().ok()?;
    if exe
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| stem == "stet")
        && exe.is_file()
    {
        return Some((exe, vec!["daemon"]));
    }
    let sibling_vaultd = exe.with_file_name("stet-vaultd");
    if sibling_vaultd.is_file() {
        return Some((sibling_vaultd, Vec::new()));
    }
    let sibling_stet = exe.with_file_name("stet");
    if sibling_stet.is_file() {
        return Some((sibling_stet, vec!["daemon"]));
    }
    None
}

fn ensure_daemon(socket: &Path) -> Result<UnixStream, String> {
    if let Some(stream) = connect_once(socket) {
        return Ok(stream);
    }
    let Some((binary, args)) = daemon_command() else {
        return Err("stet-vaultd is not running and no stet/stet-vaultd binary was found".into());
    };
    let mut command = Command::new(binary);
    command
        .args(args)
        .env("STET_IPC_SOCKET", socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if env::var("STET_VAULT_DB")
        .unwrap_or_default()
        .trim()
        .is_empty()
    {
        if let Some(parent) = socket.parent() {
            command.env("STET_VAULT_DB", parent.join("vault.db"));
        }
    }
    let _child = command
        .spawn()
        .map_err(|error| format!("could not start stet-vaultd: {error}"))?;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        if let Some(stream) = connect_once(socket) {
            return Ok(stream);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err("stet-vaultd did not start within 5 seconds".into())
}

fn daemon_call_with_progress(
    socket_override: Option<&Path>,
    method: &str,
    params: Value,
    progress_token: Option<&Value>,
    notifications: &mut Vec<Value>,
) -> Result<Value, String> {
    let socket = socket_override
        .map(Path::to_path_buf)
        .unwrap_or_else(default_socket_path);
    let stream = ensure_daemon(&socket)?;
    let mut writer = stream
        .try_clone()
        .map_err(|e| format!("daemon socket clone: {e}"))?;
    let mut reader = BufReader::new(stream);
    let request = json!({"id": 1, "method": method, "params": params, "progress": true});
    let mut text = serde_json::to_string(&request).map_err(|e| e.to_string())?;
    text.push('\n');
    writer
        .write_all(text.as_bytes())
        .and_then(|_| writer.flush())
        .map_err(|error| format!("daemon write failed: {error}"))?;

    let mut progress_steps = 0u64;
    let response: Value = loop {
        let mut line = String::new();
        let bytes = reader.read_line(&mut line).map_err(|error| {
            if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) {
                format!(
                    "daemon_timeout: stet-vaultd did not respond within {}s ({error})",
                    socket_io_timeout().as_secs()
                )
            } else {
                format!("daemon read failed: {error}")
            }
        })?;
        if bytes == 0 {
            return Err("stet-vaultd closed the connection".into());
        }
        let frame: Value = serde_json::from_str(&line)
            .map_err(|error| format!("daemon returned invalid JSON: {error}"))?;
        if frame.get("event").and_then(Value::as_str) == Some("progress") {
            progress_steps += 1;
            if let Some(tok) = progress_token {
                notifications.push(json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/progress",
                    "params": {
                        "progressToken": tok,
                        "progress": progress_steps,
                        "message": format!(
                            "{method} working ({}ms)",
                            frame.get("elapsed_ms").and_then(Value::as_u64).unwrap_or(0)
                        ),
                    }
                }));
            }
            continue;
        }
        break frame;
    };
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(response.get("value").cloned().unwrap_or(Value::Null))
    } else {
        let error = response.get("error").cloned().unwrap_or_else(|| json!({}));
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("internal");
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("stet-vaultd refused the request");
        Err(format!("{code}: {message}"))
    }
}

fn vault_call_with_progress(
    opts: &McpRunOptions,
    method: &str,
    params: Value,
    progress_token: Option<&Value>,
    notifications: &mut Vec<Value>,
) -> Result<Value, String> {
    if let Some(ref url) = opts.remote_url {
        remote_vault_call(url, opts.remote_token_env.as_deref(), method, params)
    } else {
        daemon_call_with_progress(
            opts.vault_socket.as_deref(),
            method,
            params,
            progress_token,
            notifications,
        )
    }
}

fn handle_request_tools(
    opts: &McpRunOptions,
    session: &mut McpSessionState,
    id: &Value,
    args: &Value,
    notifications: &mut Vec<Value>,
) -> Value {
    let Some(obj) = args.as_object() else {
        return tool_error(id, "arguments must be an object", "invalid_params");
    };
    for key in obj.keys() {
        if key != "toolsets" && key != "tools" {
            return tool_error(id, format!("unknown argument: {key}"), "invalid_params");
        }
    }
    let mut newly_unlocked = Vec::new();
    let mut unknown = Vec::new();
    let mut all_valid: BTreeSet<&str> = BTreeSet::new();
    if let Some(members) = toolset_members("all", opts.surface) {
        for m in members {
            all_valid.insert(m);
        }
    }

    if let Some(sets_val) = obj.get("toolsets") {
        let Some(sets) = sets_val.as_array() else {
            return tool_error(id, "toolsets must be an array", "invalid_params");
        };
        for item in sets {
            let Some(set_name) = item.as_str() else {
                return tool_error(id, "toolsets entries must be strings", "invalid_params");
            };
            let Some(members) = toolset_members(set_name, opts.surface) else {
                return tool_error(
                    id,
                    format!(
                        "unknown toolset `{set_name}` (expected writing|memome|graph|code|peer|all)"
                    ),
                    "invalid_params",
                );
            };
            for m in members {
                if session.unlocked_tools.insert(m.to_owned()) {
                    newly_unlocked.push(m.to_owned());
                }
            }
        }
    }

    if let Some(tools_val) = obj.get("tools") {
        let Some(list) = tools_val.as_array() else {
            return tool_error(id, "tools must be an array", "invalid_params");
        };
        for item in list {
            let Some(tname) = item.as_str() else {
                return tool_error(id, "tools entries must be strings", "invalid_params");
            };
            if all_valid.contains(tname) {
                if session.unlocked_tools.insert(tname.to_owned()) {
                    newly_unlocked.push(tname.to_owned());
                }
            } else {
                unknown.push(tname.to_owned());
            }
        }
    }

    if !newly_unlocked.is_empty() {
        notifications.push(json!({
            "jsonrpc": "2.0",
            "method": "notifications/tools/list_changed"
        }));
    }

    let advertised: Vec<String> = tools_for_session(opts, session)
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    tool_success(
        id,
        &json!({
            "newly_unlocked": newly_unlocked,
            "unknown_tools": unknown,
            "available_toolsets": TOOLSET_NAMES,
            "advertised_tools": advertised,
        }),
    )
}

fn handle_call(
    opts: &McpRunOptions,
    session: &mut McpSessionState,
    id: &Value,
    params: &Value,
    notifications: &mut Vec<Value>,
) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return invalid_params(id, "tools/call needs a tool name");
    };
    let progress_token = params.get("_meta").and_then(|m| m.get("progressToken"));
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    if name == "request_tools" {
        return handle_request_tools(opts, session, id, &args, notifications);
    }

    let is_code_tool = matches!(
        name,
        "code_search" | "code_symbol" | "code_context" | "code_sync"
    );
    if is_code_tool && !opts.surface.includes_code() {
        return tool_error(id, format!("unknown tool: {name}"), "unknown_tool");
    }
    if !is_code_tool && !opts.surface.includes_thought() {
        return tool_error(id, format!("unknown tool: {name}"), "unknown_tool");
    }

    let validation: Result<(), (&'static str, String)> = match name {
        "search_field" => validate_search(&args),
        "query_timeline" => validate_query_timeline(&args),
        "get_session_turns" => validate_session_turns(&args),
        "get_nodes" => validate_get_nodes(&args),
        "walk_arrows" => validate_walk(&args),
        "get_node_subgraph" => {
            validate_subgraph(&args).map_err(|message| ("invalid_params", message))
        }
        "get_topic_brief" => validate_topic_brief(&args),
        "propose_arrow" => {
            validate_propose_arrow(&args).map_err(|message| ("invalid_params", message))
        }
        "propose_node" => validate_propose_node(&args),
        "replay_node_lineage" => validate_lineage(&args),
        "get_recent_friction_events" => validate_friction(&args),
        "get_taste_profile" => validate_taste(&args),
        "get_cognitive_profile" => validate_cognitive(&args),
        "compute_superposition" => validate_superposition(&args),
        "propose_margin_card" => validate_margin_card(&args),
        "get_meme_web" => validate_meme_web(&args),
        "get_chronology_findings" => validate_chronology_findings(&args),
        "get_subconscious_inbox" => validate_subconscious_inbox(&args),
        "get_memome_strands" => validate_memome_strands(&args),
        "list_memome_flags" => validate_list_memome_flags(&args),
        "record_project_note" => validate_record_project_note(&args),
        "set_memome_flag" => validate_set_memome_flag(&args),
        "code_search" => validate_code_search(&args),
        "code_symbol" => validate_code_symbol(&args),
        "code_context" => validate_code_context(&args),
        "code_sync" => validate_code_sync(&args),
        _ => return tool_error(id, format!("unknown tool: {name}"), "unknown_tool"),
    };
    if let Err((code, message)) = validation {
        return tool_error(id, message, code);
    }

    // Plane 3 code tools route strictly to local `code.sock` (never touching vault.db).
    if matches!(name, "code_search" | "code_symbol" | "code_sync") {
        return match code_daemon_call(opts.code_socket.as_deref(), name, args) {
            Ok(value) => tool_success(id, &value),
            Err(message) => {
                let code = message.split(':').next().unwrap_or("internal").to_owned();
                tool_error(id, message, &code)
            }
        };
    }

    // Cross-plane `code_context`: orchestrates `code.sock` + `vault.sock` with zero shared DB/keys.
    if name == "code_context" {
        let symbol = args["symbol"].as_str().unwrap_or("").to_owned();
        let path_opt = args.get("path").and_then(Value::as_str);
        let code_summary = match code_daemon_call(
            opts.code_socket.as_deref(),
            "code_symbol",
            json!({
                "symbol": symbol,
                "view": "summary",
                "path": path_opt,
            }),
        ) {
            Ok(val) => val,
            Err(message) => {
                let code = message.split(':').next().unwrap_or("internal").to_owned();
                return tool_error(id, message, &code);
            }
        };
        let primary_file = code_summary["definitions"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|d| d["file_path"].as_str())
            .map(str::to_owned);
        let project = args
            .get("project")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .or_else(|| {
                let root = code_summary["worktree_root"].as_str().or(path_opt);
                discover_project_slug_from_path(root)
            });

        let decisions_payload = if opts.surface.includes_thought() {
            let mut dec_params = serde_json::Map::new();
            if let Some(ref p) = project {
                dec_params.insert("project".into(), Value::String(p.clone()));
            }
            if let Some(ref fp) = primary_file {
                dec_params.insert("file_path".into(), Value::String(fp.clone()));
            }
            dec_params.insert("symbol_name".into(), Value::String(symbol.clone()));
            match vault_call(
                opts,
                "project_decisions_for_code",
                Value::Object(dec_params),
            ) {
                Ok(val) => val,
                Err(_) => json!({
                    "live_decisions": [],
                    "superseded_decisions": [],
                    "open_tensions": [],
                    "vault_available": false,
                }),
            }
        } else {
            json!({
                "live_decisions": [],
                "superseded_decisions": [],
                "open_tensions": [],
                "vault_surface_disabled": true,
            })
        };

        return tool_success(
            id,
            &json!({
                "symbol": symbol,
                "project": project,
                "code": code_summary,
                "project_decisions": decisions_payload,
            }),
        );
    }

    let mut forwarded = args.clone();
    if name == "record_project_note" {
        if let Some(object) = forwarded.as_object_mut() {
            object.insert("as_human".into(), json!(false));
            object.insert("thought_field_visible".into(), json!(false));
        }
    }
    let daemon_method = match name {
        "list_memome_flags" => "list_memome_flags_mcp",
        "set_memome_flag" => "set_memome_flag_mcp",
        "get_nodes" => "get_readable_nodes_by_ids",
        other => other,
    };
    match vault_call_with_progress(
        opts,
        daemon_method,
        forwarded,
        progress_token,
        notifications,
    ) {
        Ok(value) => tool_success(id, &value),
        Err(message) => {
            let code = message.split(':').next().unwrap_or("internal").to_owned();
            tool_error(id, message, &code)
        }
    }
}

fn handle_message(
    opts: &McpRunOptions,
    session: &mut McpSessionState,
    message: &Value,
    notifications: &mut Vec<Value>,
) -> Option<Value> {
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str);
    let id = id?;
    let Some(method) = method else {
        return Some(rpc_error(&id, -32600, "request is missing method"));
    };
    match method {
        "initialize" => {
            let requested = message
                .get("params")
                .and_then(|params| params.get("protocolVersion"))
                .and_then(Value::as_str);
            let tools_cap = if opts.advertise == McpAdvertiseMode::Core {
                json!({"listChanged": true})
            } else {
                json!({})
            };
            Some(ok_result(
                &id,
                json!({
                    "protocolVersion": protocol_version(requested),
                    "capabilities": {"tools": tools_cap},
                    "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
                    "instructions": SERVER_INSTRUCTIONS
                }),
            ))
        }
        "ping" => Some(ok_result(&id, json!({}))),
        "tools/list" => Some(ok_result(
            &id,
            json!({"tools": tools_for_session(opts, session)}),
        )),
        "tools/call" => Some(handle_call(
            opts,
            session,
            &id,
            message.get("params").unwrap_or(&Value::Null),
            notifications,
        )),
        _ => Some(rpc_error(
            &id,
            -32601,
            format!("method not found: {method}"),
        )),
    }
}

/// Run the zero-key MCP stdio server loop using environment socket discovery.
pub fn run_mcp_stdio() -> i32 {
    run_mcp_stdio_with_options(McpRunOptions::from_env())
}

/// Run the zero-key MCP stdio server loop with an optional explicit daemon Unix socket override.
pub fn run_mcp_stdio_with_socket(socket_override: Option<PathBuf>) -> i32 {
    let mut opts = McpRunOptions::from_env();
    opts.vault_socket = socket_override;
    run_mcp_stdio_with_options(opts)
}

/// Run the zero-key MCP stdio server loop with full [`McpRunOptions`] (including `--surface`,
/// `--advertise`, `--code-socket`, and split-engine `--remote`).
pub fn run_mcp_stdio_with_options(opts: McpRunOptions) -> i32 {
    if let Some(ref remote) = opts.remote_url {
        if let Err(err) = validate_remote_url(remote) {
            eprintln!("stet-mcp: {err}");
            return 2;
        }
    }
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut session = McpSessionState::default();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let mut notifications = Vec::new();
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(message) => handle_message(&opts, &mut session, &message, &mut notifications),
            Err(error) => Some(rpc_error(
                &Value::Null,
                -32700,
                format!("parse error: {error}"),
            )),
        };
        let mut write_failed = false;
        for note in notifications {
            if let Ok(mut text) = serde_json::to_string(&note) {
                text.push('\n');
                if out.write_all(text.as_bytes()).is_err() || out.flush().is_err() {
                    write_failed = true;
                    break;
                }
            }
        }
        if write_failed {
            break;
        }
        if let Some(response) = response {
            if let Ok(mut text) = serde_json::to_string(&response) {
                text.push('\n');
                if out.write_all(text.as_bytes()).is_err() || out.flush().is_err() {
                    break;
                }
            }
        }
    }
    0
}
