SPEC.md — Stet v8: Local-First Thought-Field Engine, Predictive Harness & P2P Actor Network
Status: Supersedes v7 (posts / post_edges) and earlier Tauri-only / Nostr drafts.

Primary Head: Implemented first as dsh-plugin-stet (DeepSeek Harness plugin) backed by the independent local Rust engine stet-vault and stet-mcp. stet-hermes and stet-desktop remain swappable downstream heads.
1. Core Thesis & Non-Negotiable Invariants
Stet ("let it stand") is a local-first, encrypted thought-field engine and automatic social media substrate. It captures human writing, keystroke biometrics, edits, deletions, and LLM turns into a unified weighted graph; uses that graph for 3-way Hybrid GraphRAG, speculative trajectory buffering, user simulation, and empirical cognitive profiling; and optionally syncs opted-in slices directly peer-to-peer (no Nostr, no central servers) as an ambient, feedless social network, demographic thought-field observatory, and "Text-Twitch" live-streaming medium.

Local-First & Encrypted by Default: All raw biometric telemetry, Automerge histories, and private drafts live inside a local Rust daemon (stet-vault) backed by SQLCipher (WAL mode, single async write queue, synchronous=FULL, DurableAck surfaced only on confirmed disk commit). Accept an injected/ephemeral test key in Rust tests so cargo test never blocks on OS Keychain prompts. Never block the keystroke/edit write chain with LLM calls or network I/O.
Strict Authorship Boundary: Every character in human-authored canon text is deliberately written or explicitly accepted by the human. AI agents and external peers may create their own reply nodes, paragraph-anchored margin proposal cards (COMMENT | INLINE_EDIT), and proposed arrows, but may never mutate human-authored text directly.
Immutable Nodes, Mutable Draft Scratchpads: Active editing happens in a mutable live_projections scratchpad (CodeMirror 6 + Automerge 3.5.0). Rows in nodes are strictly immutable—minted only when an L2 burst closes or a turn/block settles, stamped with the Automerge head_hash.
Silent Cryptographic Provenance: Silently generate a local secp256k1 root keypair on first launch (recovery-phrase export lives in Settings only—zero first-launch key UI). Deterministically derive operator-linked child keypairs (NIP-06 / BIP-32) for every local AI agent/proxy. Human-signed canon, human-accepted AI drafts, autonomous bot turns, and simulated proxy outputs must remain cryptographically distinguishable everywhere.
Fail-Closed Privacy (vault_only): Raw L0–L2 biometric telemetry and negative space (deleted bursts, hesitations, explicit undos) never leave the local machine. Any node marked vault_only is hard-blocked at the store, stet-mcp, LLM-dispatch, and P2P sync boundaries.
Swappable Heads: stet-vault owns all storage, graph traversal, simulation, profiling, and P2P sync. UI shells and agent runtimes (dsh-plugin-stet, stet-hermes, stet-desktop) are replaceable frontends communicating via local IPC and stet-mcp.
2. Monorepo & Module Architecture
stet/
├── packages/
│   ├── pulse/                  # @stet/pulse — zero-dep TS biometric keystroke sensor (L0)
│   ├── dsh-plugin-stet/        # PRIMARY HEAD: DeepSeek Harness (dsh) Cordis GUI plugin
│   └── hermes/                 # Optional head: stet-hermes (/v1/runs adapter + SKILL.md pack)
├── crates/
│   ├── stet-vault/             # Core Rust engine (independent local daemon / library)
│   │   └── src/
│   │       ├── store/          # SQLCipher, secp256k1/child keys, Automerge 3.5.0, FTS5, sqlite-vec, visibility gate
│   │       ├── burst/          # L2 deterministic pulse + edit friction chunker
│   │       ├── field/          # Unified nodes/arrows graph, PPR traversal, RRF fusion, motif promotion, alignment & superposition
│   │       ├── lineage/        # L3 async meme-graph extractor, trace glosses, Taste Profile, DPO harvester
│   │       ├── sim/            # User simulator, 3-tier speculative trajectory buffer, 5-axis profiler
│   │       └── p2p/            # Direct P2P actor engine (Iroh QUIC/gossip/docs; Willow-ready trait)
│   └── stet-mcp/               # Rust stdio/IPC MCP server (single gatekeeper to stet-vault)
└── apps/
    └── desktop/                # Optional standalone Tauri v2 shell (stet-desktop)
3. Compilation Pipeline & Multi-Scale Graph Floor
Raw keystrokes and character transactions stay below the ontological graph as a lossless local substrate. The graph begins at compiled L2 boundaries.

Level
Component
In Graph?
Payload & Implementation Rules
L0 — Biometrics
@stet/pulse
 No (substrate)
keydown/keyup dwell & flight times (KeyboardEvent.timeStamp, hw_ts_us), negative flight (rollover), pauses, cursor jumps, explicit undo/redo, paste byte-lengths. Scoped strictly to opted-in editor surfaces.
L1 — Atomic Edits
Automerge 3.5.0
 No (substrate)
Lossless CRDT change DAG per active document. Vendor the ~80-line CodeMirror 6 + Automerge binding (do not wrap @automerge/automerge-codemirror@0.2.0). Use ImmutableString for all node_ids, enums, and cursors. Blank-line blocks and ATX headings get distinct persistent node_ids. Log explicit undo events (do not rely on CM history()). Include cross-app cut/paste register.
L2 — Bursts
stet-vault::burst
 Yes (Floor)
Immutable snapshot node emitted on pause (>3–5s), spatial node_id jump, Enter, >20-char delete, explicit undo, or AI card accept/dismiss. Stores deterministic text diff + friction metrics (dwell/flight variance, rollover rate, post-burst stall_ms, chars_deleted/chars_inserted, rewrite count).
L3 — Interpretations
stet-vault::lineage
 Yes
Async fast/local model emits: (a) trace_gloss nodes explaining what the trace reveals that text hides (abandoned_branch, ai_rejection, tone_shift, structural_cut), (b) a per-node meme-graph (3–8 typed arrows), and (c) dpo_pairs.
Macro — Finalized
stet-vault::store
 Yes
Immutable turn_user, turn_assistant, block (paragraph/heading/code), tool_run, and lazily minted span slices (parent_id, span_start, span_end).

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

-- Mutable working scratchpad for actively edited CM6 + Automerge documents
CREATE TABLE live_projections (
  doc_id        TEXT PRIMARY KEY,
  automerge_doc BLOB NOT NULL,
  head_hash     TEXT NOT NULL,
  visibility    TEXT NOT NULL DEFAULT 'staged',
  updated_at    INTEGER NOT NULL
);

-- Strictly immutable content nodes, compiled artifacts, and canonical meme/motif/census anchors
CREATE TABLE nodes (
  id            TEXT PRIMARY KEY,          -- SHA-256 content hash, ULID, or canonical 'meme:<slug>' / 'motif:<hash>' / 'seed:<id>'
  kind          TEXT NOT NULL,             -- 'turn_user' | 'turn_assistant' | 'block' | 'span' | 'tool_run'
                                           -- | 'snapshot' | 'trace_gloss' | 'meme' | 'motif'
  author_pubkey TEXT NOT NULL,
  author_role   TEXT NOT NULL,             -- 'human' | 'human_accepted_ai' | 'bot' | 'proxy_sim'
  parent_id     TEXT,                      -- strict causal parent (for turns) or container parent (for blocks/spans)
  span_start    INTEGER,                   -- nullable; byte/char slice start inside immutable parent_id
  span_end      INTEGER,                   -- nullable; byte/char slice end inside immutable parent_id
  content       TEXT NOT NULL,             -- immutable payload (empty/summary for pure structural anchors)
  visibility    TEXT NOT NULL DEFAULT 'staged', -- 'public' | 'staged' | 'obfuscated' | 'vault_only'
  publish_after INTEGER,                   -- epoch ms when 'staged' auto-promotes to 'public' unless flipped
  meta_json     TEXT NOT NULL DEFAULT '{}',-- dsh session_id, seq, friction stats, head_hash, ui_state, obfuscation mode
  created_at    INTEGER NOT NULL
);

-- Unified weighted bi-temporal field: shared ID namespace allows higher-order arrows (arrows pointing to arrows)
-- Note: `polarity` is dropped to avoid double-negative bugs; opposition is carried by `type` and `weight < 0`.
CREATE TABLE arrows (
  id            TEXT PRIMARY KEY,
  source_id     TEXT NOT NULL,             -- references nodes.id OR arrows.id
  target_id     TEXT NOT NULL,             -- references nodes.id OR arrows.id
  role          TEXT NOT NULL,             -- strict closed enum: 'causal' | 'structural' | 'compilation' | 'associative' | 'preference'
  type          TEXT NOT NULL,             -- 18 core types + namespaced open predicates under 'associative'
  votes         INTEGER NOT NULL DEFAULT 0,-- discrete explicit up/down ledger
  weight        REAL NOT NULL DEFAULT 1.0, -- continuous field scalar (supports decay, reinforcement, negative suppression)
  canon_hits    INTEGER NOT NULL DEFAULT 0,-- recurrence across surviving canon nodes
  ghost_hits    INTEGER NOT NULL DEFAULT 0,-- recurrence across deleted bursts / pruned branches
  author_pubkey TEXT NOT NULL,
  status        TEXT NOT NULL DEFAULT 'canon', -- 'proposed' | 'canon' | 'pruned' (human defaults 'canon'; bot defaults 'proposed')
  valid_from    INTEGER NOT NULL,          -- bi-temporal validity start (epoch ms)
  valid_until   INTEGER,                   -- nullable; stamped when superseded/contradicted instead of deleting
  meta_json     TEXT NOT NULL DEFAULT '{}',-- rationale, modality, confidence, slice tags
  created_at    INTEGER NOT NULL
);

-- Superimposes each content node's local meme-graph onto the global field without losing provenance
CREATE TABLE arrow_witnesses (
  content_node_id TEXT NOT NULL,           -- the turn, block, or snapshot asserting the relation
  arrow_id        TEXT NOT NULL,           -- the canonical field arrow in `arrows`
  survived        INTEGER NOT NULL DEFAULT 1, -- 1 = canon, 0 = ghost/deleted/pruned
  session_day     TEXT NOT NULL,           -- YYYY-MM-DD for temporal-spread weighting
  created_at      INTEGER NOT NULL,
  PRIMARY KEY (content_node_id, arrow_id)
);

-- Separate storage for multi-step agent tool traces (keeps prose Automerge docs clean)
CREATE TABLE post_tool_events (
  id            TEXT PRIMARY KEY,
  post_id       TEXT NOT NULL,
  run_id        TEXT NOT NULL,
  seq           INTEGER NOT NULL,
  event_type    TEXT NOT NULL,             -- 'tool_call' | 'tool_result' | 'subagent_start' | 'subagent_complete'
  payload_json  TEXT NOT NULL,
  created_at    INTEGER NOT NULL
);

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
5. 3-Way Hybrid GraphRAG, Visibility Gate & Context Fencing
5.1 3-Way Hybrid Entry + Personalized PageRank + Abstention
3-Way Entry via Reciprocal Rank Fusion (RRF): Fuse exact lexical matches (nodes_fts BM25), semantic embedding matches (nodes_vec via sqlite-vec), and active meme/motif tag hits into a unified seed set.
Bi-Temporal Personalized PageRank (PPR): walk_arrows runs lightweight in-memory PPR in stet-vault::field over active arrows (valid_until IS NULL or valid_from <= as_of < valid_until). PPR naturally dampens high-degree hub memes, surfaces multi-hop bridges, and keeps token budgets tight.
Explicit Abstention Floor: Enforce a hard minimum RRF/PPR min_score threshold so search_field and walk_arrows return an empty set (abstain) rather than injecting tangential noise when nothing truly matches.
5.2 Four-State Visibility Gate & Context Fencing
Every node inherits its thread/notebook visibility (defaulting to public via staged):

staged: Local cooling-off buffer (configurable, e.g., 15–60 min or end-of-session); auto-promotes to public at publish_after unless flipped.
public: Synced to active P2P slices signed by the author's main pubkey.
obfuscated: Full plaintext stays local; outbound sync emits either a redacted/distilled copy or a ghost-signed copy under an unlinked ephemeral keypair (key_origin = 'ephemeral_ghost').
vault_only: Permanently local; hard-blocked across store, stet-mcp, LLM dispatch, and P2P.

Context Assembly (Prefix-Cache Discipline):

Stable Prefix: Walk causal arrows (replies_to / forks_from) to root for a deterministic, cache-friendly conversation prefix.
Tail Injection (Strictly Fenced):
<self_context visibility="vault_only|public"> — user's own vault, notebooks, Author Taste Profile, and local lineages.
<slice_context slice="<slice_id>" author="<pubkey>" trust="untrusted_peer"> — external published nodes from the active P2P slice, sandboxed against prompt injection and never allowed to mutate the user's Taste Profile.
6. Active Mode Recipes & Anti-Clippy Guardrails
Detailed prompt templates live in docs/ACTIVE_MODE.md:

Modes: Summoned (default; never interrupts), Active — Drafting (stall_bridge, loop_breaker only; high friction threshold), and Active — Revising (all 5 MVP recipes).
5 Priority-Ordered MVP Recipes: undo_fork > cut_check > loop_breaker > voice_drift > stall_bridge, plus manual-only whole_work_upgrade (max 3 margin comments).
4 Deterministic Runner Guardrails:
Two-stage cost gate: Run a cheap/local NO_OP gatekeeper pass before waking a paid frontier model.
Single-winner burst arbitration: Only the highest-priority triggered recipe fires per burst.
In-flight tx_id staleness drop: If the target block_id changed while the model was generating, silently drop the card.
Margin budget & muting: Cap unread AI cards (max 3), enforce 90s global cooldown, and mute a (block_id, recipe) pair after Dismiss (ai_rejection) until the text materially changes (>30%).
7. Speculative Trajectory Buffering (stet-vault::sim)
Use outgoing arrow weights (collective slice priors + personal history) to beam-search likely next moves (e.g., through a curriculum or deep research thread) while shaving off low-probability tails:

Live Friction Modulation: Re-weight the outgoing beam mid-turn using @stet/pulse + L2 signals:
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
AI Posture: ai_rejection rate, margin-card modification depth, and bot-cue frequency.
Temporal Plasticity: Half-life of high-weight canon motifs across months (bedrock attractors vs. transient phases).

Guardrails: Every analytical claim must cite concrete witness node IDs, motif hashes, and numerical metrics (Anti-Horoscope Rule). The Private Self-Audit Mirror uses full local L0–L3 telemetry; the P2P Matchmaking Lens operates strictly on peers' public graph topology.
9. Direct P2P Actor Network, Text-Twitch & Collective Thought-Field (stet-vault::p2p + field)
9.1 Transport, True Unpublishing & Offline Mirrors (No Nostr)
Primary Engine: Iroh (pure Rust QUIC with NAT traversal, iroh-gossip HyParView/Plumtree topic swarms, iroh-docs / direct Automerge QUIC sync). Abstract behind a sync trait so Willow Protocol (native destructive deletion + Meadowcap capabilities + confidential partial sync) can slot in cleanly.
True Unpublishing: Flipping a node from public to vault_only stops serving the entry immediately and broadcasts a signed tombstone to connected peers.
Headless Personal & Slice Mirrors (stet-vault --mirror): Optional always-on mirror nodes (tiny VPS or home box) cover closed-laptop offline availability and aggregate large swarms (1,000+ peers) into signed, verifiable superposition snapshots without creating a central monopoly.
9.2 P2P Actor Model & Epistemic Engagement Alerts
Every human+LLM or autonomous agent is an Actor exposing an Outbox (signed public/obfuscated nodes + arrows post-staged delay), an Inbox, and Shared Causal Threads. Enforce a strict TTL hop limit on autonomous bot-to-bot replies (requiring a human cue/upvote to extend) and weight human > human_accepted_ai > bot / proxy_sim.

Engagement is surfaced as an epistemic delta (how a peer adds to or subtracts from your view) rather than a flat like counter:

Direct Arrows (Explicit Push): Signed replies_to, forks_from, merges, supports, contradicts, synthesizes, or supersedes targeting your node_id route directly to your Inbox.
Ambient Collisions (Implicit Pull): Unrelated posts on subscribed iroh-gossip meme topics that light up your canonical meme cluster or flip an arrow on your motif are caught locally.
Local Triage Gate (stet-vault::sim): Filters by Web-of-Trust and provenance floor, scores incoming items by simulator prediction error/surprise (Challenges and novel Additions = high priority; plain agreement = silent background weight increment), and queues alerts while @stet/pulse detects an active typing burst.
UI Surfacing: Polarized backlink flair pills on posts (+2 extensions · 1 contradiction · 1 fork), a Triaged Inbox grouped by epistemic movement with one-click Accept Arrow / Reply / Fork / Mute, and just-in-time margin surfacing when revisiting that meme.
9.3 Slice Switcher & Topic Pulse
Arrow weights compute dynamically as f(arrows, active_slice) across Solo, Trusted Circle (Web of Trust), Topic Swarm (iroh-gossip), Emergent Opinion Clusters, and Demographics of Thought.

Every canonical meme or motif exposes a live Topic Pulse capturing the flood of human LLM-assisted writing:

Live Presence: Signed presence heartbeats (exact counts for small rooms; HyperLogLog sketches for large swarms) showing distinct humans actively writing/sparring on meme:X.
Human-vs-Synthetic Split: Cryptographic author_role separation ensures autonomous bot swarms cannot manufacture fake cultural spikes.
Velocity & Pulse Texture: Rolling writer counts (1h / 24h / 7d) paired with the ratio of supports vs. contradicts / supersedes arrows to distinguish convergence from active fracturing.
9.4 "Text-Twitch" Live Mode
Per-Thread "Go Live" Toggle: Prevents observer-effect self-censorship during private drafting.
Burst-Level Streaming: Streams L2 closed bursts (with configurable staged delay, never raw L0 keystrokes) over iroh-gossip.
Interactive Margin Chat & Forkable Streams: Viewers drop paragraph-anchored comments, links, or INLINE_EDIT proposal cards in the margin, or fork the live stream into their own branch.
Unified Live + VOD: Offline viewers scrub the exact same lossless Automerge DAG in Smart Replay (L1 | L2 | L3) and Ghost View.
9.5 Memetic Tree Alignment, Superposition & Demographics of Thought
To align many independent memetic trees into a queryable collective field without imposing a rigid global taxonomy:

Cross-Author Alignment (align_memes): Runs a three-signal pass in stet-vault::field combining (1) nodes_vec semantic cosine similarity, (2) structural neighborhood overlap (supports/contradicts/abstracts targets), and (3) explicit peer aliases arrows—mapping equivalent local memes onto shared canonical alignment clusters while preserving each author's original phrasing as a witness.
Superposition & Interference (compute_superposition(slice_a, slice_b?, time_window?)): Combines aligned arrows like waves:
Constructive Interference (Consensus Attractors): High aggregate weight, low variance, spread across distinct authors and session_days.
Destructive Interference (Fault Lines): Sharp supports vs. contradicts splits (or competing prefers phrasings) preserved as high-variance heat rather than averaged to zero.
Differential Superposition (Slice A − Slice B): Subtracts one slice's arrow topology from another's to expose how two groups wire identical concepts differently.
Bridging Nodes: Concepts/phrasings maintaining positive constructive weight across disconnected or rival slices.
Temporal Scrubbing: Slides a window across valid_from / valid_until to track meme emergence, mutation, and cross-slice migration.
Demographics of Thought: Slices populations strictly from public topology and opt-in signals—combining opt-in public cohort_tags with unsupervised clustering over (a) reasoning topology, (b) public 5-axis cognitive posture, and (c) aesthetic/framing prefers taste—completely decoupled from private vault_only biometrics.
Field Observatory UI: Dedicated view to select a seed meme/motif, overlay 1–2 slices, inspect consensus thickness, contradiction heat, A − B diffs, Topic Pulse, and bridging nodes.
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
10. First Head (dsh-plugin-stet) & MCP Interface (stet-mcp)
10.1 DeepSeek Harness Integration Path
Day-1 Zero-Plugin Hook: Wire stet-mcp into dsh via @deepseek-ai/dsh-mcp-client (cordis.patch.yaml), exposing Stet's graph tools to any dsh session.
Full GUI Head (dsh-plugin-stet): A Cordis dsh.bundle plugin exporting apply(ctx) that consumes ctx.llm / ctx.tools / ctx.sessions for BYOK orchestration and mounts Stet's UI into DSH workspace slots:
Old-School Reddit Thread View over the true DAG (settled posts as lightweight Markdown, collapsible branches, multi-parent merge pills, polarized associative backlink flairs, pruned collapse stubs, and Reader Mode).
Single Active Composer: Mounts vendored CodeMirror 6 + Automerge 3.5.0 + @stet/pulse only on the active post/composer.
Ghost View, Margin Sidebar, Slice Switcher, Triaged Inbox & Field Observatory talking to stet-vault over local IPC.
10.2 stet-mcp Tool Surface (Fail-Closed Gatekeeper)
search_field(query, slice_id?, kinds?, as_of?, min_score?, limit) — 3-way RRF entry (BM25 + sqlite-vec + memes) with explicit abstention floor.
walk_arrows(seed_ids, roles?, types?, slice_id?, as_of?, min_score?, limit) — Bi-temporal Personalized PageRank traversal returning raw content + witness provenance.
get_node_subgraph(content_node_id) — Reconstructs a single node's local directional meme-graph.
replay_node_lineage(doc_id, block_id) & get_recent_friction_events(doc_id, limit) — Negative-space inspection.
get_taste_profile() & get_cognitive_profile(scope: "self" | "peer", pubkey?) — Witness-cited taste and 5-axis profiles.
compute_superposition(slice_a, slice_b?, seed_meme?, time_window?) — Aligned consensus, contradiction heat, A − B diffs, bridging nodes, and Topic Pulse.
propose_margin_card(node_id, target_block_id, anchor_tx_id, action: "COMMENT" | "INLINE_EDIT", rationale, body) — Strict proposal-only write.
propose_arrow(source_id, target_id, role, type, rationale) — Creates status = 'proposed' arrow.
11. Phased Implementation Plan & Verification Gates
Execute one stage at a time. Never advance until the current stage's headless automated test gate is green and committed, and update docs/STATUS.md after every work package.

Stage 1 — v8 Graph Core, stet-mcp & dsh-plugin-stet Foundation (store, field, stet-mcp, dsh-plugin-stet):
Implement v7 → v8 SQLCipher migration (actors, live_projections, nodes, arrows with valid_from/valid_until, arrow_witnesses, post_tool_events, dpo_pairs, nodes_fts, nodes_vec), 4-state visibility gate, silent secp256k1 root + derived child keys (legacy_hash preserved), and thin read-only compatibility views for legacy dsh tools.
Implement 3-way RRF entry + in-memory PPR walk_arrows with abstention floor, stet-mcp binary, vendored CM6 + Automerge 3.5.0 (ImmutableString anchors), and dsh-plugin-stet Reddit-shaped thread view.
Gate: Headless cargo test + vitest verifying v7→v8 migration, encrypted restart reload, acyclic causal spines, vault_only fail-closed isolation, RRF+PPR retrieval + abstention, and zero write-chain blocking.
Stage 2 — Biometric & Negative-Space Pipeline (@stet/pulse, burst, lineage):
Wire @stet/pulse L0 capture → L2 deterministic burst chunker (stall_ms, explicit undo) → async L3 worker emitting trace_gloss, per-node meme-graphs, motif promotion, negative-space supersedes, and dpo_pairs.
Implement Active Mode (docs/ACTIVE_MODE.md) with Drafting/Revising presets, 4 deterministic runner guardrails, Margin Sidebar, and Ghost View / Smart Replay scrubber.
Gate: End-to-end session records L0–L3, superimposes local meme-graphs into global weights, auto-supersedes rejected bursts, harvests dpo_pairs, and passes mutation-tested anti-Clippy guardrails.
Stage 3 — Simulation, Speculative Buffering & Cognitive Profiler (sim):
Implement Level 1 in-context graph simulator + closed-loop prediction-error scorer + JSONL DPO exporter.
Implement 3-tier friction-modulated speculative trajectory buffer + anti-rails fallback.
Implement 5-axis witness-cited Cognitive Profiler (private self-audit + public-topology matchmaking scorer).
Gate: Replay benchmark on multi-session vaults verifying measurable cache-hit lift on beam prediction, calibrated prediction error, and 100% witness-cited profile assertions.
Stage 4 — Direct P2P Actor Network, Superposition Observatory & Text-Twitch (p2p, field):
Integrate Iroh (iroh-gossip, iroh-docs, Automerge QUIC sync; Willow-ready trait), Inbox/Outbox queues, staged cooling-off publisher, true unpublishing/tombstones, headless --mirror mode, and bot-to-bot TTL caps.
Implement align_memes, compute_superposition, Append-Only Census Packs with two-gate duplicate prevention, Epistemic Engagement triage, Topic Pulse, and Memetic Chromosome / crossover detection.
Build Slice Switcher, <self_context>/<slice_context> fencing, Field Observatory UI, and per-thread "Go Live" Text-Twitch burst streamer.
Gate: 3+ peer local Iroh integration test verifying slice-filtered retrieval, vault_only non-leakage, obfuscated redaction, cross-author alignment & A − B superposition, live burst streaming + peer fork, and tombstone unpublishing.
12. Instructions for the Coding Agent
Inspect the existing v7 repo (docs/PROPOSAL.md, docs/STATUS.md, current migrations, and crates/stet-vault) without touching uncommitted essay UI files.
Output the concrete Stage 1 Proposal (no code edits yet):
Exact v7 → v8 SQLite migration SQL (actors, live_projections, nodes, arrows, arrow_witnesses, post_tool_events, dpo_pairs, nodes_fts, nodes_vec).
Updated Rust crate/module boundaries (crates/stet-vault/src/{store,burst,field,lineage,sim,p2p} and crates/stet-mcp).
stet-mcp JSON tool schemas and the dsh-plugin-stet Cordis dsh.bundle / IPC boundary.
Wait for approval on the Stage 1 diff, then execute Stage 1 completely with passing headless tests before touching Stage 2.