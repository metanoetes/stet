SPEC.md — Stet v8: Local-First Thought-Field Engine, Predictive Harness & P2P Actor Network
Status: Supersedes v7 (posts / post_edges) and earlier Tauri-only / Nostr drafts.

Primary & Sole GUI Head: Implemented as **6 independent modular DeepSeek Harness plugins** (`plugins/dsh-{core,draft,console,focus-monitor,cjk,brand}`) backed by the decoupled 3-plane Rust engine (`stet-ipc`, `stet-vault`, `stet-code`, `stet-mcp`, `stet-cli`).
1. Core Thesis & Non-Negotiable Invariants
Stet ("let it stand") is a local-first, encrypted thought-field engine, writing studio, and open signed-graph protocol (`stet-core/v1` + `stet-trace/v1`). It captures human writing, keystroke biometrics, edits, deletions, and LLM turns into a unified weighted graph; uses that graph for 3-way Hybrid GraphRAG, Author Taste Profiling, Active Mode margin assistance, and 5-axis empirical cognitive profiling; and shares opted-in public slices across a 3-layer transport ladder: **Layer A** (`.stet.jsonl` static HTTP/Git/files), **Layer B** (NIP-01 Nostr relays using the vault's NIP-06 `secp256k1` identity), and **Layer C** (direct encrypted P2P via Iroh / WebRTC for private device sync and selective non-public slice sharing).

Local-First & Encrypted by Default: All raw biometric telemetry, Automerge histories, and private drafts live inside a local Rust daemon (`stet-vaultd` / `stet daemon`) backed by SQLCipher (WAL mode, single async write queue, `synchronous=FULL`, `DurableAck` surfaced only on confirmed disk commit). Accept an injected/ephemeral test key in Rust tests so `cargo test` never blocks on OS Keychain prompts. Never block the keystroke/edit write chain with LLM calls or network I/O.
Strict Authorship & Attribution Boundary: Autonomous background agents (`stet-mcp`, Active Mode) and external peers may create their own reply nodes, paragraph-anchored margin proposal cards (`COMMENT | INLINE_EDIT` in `margin_card_proposals`), and `proposed` arrows, and may never silently mutate human-authored canon text. When the human explicitly instructs the foreground DSH composition agent (`stet_composition`) to draft or edit blocks in the active workbench, those blocks are tracked in `local_meta_json.agent_blocks` and cryptographically signed on settle by a derived `human_accepted_ai` child actor (`stet:composition`) — never misattributed to `human` `traced` prose unless substantively rewritten by hand ($\ge 12$ non-paste characters, or $\ge 25\%$ on short blocks).
Immutable Nodes, Mutable Draft Scratchpads: Active editing happens in a mutable `live_projections` block scratchpad (CodeMirror 6 + Automerge 3.5.0 binary CRDT state + DAG heads). Rows in `nodes` are strictly immutable and content-addressed via RFC 8785 (JCS) + BIP-340 Schnorr `author_sig`; mutable UI metadata (`ui_state`, `essay`, `title`, `pinned`, `board`, `agent_blocks`) lives in unsigned `local_meta_json` so UI actions never invalidate cryptographic signatures.
Silent Cryptographic Provenance: Silently generate a local 24-word BIP-39 mnemonic and NIP-06 (`m/44'/1237'/0'/0/0`) `secp256k1` root keypair on first launch (recovery-phrase export lives in Settings/CLI only — zero first-launch key UI). Deterministically derive operator-linked child keypairs (`HMAC-SHA256` + root-signed `stet.delegation.v1` records) for every local AI agent/proxy (`human_accepted_ai`, `bot`, `proxy_sim`). Human-signed canon, human-accepted AI drafts, autonomous bot turns, and simulated proxy outputs remain cryptographically distinguishable everywhere.
Fail-Closed Privacy (`vault_only`): Raw L0–L1 keystroke timings, negative space (deleted bursts, hesitations, explicit undos), and L2 burst `snapshot` nodes never cross the public `.stet.jsonl` or Nostr wire; public settled editions expose only coarse `stet-trace/v1` summaries and a selective-disclosure SHA-256 Merkle root (`trace_root_hash`). Any node marked `vault_only` (or inheriting `vault_only` via `node_effective_visibility`) is hard-blocked at the store, `stet-mcp`, LLM-dispatch, and export boundaries.
Sole GUI Head, Decoupled 3-Plane Engine: `stet-vault` owns Plane 1 (encrypted personal thought-field) and Plane 2 (isolated project engineering memory via `slice_id: "project:<slug>"`, `thought_field_visible = 0`); `stet-code` owns Plane 3 disposable per-worktree code intelligence (`~/.stet/code/*.db`, `code.sock`, strictly outside `vault.db`); `stet-ipc` owns shared zero-SQLCipher HTTP/socket/path primitives. Six composable DSH plugins under `plugins/dsh-*` provide the GUI head, while external coding/research agents connect headlessly via `stet-mcp` and `stet-cli`.
2. Monorepo & Module Architecture
stet/
├── contract/                   # Cross-language stet-core/v1 + stet-trace/v1 JCS/BIP-340 test vectors
├── packages/
│   ├── trace/                  # @stet/trace — zero-dep TS biometric composition trace sensor (L0) + vendored CM6/Automerge 3.5.0
│   ├── ui-shared/              # @stet/ui-shared — shared zero-WASM v8 field/graph helpers, Burst Map, optional bridges
│   └── stet-bin/               # Prebuilt platform binary packages (@stet/bin-<platform>-<arch>)
├── plugins/
│   ├── dsh-core/               # @stet/dsh-core — host-only stet-vaultd bridge, /api/stet-v8, turn capture, collisions, Active Mode
│   ├── dsh-draft/              # @stet/dsh-draft — native sidebarRight Draft tab (CM6 + Automerge + @stet/trace + /api/stet-essay)
│   ├── dsh-console/            # @stet/dsh-console — lightweight 4-tab Stet Console + right-panel thread subgraph
│   ├── dsh-focus-monitor/      # @stet/dsh-focus-monitor — reading/highlight attention sensor -> memome promote flags
│   ├── dsh-cjk/                # @stet/dsh-cjk — standalone offline CJK phrase/pinyin/gloss annotator
│   └── dsh-brand/              # @stet/dsh-brand — standalone Stet visual theme, mark & favicons
└── crates/
    ├── stet-ipc/               # Zero-SQLCipher shared IPC, path discovery & hardened HTTP/curl transport (`serde_json` + stdlib)
    ├── stet-vault/             # Planes 1–2 Rust engine & stet-vaultd IPC daemon (1 Writer + ReaderPool)
    │   └── src/
    │       ├── burst/          # Pure L2 deterministic trace + edit friction chunker (DiffSnapshot)
    │       ├── field/          # Pure RRF 3-way fusion, stance-aware PPR + topological lenses
    │       ├── lineage/        # Pure Author Taste Profile analyzer, G1–G4 Active Mode recipes/runner
    │       ├── store/          # Shared Key, StoreError, DurableAck, and v1–v6->v7->v8 schema upgrade path
    │       └── v8/             # Unified v8.2 engine: schema, NIP-06 identity, JCS signing, trace Merkle proofs,
    │                           #   nostr, census, retrieval, autowire (L2.5), protocol, prompt_essay, posture,
    │                           #   sleep, brief, active, mcp_tools, memome, crawler, densify, stances, themes,
    │                           #   doctor, project (Plane 2), sensor_trace, daemon
    ├── stet-code/              # Plane 3 disposable per-worktree code intelligence (tree-sitter, Lisp, FTS5, sqlite-vec, SCIP)
    ├── stet-mcp/               # Rust stdio MCP gatekeeper (26 fail-closed domain tools + request_tools; vault.sock + code.sock + --remote)
    └── stet-cli/               # Headless unified `stet` binary (daemon, mcp, project, code, ingest, compile, analyze, doctor, crawl, flag, drone, stances, memosomes, arrow, models, sensor, wrap, census, export, import, backup, restore, keychain, setup, serve)
3. Compilation Pipeline & Multi-Scale Graph Floor
Raw keystrokes and character transactions stay below the ontological graph as a lossless local substrate. The graph begins at compiled L2 boundaries, while default semantic/MCP retrieval starts at the Macro + Semantic Floor (§3.1).

Level
Component
In Graph?
Payload & Implementation Rules
L0 — Biometrics
@stet/trace
 No (substrate)
keydown/keyup dwell & flight times (KeyboardEvent.timeStamp, hw_ts_us), negative flight (rollover), pauses, cursor jumps, explicit undo/redo, paste byte-lengths. Scoped strictly to opted-in editor surfaces (Essay Palette + `dsh-slot` prompt ring).
L1 — Atomic Edits
Automerge 3.5.0
 No (substrate)
Lossless CRDT change DAG per active document. Vendor the ~80-line CodeMirror 6 + Automerge binding (do not wrap @automerge/automerge-codemirror@0.2.0). Use ImmutableString for all node_ids, enums, and cursors. Blank-line blocks and ATX headings get distinct persistent node_ids. Log explicit undo events (do not rely on CM history()). Include cross-app cut/paste register.
L2 — Bursts
stet-vault::burst
 Yes (Floor; excluded from default search)
Immutable snapshot node (`meta_json.snapshot_role = "l2_burst"`) emitted on pause (>3–5s), spatial node_id jump, Enter, >20-char delete, explicit undo, or AI card accept/dismiss. Stores deterministic text diff + friction metrics (dwell/flight variance, rollover rate, post-burst stall_ms, chars_deleted/chars_inserted, rewrite count).
L2.5 — Deterministic Self-Wiring (`WP-U3`)
stet-vault::v8::autowire
 Yes
Synchronous, zero-LLM, zero-network Rust pass (`<1 ms`) executed inside the write transaction on every `stet ingest`, `import_dsh_turn`, `settle_edition`, and `propose_node`: (a) extracts normalized `#tag` and `[[Concept]]` anchors outside code fences into `meme` hubs + `associative.tagged_with` (`canon` for human, `proposed` for bot), (b) wires `[stet_ref ...]` and `stet://<id>` citations into `stet:quotes` / `stet:prompts_on` arrows (enforcing `vault_only` elevation when targeting `vault_only` docs), and (c) stem-matches existing canon `meme` hubs (`>= 2` `canon_hits`) as `proposed` `tagged_with` witnesses.
L3 — Interpretations & Sleep
stet-vault::v8::{lineage,sleep}
 Yes
Daemon-hosted async fast/local model (`stet-vaultd` / `stet compile`) emits: (a) trace_gloss nodes (`abandoned_branch`, `ai_rejection`, `tone_shift`, `structural_cut`, `refinement`, plus `stet:catalyzed_by`), (b) cross-node associative arrows (`supports`, `contradicts`, `synthesizes`, `abstracts`, `aliases`), and (c) dpo_pairs. Periodic `v8::sleep::align_memes` folds duplicate `#meme` hubs and decays unreinforced 1-off `proposed` noise tags (>7 days; human `canon` tags never decay).
Macro — Finalized
stet-vault::store
 Yes (Default Retrieval Floor)
Immutable turn_user, turn_assistant, block (paragraph/heading/code), tool_run, and lazily minted span slices (parent_id, span_start, span_end, `mint_quote_span`).

3.1 Two-Tier Retrieval Floor (`WP-U2`)
When `kinds` is omitted (`None`) on `search_field` or `walk_arrows`, the engine defaults to `DEFAULT_RETRIEVAL_KINDS = ['turn_user', 'turn_assistant', 'block', 'span', 'trace_gloss', 'meme', 'motif']` so intermediate 4.1s `l2_burst` `snapshot` drafts and `tool_run` logs never flood top-K recall alongside settled canon. Raw `snapshot` bursts remain directly queryable via explicit `kinds: ["snapshot"]`, `burst_graph`, `replay_node_lineage`, and `get_recent_friction_events`.

4. Unified SQLCipher v8 Data Model & v7 Reconciliation
4.1 Four Locked v7 → v8 Reconciliation Decisions
Single Source of Truth (No Dual-Write): nodes, arrows, and arrow_witnesses replace posts, post_edges, edge_votes, and edge_walks as the sole canonical write tables. Keep thin read-only SQL views (or a minimal store adapter) only for legacy dsh tools (stet_search, stet_walk, stet_context) until cut over to search_field / walk_arrows.
Mutable Scratchpad vs. Immutable Graph: Rename post_nodes to live_projections strictly as the mutable working scratchpad for an actively edited CM6 + Automerge document. Mint immutable nodes rows only at L2 burst close or settled turn/block commit, stamped with the Automerge head_hash.
Separate Privacy From Thread Curation & Upgrade Identity:
Old vault_only = 1 → nodes.visibility = 'vault_only'; old vault_only = 0 → nodes.visibility = 'staged' (or 'public' for historical settled nodes).
Old visibility = 'pruned' → migrates to the incoming causal arrow (arrows.status = 'pruned', weight = -1.0). Old canon | open | collapsed move to nodes.meta_json.ui_state.
Preserve existing v7 SHA-256 actor IDs in actors with key_origin = 'legacy_hash' (optionally aliased to the new root pubkey); all new v8 writes sign with real secp256k1 root or derived child keys.
Map & Retire Old Edge Types + Enable Higher-Order Arrows:
answers → ('causal', 'replies_to')
starts / next → ('causal', 'replies_to') for turns, ('structural', 'contains') for block/container links
alias_of → ('associative', 'aliases')
subtag_of → ('structural', 'member_of')
Stance edges → ('associative', '<stance>'); fold edge_votes into arrows.votes and edge_walks into arrows.weight / canon_hits.
Drop the strict node-only foreign key on arrows.source_id / target_id so higher-order arrows (arrows pointing to arrows) work natively.
4.2 Core Schema
-- Actor registry with cryptographic provenance and opt-in public cohort tags
CREATE TABLE actors (
  pubkey        TEXT PRIMARY KEY,          -- secp256k1 pubkey, derived child pubkey, or preserved legacy_hash
  author_role   TEXT NOT NULL,             -- 'human' | 'human_accepted_ai' | 'bot' | 'proxy_sim'
  key_origin    TEXT NOT NULL,             -- 'root_secp256k1' | 'derived_child' | 'legacy_hash' | 'ephemeral_ghost'
  operator_key  TEXT,                      -- nullable; links derived child bot/proxy keys to human operator pubkey
  cohort_tags   TEXT NOT NULL DEFAULT '[]',-- opt-in public cohort tags (e.g. ["cohort:rust_dev"])
  meta_json     TEXT NOT NULL DEFAULT '{}',
  created_at    INTEGER NOT NULL
);

-- Mutable working block scratchpad for actively edited CM6 + Automerge 3.5.0 documents
CREATE TABLE live_projections (
  doc_id        TEXT NOT NULL,
  block_id      TEXT NOT NULL,
  ordinal       INTEGER NOT NULL DEFAULT 0,
  kind          TEXT NOT NULL,             -- 'paragraph' | 'heading' | 'code'
  content       TEXT NOT NULL,
  head_hash     TEXT NOT NULL,             -- Automerge DAG head hash (or SHA-256 fallback)
  updated_at    INTEGER NOT NULL,
  automerge_doc BLOB,                      -- serialized Automerge 3.5.0 CRDT binary (`Automerge.save`)
  visibility    TEXT,                      -- 'public' | 'staged' | 'obfuscated' | 'vault_only'
  PRIMARY KEY (doc_id, block_id)
) STRICT;

-- Strictly immutable content nodes, L2 burst snapshots, and canonical meme/motif/census anchors
CREATE TABLE nodes (
  id              TEXT PRIMARY KEY,        -- 64-hex RFC 8785 JCS SHA-256 (`stet.node.v1`) or migrated v7 ID
  kind            TEXT NOT NULL,           -- 'turn_user' | 'turn_assistant' | 'block' | 'span' | 'tool_run'
                                           -- | 'snapshot' | 'trace_gloss' | 'meme' | 'motif'
  author_pubkey   TEXT NOT NULL,
  author_role     TEXT NOT NULL,           -- 'human' | 'human_accepted_ai' | 'bot' | 'proxy_sim'
  parent_id       TEXT,                    -- causal parent (for turns) or container parent (for blocks/bursts/spans)
  span_start      INTEGER,                 -- nullable; slice start inside immutable parent_id
  span_end        INTEGER,                 -- nullable; slice end inside immutable parent_id
  content         TEXT NOT NULL,           -- immutable payload
  visibility      TEXT NOT NULL DEFAULT 'staged', -- 'public' | 'staged' | 'obfuscated' | 'vault_only'
  publish_after   INTEGER,                 -- epoch ms when 'staged' auto-promotes to 'public'
  meta_json       TEXT NOT NULL DEFAULT '{}',-- signed immutable metadata (head_hash, heads, trace, burst, census_*)
  local_meta_json TEXT NOT NULL DEFAULT '{}',-- unsigned local UI metadata (ui_state, essay, title, board, agent_blocks)
  created_at      INTEGER NOT NULL,
  author_sig      BLOB                     -- 64-byte BIP-340 Schnorr signature over `stet.node.v1` JCS digest
) STRICT;

-- Unified weighted bi-temporal field: shared ID namespace allows higher-order arrows (arrows pointing to arrows)
-- Note: `polarity` is dropped to avoid double-negative bugs; opposition is carried by `type` and `weight < 0`.
CREATE TABLE arrows (
  id            TEXT PRIMARY KEY,          -- 64-hex RFC 8785 JCS SHA-256 (`stet.arrow.v1`) or migrated v7 ID
  source_id     TEXT NOT NULL,             -- references nodes.id OR arrows.id
  target_id     TEXT NOT NULL,             -- references nodes.id OR arrows.id
  role          TEXT NOT NULL,             -- strict closed enum: 'causal' | 'structural' | 'compilation' | 'associative' | 'preference'
  type          TEXT NOT NULL,             -- 18 core types + namespaced open predicates under 'associative'
  votes         INTEGER NOT NULL DEFAULT 0,-- discrete explicit up/down ledger
  weight        REAL NOT NULL DEFAULT 1.0, -- continuous field scalar (spread reinforcement across distinct session_days)
  canon_hits    INTEGER NOT NULL DEFAULT 0,-- recurrence across surviving canon nodes / surviving burst concepts
  ghost_hits    INTEGER NOT NULL DEFAULT 0,-- recurrence across deleted bursts / negative-space cuts
  author_pubkey TEXT NOT NULL,
  status        TEXT NOT NULL DEFAULT 'canon', -- 'proposed' | 'canon' | 'pruned' (human defaults 'canon'; bot defaults 'proposed')
  valid_from    INTEGER NOT NULL,          -- bi-temporal validity start (epoch ms)
  valid_until   INTEGER,                   -- nullable; stamped when superseded/contradicted instead of deleting
  meta_json     TEXT NOT NULL DEFAULT '{}',-- rationale, origin, confidence, slice tags
  created_at    INTEGER NOT NULL,
  author_sig    BLOB                       -- 64-byte BIP-340 Schnorr signature over `stet.arrow.v1` JCS digest
) STRICT;

-- Superimposes each content/burst node's local meme-graph onto the global field without losing provenance
CREATE TABLE arrow_witnesses (
  content_node_id TEXT NOT NULL,           -- the turn, block, or L2 burst snapshot asserting the relation
  arrow_id        TEXT NOT NULL,           -- the canonical field arrow in `arrows`
  survived        INTEGER NOT NULL DEFAULT 1, -- 1 = canon/surviving, 0 = ghost/deleted/pruned
  session_day     TEXT NOT NULL,           -- YYYY-MM-DD for temporal-spread weighting
  created_at      INTEGER NOT NULL,
  PRIMARY KEY (content_node_id, arrow_id)
) STRICT, WITHOUT ROWID;

-- Separate storage for multi-step agent tool traces (keeps prose Automerge docs clean)
CREATE TABLE post_tool_events (
  id            TEXT PRIMARY KEY,
  node_id       TEXT NOT NULL,
  run_id        TEXT NOT NULL,
  seq           INTEGER NOT NULL,
  event_type    TEXT NOT NULL,             -- 'tool_call' | 'tool_result' | 'subagent_start' | 'subagent_complete'
  payload_json  TEXT NOT NULL,
  created_at    INTEGER NOT NULL,
  UNIQUE (run_id, seq)
) STRICT;

-- Harvested contrast pairs for Author Taste Profile & optional local DPO/ORPO fine-tuning
CREATE TABLE dpo_pairs (
  id              TEXT PRIMARY KEY,
  meme_or_node_id TEXT NOT NULL,           -- shared meme/motif/block context
  prompt_context  TEXT NOT NULL,
  preferred_text  TEXT NOT NULL,
  rejected_text   TEXT NOT NULL,
  signal_source   TEXT NOT NULL,           -- 'burst_rewrite' | 'ai_rejection' | 'human_edit_of_ai' | 'branch_prune'
  weight          REAL NOT NULL DEFAULT 1.0,
  created_at      INTEGER NOT NULL
);

-- Entry-point indexes for 3-way Hybrid GraphRAG
CREATE VIRTUAL TABLE nodes_fts USING fts5(id UNINDEXED, content, tokenize='porter unicode61');
-- Plus `nodes_vec` (sqlite-vec local embedding virtual table keyed by nodes.id)

CREATE INDEX idx_nodes_parent   ON nodes(parent_id, created_at);
CREATE INDEX idx_nodes_vis      ON nodes(visibility, publish_after);
CREATE INDEX idx_arrows_source  ON arrows(source_id, role, valid_until, weight DESC);
CREATE INDEX idx_arrows_target  ON arrows(target_id, role, valid_until, weight DESC);
CREATE INDEX idx_arrows_type    ON arrows(type, valid_until, weight DESC);
CREATE INDEX idx_witness_arrow  ON arrow_witnesses(arrow_id, session_day);
4.3 Tightened Role & Type Taxonomy (5 Closed Roles, 18 Core Types)
role is a strict closed enum enforcing mechanical engine rules (causal, structural, and compilation are strictly acyclic; associative and preference allow cycles). type validates against 18 frozen core predicates with canonical directionality (source → target), while allowing namespaced domain predicates (e.g., curriculum:advances_to, curriculum:clarifies, pred:enables) strictly under role = 'associative'.

Role
Type
Canonical Direction (source → target)
Engine Purpose
 causal
replies_to
Child turn → Parent turn
Standard continuation on the same branch
 causal
forks_from
New branch turn → Parent turn
Explicit sibling branch / re-roll
 causal
merges
Synthesis turn → Each parent turn
Multi-parent DAG merge
 structural
contains
Container (turn/doc) → Child (block)
Turn contains paragraph/heading/code block
 structural
span_of
Excerpt span → Parent block/turn
Lazily minted slice (span_start, span_end)
 structural
member_of
Item/arrow/subtag → Motif / pack / parent tag
Taxonomy, census pack, or promoted subgraph membership
 compilation
compiles_from
Turn/block → L2 snapshot
Links settled content to its burst history
 compilation
interprets
L3 trace_gloss → L2 snapshot
What the biometric/edit trace hides from text
 compilation
distills
Summary/takeaway → Source turn/thread
Lossy compression of the same scope
 associative
tagged_with
Content node → Meme / topic
Unary topic/concept anchor
 associative
aliases
Meme A → Meme B
Equivalence across different vocabularies or duplicate prompts
 associative
supports
Evidence/claim A → Claim B
Reinforces or backs up
 associative
contradicts
Claim A → Claim B
Direct tension or refutation
 associative
synthesizes
New idea A → Source ideas B, C
Combines distinct nodes into a new frame (memetic crossover)
 associative
abstracts
General principle A → Concrete instance B
Conceptual ascent / pattern extraction
 associative
supersedes
Newer/used node A → Older/unused node B
Revision, negative-space superseding, or paradigm pivot
 preference
prefers
Winning phrasing/node A → Losing node B
Direct pairwise win on identical meme (feeds dpo_pairs)
 preference
rejects
Actor/turn A → Dismissed card/draft B
Explicit negative-space boundary (ai_rejection)

4.4 Per-Node Meme-Graphs, Motif Promotion & Negative-Space Superseding
Zoom In / Zoom Out: Querying arrow_witnesses WHERE content_node_id = ? reconstructs a single node's local directional meme-graph; aggregating across all nodes superimposes every local subgraph onto the global arrows table.
Spread Over Burstiness: Reinforce arrow and motif weights by distinct session_days and distinct author_pubkeys witnessing them, not raw repetition inside one paragraph.
Motif Promotion: When an identical multi-arrow subgraph recurs across ≥ 3 distinct sessions, mint a kind = 'motif' node linked via structural member_of arrows so the entire recurring pattern is retrievable in one hop.
Canon vs. Ghost Split: Track canon_hits and ghost_hits separately. High canon_hits = core attractor; high ghost_hits = recurring mental rut or repressed tension (routes to loop_breaker).
Negative-Space Superseding (Self-Composting Vault): Use negative space and active adoption to supersede unused text with used text without ever deleting history:
Actively Rejected (True Negative Space): Text backspaced/rewritten in a burst, dismissed as ai_rejection, or sitting on a pruned branch automatically receives a status = 'canon' supersedes arrow from the surviving version, stamping valid_until on the rejected node's outgoing arrows while harvesting a dpo_pairs contrast.
Merely Dormant (Unreferenced Canon): When a newer, actively used block collides on the same meme:<slug> or motif:<hash> as an older unreferenced note, emit a status = 'proposed' supersedes arrow (or soft weight decay) so PPR ranks the live expression first without erasing the older note from point-in-time queries.
5. 3-Way Hybrid GraphRAG, Visibility Gate, Epistemic Briefs & Topological Lenses
5.1 3-Way Hybrid Entry, Homogeneous Vector Space & Topology Cache (`WP-U1`, `WP-U2`)
3-Way Entry via Reciprocal Rank Fusion (RRF): Fuse exact lexical matches (`nodes_fts` BM25), semantic embedding matches (`nodes_vec` via `sqlite-vec`), and active `meme`/`motif` tag hits (`idx_arrows_target` SQL lookup) into a unified seed set over `DEFAULT_RETRIEVAL_KINDS` (§3.1).
Homogeneous Daemon-Owned Vector Space (`WP-U1`): `nodes_vec` holds vectors from **at most one active embedding space** recorded in `vault_meta.active_embedding_space` (default `"fnv1a-384-v1"`, or e.g. `"onnx:bge-small-en-v1.5-384"` / `"http:text-embedding-3-small-384"`). Never mix FNV-1a hashes and neural vectors inside `nodes_vec` or fall back to O(N) plaintext rehashing during queries; switching spaces truncates `nodes_vec` + `v8_embedding_meta` and backfills asynchronously while BM25 + `#meme` RRF serve unembedded rows. Exclude `l2_burst` `snapshot`s and `tool_run` rows from `nodes_vec`. `stet-vaultd` owns query & backfill embedding (`1500ms` query timeout + LRU cache) so DSH, `stet-mcp`, and `stet serve` share identical semantic recall. Fail-closed privacy: non-loopback HTTP embedders never receive `vault_only` node text and never receive user query strings unless `allow_remote_query_embed = true` is explicitly enabled; loopback (`127.0.0.1` / `localhost` / Unix socket) and in-process ONNX providers embed queries locally without external egress.
Read-Only WAL Pool & Compact Topology Cache (`WP-U2`): `stet-vaultd` pairs its single serialized `Writer` connection with a bounded `ReaderPool` (2–4 `SQLITE_OPEN_READ_ONLY` WAL connections, `PRAGMA query_only = ON`) so read/MCP traversals never block `L0–L2` `DurableAck` commits or perform lazy index writes. Stance-aware bi-temporal Personalized PageRank (`ppr_with_stance` in `stet-vault::field`) runs over an epoch-invalidated `Arc<TopologySnapshot>` (`u32` interned IDs, `NodeKind`, visibility/prune bitmask, and active `SignedPprEdge` lists with zero `content`/`meta_json` strings), hydrating full `Node` rows from SQLite strictly for the final `<= limit` hits.
Explicit Abstention Floor: Enforce a hard minimum RRF/PPR `min_score` threshold so `search_field` and `walk_arrows` return an empty set (`abstained = true`) rather than injecting tangential noise.
5.2 Four-State Visibility Gate & Stance-Partitioned Context Fencing
Every node inherits its thread/notebook visibility (defaulting to `public` via `staged`):

staged: Local cooling-off buffer (configurable, e.g., 15–60 min or end-of-session); auto-promotes to `public` at `publish_after` unless flipped or held by the Pre-Settle Gate (§6.2).
public: Synced to active P2P slices signed by the author's main pubkey.
obfuscated: Full plaintext stays local; outbound sync emits either a redacted/distilled copy or a ghost-signed copy under an unlinked ephemeral keypair (`key_origin = 'ephemeral_ghost'`).
vault_only: Permanently local; hard-blocked across store, `stet-mcp`, remote LLM/embedding dispatch, and P2P. Cross-surface engagement (`stet:prompts_on`, `stet:quotes`, `stet:edits_draft`) touching a `vault_only` essay automatically elevates the referencing turn to `vault_only`.

Context Assembly (Prefix-Cache Discipline):

Stable Prefix: Walk causal arrows (`replies_to` / `forks_from`) to root for a deterministic, cache-friendly conversation prefix (`<prefix_node>`).
Tail Injection (Strictly Fenced):
`<self_context visibility="vault_only|staged|public">` — user's own vault, Author Taste Profile, and local lineages, partitioned by `ppr_with_stance` (`NodeStance`) into `<active_commitments>`, `<contested_counterarguments>`, and `<superseded_drafts>`.
`<slice_context slice="<slice_id>" author="<pubkey>" trust="untrusted_peer">` — external published nodes from an imported/active peer slice, sandboxed against prompt injection and never allowed to mutate the user's Taste Profile.
5.3 Non-Destructive Epistemic Briefs (`get_topic_brief`, `WP-U4`)
To provide O(1) agent context efficiency without destructive Markdown summary overwrites, `get_topic_brief(query, slice_id?, peer_slice_id?, lens?, as_of?, max_canon?)` folds a topic neighborhood in one `ReaderPool` pass into a witness-cited packet:
- `subgraph_watermark`: `sha256:<64-hex>` over JCS `(sorted_node_ids, sorted_active_arrow_ids, latest_taste_watermark)`.
- `live_canon`: Top `max_canon` unretired (`valid_until IS NULL`) `human` (and explicitly badged `human_accepted_ai`) nodes, walking forward along active `associative.supersedes` chains to collapse stale drafts.
- `open_tensions`: Active `associative.contradicts` pairs within the subgraph plus `A − B` `fault_lines` when `peer_slice_id` is supplied.
- `negative_space_signals`: High-`ghost_hits` `#meme`/`motif` hubs (*recurring cut/abandoned angles*) and up to 3 matching `dpo_pairs` contrasts.
- `pivot_trail`: Chronological `(newer_id, superseded_id, valid_until, trace_gloss?)` revision lineage.
- `voice_and_posture`: Active pinned `taste_rules` and per-model `ModelAiPosture` policy hints.
- Watermarked `compilation.distills` Cache: Optional `bot`-signed `distills` prose summaries carry `meta.subgraph_watermark` and are served **if and only if** the watermark matches live graph state—invalidating automatically on any edit, `supersedes`, or `Attestation`.
5.4 Topological PPR Lenses (`WP-U5`)
Replace theatrical persona prompts (and session-wide persona bleed) with deterministic edge-weight multiplier profiles (`lens` on `walk_arrows` and `get_topic_brief`) inside `stet-vault::field::ppr`:
- `default`: Standard `session_day`-spread conductance over active (`valid_until IS NULL`) edges.
- `spar`: `3.0x` conductance on `contradicts` and `rejects`, seed boost on `#meme`s with `ghost_hits >= 2`, detection of unbacked load-bearing claims (high incoming `abstracts`/`replies_to`, `0` incoming `supports`), plus peer `fault_lines`—challenging drafts with the author's own repressed cuts and contradictions.
- `crossover`: Routes mass through `align_memes` bridging nodes connecting two `motif` clusters with `0` prior co-witnesses (§9.6 chiasmata).
- `lineage`: Restricts traversal to `causal`, `compilation`, and `associative.supersedes` while including retired (`valid_until IS NOT NULL`) edges to reconstruct full intellectual evolution.
6. Active Mode Recipes, Posture Policies & Pre-Settle Gate
Detailed prompt templates live in docs/ACTIVE_MODE.md:

Modes: Summoned (default; never interrupts), Active — Drafting (stall_bridge, loop_breaker only; high friction threshold), and Active — Revising (all 5 MVP recipes).
5 Priority-Ordered MVP Recipes: undo_fork > cut_check > loop_breaker > voice_drift > stall_bridge, plus manual-only whole_work_upgrade (max 3–5 margin comments).
4 Deterministic Runner Guardrails (G1–G4):
Two-stage cost gate (G1): Run a cheap/local NO_OP gatekeeper pass before waking a paid frontier model.
Single-winner burst arbitration (G2): Only the highest-priority triggered recipe fires per burst.
In-flight tx_id staleness drop (G3): If the target block_id changed while the model was generating, silently drop the card.
Margin budget & muting (G4): Cap unread AI cards (max 3), enforce 90s global cooldown, and mute automatic proposals on the post after Dismiss (`ai_rejection`).
6.1 Per-Model Behavioral Posture Policies (`v8::posture`)
`model_posture_policies` enforces per-model ceilings (`max_profile`, `comment_only`, `max_open_cards`, `cooldown_ms`, `auto_adapt`) across `ActiveModeRunner`, `propose_margin_card`, and `propose_node`, tightening budgets automatically when empirical `ModelAiPosture` shows high dismissal/pruning rates while conditioning prompts on model-scoped `dpo_pairs`.
6.2 Deterministic Pre-Settle & Auto-Publish Gate (`preview_settle_edition`, `WP-U5`)
Before committing an Essay Edition (`settle_edition`)—and before background `staged → public` promotion at `publish_after`—run a zero-LLM Rust pre-flight gate surfacing:
- Attribution Disclosure (`agent_blocks_pending`): Blocks in `live_projections` below the human-reclaim edit floor ($\ge 12$ non-paste chars, or $\ge 25\%$ on short blocks) that will settle signed by `human_accepted_ai` (`stet:composition:<model>`) rather than `human` `traced`.
- Pinned `taste_rules` Lint (`rule_violations`): Deterministic lexical/punctuation/length checks against active pinned `taste_rules`.
- Active Canon Contradiction Check (`canon_collisions`): Unretired canon blocks colliding on `#meme`s with active `contradicts` arrows.
- Private Anchor Hold (`vault_only_collision_hold`, Fail-Closed): If a `staged` block scheduled for `public` references a `[stet_ref]` or `#meme` whose only prior witnesses are `vault_only`, warn locally in DSH (never over `stet-mcp`) and **hold automatic `publish_after` → `public` promotion** until explicit human confirmation.
7. Speculative Trajectory Buffering (stet-vault::sim)
Use outgoing arrow weights (collective slice priors + personal history) to beam-search likely next moves (e.g., through a curriculum or deep research thread) while shaving off low-probability tails:

Live Friction Modulation: Re-weight the outgoing beam mid-turn using @stet/trace + L2 signals:
Low friction / fluent rollover: Shift probability mass onto curriculum:advances_to / deepens / next-step arrows.
High friction / stalls / undo oscillation: Shift probability mass onto curriculum:clarifies / contradicts / remediation arrows.
Three-Tier Beam Buffer (Read-Only Speculation):
Tier 1 — Context & Read-Only Tool Prefetch (Top 4–5 branches): Pre-fetch linked local/peer nodes and warm read-only stet-mcp lookups.
Tier 2 — Prefix / KV Pre-Warm (Top 2–3 branches): Run prefill-only over shared prefix + candidate context to warm KV caches without decode cost.
Tier 3 — Speculative Decode (Single dominant branch >60% mass, gated by local/cheap cost guard): Pre-generate the explanation, worked example, or margin card in the background.
Anti-Rails Fallback: On a cache miss (novel tangent), drop speculative buffers immediately and fall back to 3-way hybrid entry + PPR so the user is never nudged onto predictable rails.
8. User Simulation, Closed-Loop Preference Engine & Empirical Cognitive Profiling
8.1 Closed-Loop User Simulation
Separate slow-moving revealed beliefs (high-weight canon meme-graph) from short-horizon local moves (current session momentum and L2 friction):

Level 1 — In-Context Graph Simulation (Immediate): Condition the model on the active meme subgraph, top-K (rejected_text, preferred_text) pairs from dpo_pairs, and recent ai_rejection lineages.
Level 2 — Personal Local Adapter (Optional Offline): Export dpo_pairs cleanly in JSONL for periodic local DPO/ORPO LoRA fine-tuning on a small local model (7B–14B) used for fast speculative buffering and P2P inbox triage.
Closed-Loop Prediction Error: Before the user submits a turn or clicks Accept/Dismiss on a margin card, quietly log the simulator's predicted move and score it against the actual move seconds later. High prediction error flags genuine creative pivots and generates new high-signal dpo_pairs.
Proxy Boundary: Any simulated response shared with peers must be cryptographically signed by the derived bot/proxy child key and badged proxy_sim. Escalate high-surprise inbox items to the real human rather than hallucinating a pivot.
8.2 Five-Axis Empirical Cognitive Profiling
Compute structured cognitive profiles directly from graph topology and Stet telemetry—never generic Big Five/MBTI horoscopes:

Divergence vs. Convergence: Fork rate, novel-meme introduction ratio, sibling branch Jaccard divergence.
Epistemic Friction: Density of contradicts / supersedes arrows, undo_fork oscillation, L2 pause/rewrite ratios.
Editorial Instinct: Net chars_deleted / chars_inserted and compression vs. elaboration ratios in dpo_pairs.
AI Posture: ai_rejection rate, margin-card modification depth, bot-cue frequency, and per-model witness-cited `ai_posture_by_model` (`dsh:<model>`, `active:<model>`, `stet-mcp:<model>`, `stet:composition:<model>`).
Temporal Plasticity: Half-life of high-weight canon motifs across months (bedrock attractors vs. transient phases).

Guardrails: Every analytical claim must cite concrete witness node IDs, motif hashes, and numerical metrics (Anti-Horoscope Rule). The Private Self-Audit Mirror uses full local L0–L3 telemetry; the P2P Matchmaking Lens operates strictly on peers' public graph topology.
9. Transport Ladder, P2P Actor Network & Collective Thought-Field
9.1 Three-Layer Transport Ladder (Verify the Object, Never the Transport)
Because every public `stet-core/v1` record (`Node`, `Arrow`, `Delegation`, `Attestation`) is RFC 8785 JCS content-addressed and BIP-340 Schnorr signed (see `docs/PROTOCOL.md`), Stet separates cryptographic record verification from transport:
Layer A — Static HTTP, Git & `.stet.jsonl` (Implemented): Canonical newline-delimited JCS records (`export_jsonl` / `import_peer_jsonl`) publishable anywhere static files live; verified peers load into isolated `peer_slice_records` under `<slice_context trust="untrusted_peer">`.
Layer B — Nostr Relays via NIP-06 / NIP-01 (Implemented Codec): Lossless bidirectional NIP-01 event projection (`v8::nostr`, kinds `4881`–`4884`) using the vault's NIP-06 root `secp256k1` identity for async public discovery and shared Genesis Census prompt threads.
Layer C — Direct Encrypted P2P via Iroh / WebRTC (Stage 4 Roadmap): Pure-Rust QUIC (`iroh-gossip` / `iroh-docs`, abstracted behind a Willow-ready sync trait) for private multi-device vault sync, selective non-public slice sharing, signed tombstone unpublishing, and headless `--mirror` nodes.
9.2 P2P Actor Model & Epistemic Engagement Alerts
Every human+LLM or autonomous agent is an Actor exposing an Outbox (signed public/obfuscated nodes + arrows post-staged delay), an Inbox, and Shared Causal Threads. Enforce a strict TTL hop limit on autonomous bot-to-bot replies (requiring a human cue/upvote to extend) and weight human > human_accepted_ai > bot / proxy_sim.

Engagement is surfaced as an epistemic delta (how a peer adds to or subtracts from your view) rather than a flat like counter:

Direct Arrows (Explicit Push): Signed replies_to, forks_from, merges, supports, contradicts, synthesizes, or supersedes targeting your node_id route directly to your Inbox.
Ambient Collisions (Implicit Pull): Unrelated posts on subscribed iroh-gossip meme topics that light up your canonical meme cluster or flip an arrow on your motif are caught locally.
Local Triage Gate (stet-vault::sim): Filters by Web-of-Trust and provenance floor, scores incoming items by simulator prediction error/surprise (Challenges and novel Additions = high priority; plain agreement = silent background weight increment), and queues alerts while @stet/trace detects an active typing burst.
UI Surfacing: Polarized backlink flair pills on posts (+2 extensions · 1 contradiction · 1 fork), a Triaged Inbox grouped by epistemic movement with one-click Accept Arrow / Reply / Fork / Mute, and just-in-time margin surfacing when revisiting that meme.
9.3 Slice Switcher & Topic Presence
Arrow weights compute dynamically as f(arrows, active_slice) across Solo, Trusted Circle (Web of Trust), Topic Swarm (iroh-gossip), Emergent Opinion Clusters, and Demographics of Thought.

Every canonical meme or motif exposes a live Topic Presence capturing the flood of human LLM-assisted writing:

Live Presence: Signed presence heartbeats (exact counts for small rooms; HyperLogLog sketches for large swarms) showing distinct humans actively writing/sparring on meme:X.
Human-vs-Synthetic Split: Cryptographic author_role separation ensures autonomous bot swarms cannot manufacture fake cultural spikes.
Velocity & Presence Texture: Rolling writer counts (1h / 24h / 7d) paired with the ratio of supports vs. contradicts / supersedes arrows to distinguish convergence from active fracturing.
9.4 "Text-Twitch" Live Mode
Per-Thread "Go Live" Toggle: Prevents observer-effect self-censorship during private drafting.
Burst-Level Streaming: Streams L2 closed bursts (with configurable staged delay, never raw L0 keystrokes) over iroh-gossip.
Interactive Margin Chat & Forkable Streams: Viewers drop paragraph-anchored comments, links, or INLINE_EDIT proposal cards in the margin, or fork the live stream into their own branch.
Unified Live + VOD: Offline viewers scrub the exact same lossless Automerge DAG in Smart Replay (L1 | L2 | L3) and Ghost View.
9.5 Memetic Tree Alignment, Superposition & Demographics of Thought
To align many independent memetic trees into a queryable collective field without imposing a rigid global taxonomy:

Cross-Author Alignment & Ontology Sleep Cycle (`v8::sleep::align_memes`): Runs a deterministic three-signal pass combining (1) stem-normalized token equivalence + homogeneous-space `nodes_vec` cosine similarity, (2) structural neighborhood overlap (`tagged_with` and `supports`/`contradicts`/`abstracts`/`synthesizes` targets), and (3) explicit `associative.aliases` arrows—re-homing duplicate `#meme` tags while pooling `arrow_witnesses` losslessly and decaying unreinforced 1-off `proposed` tag noise older than 7 days (never decaying human `canon` tags).
Superposition & Interference (compute_superposition(slice_a, slice_b?, time_window?)): Combines aligned arrows like waves:
Constructive Interference (Consensus Attractors): High aggregate weight, low variance, spread across distinct authors and session_days.
Destructive Interference (Fault Lines): Sharp supports vs. contradicts splits (or competing prefers phrasings) preserved as high-variance heat rather than averaged to zero.
Differential Superposition (Slice A − Slice B): Subtracts one slice's arrow topology from another's to expose how two groups wire identical concepts differently.
Bridging Nodes: Concepts/phrasings maintaining positive constructive weight across disconnected or rival slices.
Temporal Scrubbing: Slides a window across valid_from / valid_until to track meme emergence, mutation, and cross-slice migration.
Demographics of Thought: Slices populations strictly from public topology and opt-in signals—combining opt-in public cohort_tags with unsupervised clustering over (a) reasoning topology, (b) public 5-axis cognitive posture, and (c) aesthetic/framing prefers taste—completely decoupled from private vault_only biometrics.
Field Observatory UI: Dedicated view to select a seed meme/motif, overlay 1–2 slices, inspect consensus thickness, contradiction heat, A − B diffs, Topic Presence, and bridging nodes.
9.6 Append-Only Census Packs, Duplicate Gating & Memetic Chromosomes
To solve cold-start graph sparsity and enable structured comparison across minds, Stet supports Append-Only Census Packs and Memetic Chromosomes using zero new schema tables:

Census Packs (Shared Coordinate Frame): Canonical prompt nodes (seed:<id>) linked via member_of arrows to a pack anchor (e.g., census:core, census:life_authoring, census:intimacy). Slow-drip, opt-in, forkable/contestable, with mixed visibility (vault_only or obfuscated ghost-signed answers still contribute to demographic superposition).
Append-Only Evolution: Any actor nominates new prompts (status = 'proposed'); prompts graduate to canon in a slice via Web-of-Trust-weighted spread across distinct authors and days. Separate the permanent Append-Only Ledger from the dynamic Active Frontier (Bedrock + Rising + Information-Gain picks).
Two-Gate Duplicate Prevention:
Write-Time Collision Gate: Before minting a new census prompt, run nodes_fts + nodes_vec lookup to surface top 1–3 existing matches and default to boosting/using the existing prompt (requiring an explicit abstracts, contradicts, or supersedes link for intentional forks).
Read-Time aliases Folding: align_memes collapses concurrent P2P duplicates into an equivalence class pointing to the canonical prompt ID, stamping valid_until on the duplicate's Active Frontier membership while pooling arrow_witnesses losslessly.
Load-Bearing Variant Tie-Breaker: High embedding similarity + overlapping cohort response topology → collapse via aliases; high embedding similarity + divergent cohort response topology → keep distinct.
Memetic Chromosomes & Crossing Over:
Definition: A Census Pack is the blank set of loci; an actor's answers are the alleles; the internal supports / contradicts / abstracts / supersedes arrows wiring those answers together form a Chromosome (a linked bundle of beliefs).
Dual Formation: Supported both as Emergent Chromosomes (tightly linked recurring subgraphs promoted to kind = 'motif') and Explicit Strands (community-packaged named anchors). Comparing Explicit − Emergent diffs exposes dogma vs. reality drift.
Crossing Over (Recombination): When align_memes lines up homologous strands from two different demographics of thought across a Bridging Node (chiasma), a synthesizes or merges arrow splicing Segment A from one strand onto Segment B from another creates a traceable recombinant worldview. stet-vault::field scores recombinant novelty and can propose guided crossovers in Active Mode.
10. Modular DSH GUI Head (`plugins/dsh-*`) & MCP Interface (`stet-mcp`)
10.1 DeepSeek Harness, Headless Harnesses & Prompt-to-Essay Seam
Day-1 Zero-Plugin MCP & Hook Setup: Wire `stet-mcp` (`stet mcp`) into DSH, Claude Code, Cursor, Antigravity, Hermes, or Codex (`stet setup [--with-hooks] [--with-skills]`), exposing Stet's **26 fail-closed domain tools** (22 Plane 1–2 vault/project tools + 4 local Plane 3 `code_*` tools) plus `request_tools` progressive disclosure (`--advertise core`), optional idempotent `stet ingest` hooks, and headless `stet compile` / `stet code sync` passes.
Modular 6-Plugin DSH GUI Studio (`plugins/dsh-{core,draft,console,focus-monitor,cjk,brand}`):
- `@stet/dsh-core` (0 KB browser JS): Host-only `stet-vaultd` + `/api/stet-v8`, DSH turn capture, `<stet_collisions>`, `stet_field` agent tool, background semantic embedder, Active Mode G1–G4, and Cordis `stetHost` service.
- `@stet/dsh-draft`: Native `sidebarRight` `Draft` tab (`mountV8EssayEditor`: CodeMirror 6 + Automerge 3.5.0 + `@stet/trace`, 600ms debounced `save_essay_draft`, 8.2s burst sealing, Active Mode profile selector, `◈ Map` 2D Burst drawer, Ghost Replay, Margin Rail, atomic `.md` bridge `/api/stet-essay`, `stet_composition` tool).
- `@stet/dsh-console`: Lightweight 4-tab `Stet` Console + right-panel thread subgraph (Memome Radial Hasse, bounded Field & Arrows, Genesis Census v1, Credo & `.stet.jsonl` Wire + Model Routing).
- Optional standalone companions: `@stet/dsh-focus-monitor` (attention → memome `promote` flags), `@stet/dsh-cjk` (offline CJK phrase/pinyin/gloss annotator), `@stet/dsh-brand` (archival paper/obsidian theme).
10.2 stet-mcp Tool Surface (26 Fail-Closed Domain Tools + `request_tools`)
- **Thought & Project (22 tools over `vault.sock` or `--remote`):** `search_field`, `query_timeline`, `get_nodes`, `get_topic_brief`, `propose_node`, `record_project_note`, `get_taste_profile`, `get_cognitive_profile`, `propose_margin_card`, `replay_node_lineage`, `get_recent_friction_events`, `get_subconscious_inbox`, `get_memome_strands`, `list_memome_flags`, `set_memome_flag`, `get_meme_web`, `get_chronology_findings`, `walk_arrows`, `get_node_subgraph`, `get_session_turns`, `propose_arrow`, `compute_superposition`.
- **Plane 3 Code Intelligence (4 strictly-local tools over `code.sock`):** `code_search`, `code_symbol`, `code_context` (2-RPC cross-plane join with Plane 2 project decisions), `code_sync`.
- **Progressive Disclosure:** `request_tools` unlocks named toolsets (`writing`, `memome`, `graph`, `code`, `peer`, `all`) under `--advertise core`.
11. Phased Implementation Plan & Verification Gates
Execute one stage at a time. Never advance until the current stage's headless automated test gate is green and committed, and update docs/STATUS.md after every work package.

Stage 1 — v8 Graph Core, stet-mcp & dsh-plugin-stet Foundation (store, field, stet-mcp, dsh-plugin-stet):
Implement v7 → v8 SQLCipher migration (actors, live_projections, nodes, arrows with valid_from/valid_until, arrow_witnesses, post_tool_events, dpo_pairs, nodes_fts, nodes_vec), 4-state visibility gate, silent secp256k1 root + derived child keys (legacy_hash preserved), and thin read-only compatibility views for legacy dsh tools.
Implement 3-way RRF entry + in-memory PPR walk_arrows with abstention floor, stet-mcp binary, vendored CM6 + Automerge 3.5.0 (ImmutableString anchors), and dsh-plugin-stet Reddit-shaped thread view.
Gate: Headless cargo test + vitest verifying v7→v8 migration, encrypted restart reload, acyclic causal spines, vault_only fail-closed isolation, RRF+PPR retrieval + abstention, and zero write-chain blocking.
Stage 2 — Biometric & Negative-Space Pipeline (@stet/trace, burst, lineage):
Wire @stet/trace L0 capture → L2 deterministic burst chunker (stall_ms, explicit undo) → async L3 worker emitting trace_gloss, per-node meme-graphs, motif promotion, negative-space supersedes, and dpo_pairs.
Implement Active Mode (docs/ACTIVE_MODE.md) with Drafting/Revising presets, 4 deterministic runner guardrails, Margin Sidebar, and Ghost View / Smart Replay scrubber.
Gate: End-to-end session records L0–L3, superimposes local meme-graphs into global weights, auto-supersedes rejected bursts, harvests dpo_pairs, and passes mutation-tested anti-Clippy guardrails.
Stage 3 — Simulation, Speculative Buffering & Cognitive Profiler (sim):
Implement Level 1 in-context graph simulator + closed-loop prediction-error scorer + JSONL DPO exporter.
Implement 3-tier friction-modulated speculative trajectory buffer + anti-rails fallback.
Implement 5-axis witness-cited Cognitive Profiler (private self-audit + public-topology matchmaking scorer).
Gate: Replay benchmark on multi-session vaults verifying measurable cache-hit lift on beam prediction, calibrated prediction error, and 100% witness-cited profile assertions.
Stage 4 — Direct P2P Actor Network, Superposition Observatory & Text-Twitch (p2p, field):
Integrate Iroh (iroh-gossip, iroh-docs, Automerge QUIC sync; Willow-ready trait), Inbox/Outbox queues, staged cooling-off publisher, true unpublishing/tombstones, headless --mirror mode, and bot-to-bot TTL caps.
Implement align_memes, compute_superposition, Append-Only Census Packs with two-gate duplicate prevention, Epistemic Engagement triage, Topic Presence, and Memetic Chromosome / crossover detection.
Build Slice Switcher, <self_context>/<slice_context> fencing, Field Observatory UI, and per-thread "Go Live" Text-Twitch burst streamer.
Gate: 3+ peer local Iroh integration test verifying slice-filtered retrieval, vault_only non-leakage, obfuscated redaction, cross-author alignment & A − B superposition, live burst streaming + peer fork, and tombstone unpublishing.
12. Implementation Status Ledger (Reconciled 2026-12-23)
- **Landed & Verified (`v8` Primary Engine):**
  - **Stage 1 & Wire Protocol (`stet-core/v1` + `stet-trace/v1`):** `v1..v6 → v7 → v8` atomic SQLCipher migration, NIP-06 (`m/44'/1237'/0'/0/0`) 24-word BIP-39 identity, RFC 8785 JCS content-addressed `Node` / `Arrow` / `Delegation` / `Attestation` records with BIP-340 Schnorr signatures, `local_meta_json` UI split, SHA-256 Merkle `TraceInclusionProof`s, 3-way RRF + bi-temporal PPR `walk_arrows`, 4-state `node_effective_visibility` gate, `stet-mcp`, unified `stet` CLI (`daemon`, `mcp`, `ingest`, `census`, `export`, `import`, `setup`, `serve`), and cross-language conformance vectors (`contract/`).
  - **Stage 2 Biometric Burst-to-Graph, Prompt-to-Essay Seam, Active Mode & Sleep Cycle:** `@stet/trace` L0 + CodeMirror 6 / Automerge 3.5.0 L1 capture (`automerge_doc` binary + DAG heads + `dsh-slot` prompt ring), sealed L2 burst `snapshot` trajectory DAG (`replies_to` / `forks_from` / `supersedes` / `compiles_from`), Prompt-to-Essay 3-layer wiring (`mint_quote_span`, `stet:prompts_on`, `stet:quotes`, `stet:edits_draft`, `stet:catalyzed_by`, `compilation.distills`), dual-tier per-burst `#meme` subgraphs (deterministic Rust `canon_hits` vs. `ghost_hits` + async LLM cross-text relations), ontology sleep cycle (`v8::sleep::align_memes` + 7-day 1-off `proposed` noise decay), interactive 2D SVG **Burst & Semantic Map**, all 4 `dpo_pairs` sources (`burst_rewrite`, `ai_rejection`, `human_edit_of_ai`, `branch_prune`), spread-over-burstiness arrow reinforcement, deterministic `motif` promotion ($\ge 3$ contexts), `publish_after` auto-promotion, native `v8` Author Taste Profile reanalysis, G1–G4 Active Mode orchestration, per-model `model_posture_policies` (`v8::posture`), and stance-aware PPR (`ppr_with_stance` + partitioned `<self_context>`).
  - **Stage 3 & 4 Foundations Landed Ahead of Schedule:** 5-axis + per-model witness-cited empirical `get_cognitive_profile` (`divergence_vs_convergence`, `epistemic_friction`, `editorial_instinct`, `ai_posture` / `ai_posture_by_model`, `temporal_plasticity`), 30-prompt *Genesis Census v1*, Layer A `.stet.jsonl` + Layer B NIP-01 Nostr codecs, cross-slice `compute_superposition` over verified peer slices (`peer_slice_records`: constructive `#meme` overlap, fault lines, and `A − B` differentials), cold-boot `Automerge.load` hydration + multi-block cut/paste move lineage + inline `👻 Ghost` Scrubber/Resurrect, first-class external quote/citation provenance (`cite_external_source`) + `dictation` / `external_file_diff` trace modalities, async Host semantic embedder (`v8-embedder.js` + `v8_embedding_meta`), trace-stripped `ephemeral_ghost` export + Off-the-Record shredable scratch mode (`v8::privacy`), and verified SQLCipher snapshot backup/restore (`stet backup` / `stet restore`) + macOS Keychain key wrapping (`stet keychain`).
  - **Stage 2.5 (`v8.1` Architecture Upgrades `WP-U1`..`WP-U5` Landed & Verified):**
    - **`WP-U1` (Homogeneous Daemon-Owned Vector Space):** Disjoint `nodes_semantic_vec` (strictly one `active_embedding_space` neural model) and `nodes_vec` (`fnv1a-384-v1` offline fallback, excluding `l2_burst` and `tool_run`), plus daemon-owned `EmbedderGate` (`http://` loopback / `unix://` / `QueryEmbedder` + 128-entry LRU cache + remote `allow_remote_query_embed` fail-closed privacy gate) in `v8::embedding` & `v8::retrieval`.
    - **`WP-U2` (Macro Retrieval Floor, `ReaderPool` & `TopologySnapshot`):** `DEFAULT_RETRIEVAL_KINDS` macro floor (§3.1), concurrent read-only SQLCipher WAL `ReaderPool` (`PRAGMA query_only = ON`, dropped before writer WAL checkpoint), `idx_arrows_target` SQL pushdown, and epoch-cached `Arc<TopologySnapshot>` with late `Node` hydration.
    - **`WP-U3` (Headless Parity & Multi-Harness Memory Loop):** Synchronous Rust L2.5 deterministic self-wirer (`v8::autowire`: `#tag`, `[[wikilink]]`, `[stet_ref]`, `stet://` with `vault_only` elevation, and canon-meme stem matching), `stet compile [--align]`, `propose_node` MCP tool (#11, `stet-mcp:<model>` `bot` child key + `20/hr` & `model_posture_policies` cap + zero `TASTE` pollution), `stet setup --with-hooks`, and `stet-mcp` `v8` schema description sync.
    - **`WP-U4` (Non-Destructive Epistemic Briefs):** `get_topic_brief` MCP tool (#12) & RPC folding transitive `supersedes` chains, `open_tensions`, `peer_fault_lines`, `negative_space_signals`, `pivot_trail`, and `voice_and_posture`, plus `subgraph_watermark`-invalidated `compilation.distills` caching (`v8::brief`).
    - **`WP-U5` (Topological PPR Lenses & Pre-Settle Gate):** Deterministic `default` | `spar` | `crossover` | `lineage` lenses in `v8::retrieval` (§5.4) plus `preview_settle_edition` and `vault_only_collision_hold` on `publish_after` (`v8::settle_gate`, §6.2).
- **Stage 3 & 4 Future Roadmap (Not Yet Implemented):**
  - `stet-vault::sim` 3-tier KV-cache speculative trajectory beam pre-warming and closed-loop prediction-error scorer (§7–§8.1).
  - Live Layer C Iroh QUIC / Willow P2P swarm transport, Topic Presence HyperLogLog sketches, and real-time "Text-Twitch" burst streaming (§9.2–§9.4).
  - Windows named-pipe IPC parity alongside Unix `vault.sock`.
