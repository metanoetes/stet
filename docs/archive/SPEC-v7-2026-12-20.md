# SPEC — Stet, a core-first biometric writing engine

**Status:** binding product and architecture specification. Revised 2026-12-20 for the DSH-first
core rebuild. `docs/STATUS.md` is the only source of truth for what is actually implemented on disk.
The older document-centric model is migration material, not this contract.

## 1. Product thesis

Stet is a local-first writing instrument for prose. It preserves the **negative space of writing** — the
sentences tried and abandoned, the revisions, the pauses, and the rejected AI turns — and turns that
history into private, useful context without asking the author to manage keys or trust a cloud account.

The architecture is **core-first**: the biometric sensor and encrypted vault are independent modules.
A UI is a replaceable **head**. Adding or replacing a head must never require changing the storage,
identity, burst, lineage, or privacy layers.

The active head is **`dsh-plugin-stet`**, the DeepSeek Harness GUI plugin. Hermes and an MCP adapter
were part of an earlier, wider proposal; they are deferred and are not part of this build plan.

## 2. Package map and dependency direction

```text
stet/
├── packages/
│   ├── pulse/                  # @stet/pulse — zero-dep TS biometric keystroke sensor (L0)
│   └── dsh-plugin-stet/        # DeepSeek Harness GUI head (first and only active head)
├── crates/
│   └── stet-vault/             # Rust engine (L1–L3): store/, burst/, lineage/
└── apps/
    └── desktop/                # stet-desktop — optional standalone Tauri shell (deferred)
```

The allowed dependency direction is:

```text
dsh-plugin-stet  ──host port──>  stet-vault  (only owner of SQLCipher, keys, and files)
        │
        └──@stet/pulse──> L0 batches ──> stet-vault
```

- `@stet/pulse` has zero runtime dependencies and no dependency on any vault, head, network, or clock.
- `stet-vault::store` owns the SQLCipher connection, the single writer queue, durable acknowledgement,
  identity, the post tree and edges, and all Automerge snapshots. The DSH plugin never opens the vault
  or holds its key.
- The DSH plugin renders and captures input; it does not decide provenance, privacy, durability, or
  history. It talks to the vault through a typed host port, not raw SQL.
- `apps/desktop` is deferred and must consume the same core modules when built. There is no second
  active GUI head in the DSH-first plan.

The final paths above are scaffolded in WP0. The existing `src/` + `src-tauri/` tree (including its older
MCP code) is the current implementation and migration source until WP1–WP3 replace it; it is not an
additional package in the final architecture.

## 3. Core data model

### 3.1 Macro: strict causal tree + associative graph

A Stet **post** is the unit the DSH plugin displays and acts on. Every post has a strict acyclic causal
parent (`posts.parent_post_id`, nullable; the root is the only post without one). This tree defines the
conversation branch.

**`posts`** contains:

| column | meaning |
|---|---|
| `post_id` | stable opaque text id; also the `doc_id` of its Automerge post and the `doc_id` carried by L0 |
| `parent_post_id` | nullable causal parent; the `posts` relation is a strict acyclic tree |
| `author_pubkey` | 32-byte x-only secp256k1 public key of the author (human or NIP-06 bot child) |
| `board` | the local discussion board containing the post |
| `visibility` | `canon` \| `open` \| `collapsed` \| `pruned` |
| `vault_only` | boolean guardrail; true blocks every AI export for that post and its causal descendants |
| `created_at` | Unix epoch milliseconds (UTC) |

The parent link is not an associative edge. `parent_post_id` is unique per post and may not form a
cycle, including indirectly. Pruning changes presentation and body availability; it never mutates the
causal parent or silently widens privacy.

**`post_edges`** is the separate, associative graph. It contains:

| column | meaning |
|---|---|
| `edge_id` | stable opaque text id |
| `source_post_id` | post doing the linking |
| `target_post_id` | post being linked to |
| `edge_type` | canonical values `synthesizes`, `contradicts`, `supports`, `echoes`, `depends_on`, `tag`, or a freeform value |
| `author_pubkey` | author of the link |
| `rationale` | why the link exists; may be empty |
| `status` | `proposed` \| `canon` \| `pruned` |
| `created_at` | Unix epoch milliseconds (UTC) |

Associative edges may form cycles and never define conversation ancestry. Human-created edges default
to `canon`; bot-created edges always start `proposed`. A bot can propose an edge but cannot promote its
own edge or any bot edge to `canon`. An edge is not a substitute for a reply and is never walked as a
parent.

### 3.2 Micro: one Automerge document per post

Each post body is its own **Automerge 3.5.0** document with a lossless Layer 1 change history. Paragraphs
and ATX headings have persistent `node_id` anchors; splitting, merging, moving, cutting and pasting do
not silently recycle an anchor.

- `node_id`, `post_id`, all enum values, and cursors stored in Automerge are `ImmutableString`s.
- Blank-line-delimited blocks and ATX headings are separate persistent nodes. A heading is not folded
  into the paragraph after it.
- Edits from any bot enter human prose only after a human accepts a margin card. Acceptance produces a
  new human-authored change with provenance, never a bot-authored body mutation.
- The ~80-line CodeMirror 6 ↔ Automerge binding is vendored. Do not wrap
  `@automerge/automerge-codemirror@0.2.0`.
- Explicit undo/redo is recorded as a first-class L1 signal. Cross-app cut/paste has a local register so
  a move is not lost when the clipboard leaves the app.
- **Performance rule:** settled posts render as lightweight Markdown. Mount CodeMirror 6, Automerge, and
  `@stet/pulse` only on the single post actively being composed or edited; never mount one live stack per
  post in a thread.

## 4. The four data layers

### Layer 0 — `@stet/pulse`: opt-in biometric keystroke sensor

A zero-runtime-dependency TypeScript package that attaches only to an explicitly opted-in editor surface:
CodeMirror 6, `<textarea>`, a DSH slot, or a Tauri webview. It is **never** an OS-wide keylogger and does
not capture input from an unopted surface.

It captures `keydown`, `keyup`, `beforeinput`, `selectionchange`, `paste`, `cut`, explicit `undo`/`redo`,
and IME composition events. Each normalized record carries `session_id`, `doc_id` (the post id),
`node_id`, `seq`, `hw_ts_us`, `kind`, and `payload`. `hw_ts_us` is derived from the DOM event's
`KeyboardEvent.timeStamp` and expressed in microseconds. A ring buffer emits bounded batches. Paste and
cut carry a UTF-8 byte length and range; raw clipboard text is absent unless the caller explicitly opted in.

`docs/PULSE_SCHEMA.md` is the exact envelope, clock, anchor, ring-buffer, and biometric-metric contract.

### Layer 1 — `stet-vault::store`: encrypted vault and strict causal tree

- SQLCipher at rest from WP2, with WAL, one async write queue, and `synchronous=FULL`.
- A `DurableAck` is produced only after the commit is durable; the DSH plugin may display "Saved to this
  device" only on that ack. A test-injected/ephemeral key keeps `cargo test` headless and never prompts
  the OS Keychain.
- Silently generate a local `secp256k1` root keypair on first launch and derive NIP-06 child keypairs for
  bots. Recovery-phrase export exists only in Settings; there is no onboarding key UI.
- Persist the `posts` tree, associative `post_edges`, per-post Automerge changes/snapshots, node
  projections with attribution, and ingested raw pulse batches. The writer validates IDs, parent
  acyclicity, provenance, and the privacy boundary before commit.
- `vault_only` is checked before any model/export call. Its effective privacy closure includes all
  causal descendants of a private post.
- `docs/CORE_SCHEMA.md` is the exact SQLite schema and trigger contract for these rows.

### Layer 2 — `stet-vault::burst`: deterministic pulse + friction analyzer

A zero-LLM-cost worker fuses `@stet/pulse` timing (L0) with Layer 1 text diffs into a `DiffSnapshot`
burst. It closes a burst on any of:

- temporal pause greater than the configured 3–5 s threshold (default 4 s);
- spatial jump to a different `node_id`;
- a structural event: Enter, block paste, a single delete greater than 20 characters, explicit undo, or an
  AI card accept/dismiss.

Per burst it computes dwell/flight distributions, key-rollover rate, rhythm breaks, stall gaps,
`chars_deleted / chars_inserted`, rewrite count for the same `node_id`, and undo/redo oscillations.
The same ordered inputs and stored thresholds must always reproduce the same `DiffSnapshot`, byte for
byte. Metrics are defined normatively in `docs/PULSE_SCHEMA.md`.

### Layer 3 — `stet-vault::lineage`: Author Taste Profile and semantic lineage

`stet-vault::lineage` has two inputs. The **deterministic taste foundation** scans the whole eligible
authored corpus for raw diction, direct style choices and whole-corpus statistics, and carries
explicit human style rules pinned alongside append-only revision/rejection/acceptance evidence
(`docs/TASTE.md`). The profile is versioned and citation-backed; the full-corpus pass is routine and
reproducible from its corpus watermark. It must include the author's positive voice, not only the
negative space of cuts and rewrites.

Later, the **async semantic worker** calls a fast/local model on high-friction bursts. It writes
**Semantic Lineage Nodes** classified as `tone_shift`, `abandoned_branch`, `ai_rejection`,
`structural_cut`, or `refinement`, and feeds that evidence back into the rolling profile. Negative
evidence — pruned posts, pruned bot edges, and human edits to AI turns — carries weight alongside
authored prose. Explicit rules outrank statistical inference; inference never silently overrides a
pinned rule. No worker may mutate an authored post body.

## 5. DSH plugin and Active Mode boundary

`dsh-plugin-stet` is the first and only active head. It reads settled posts as Markdown, mounts the live
CM6 + Automerge + `@stet/pulse` stack only on the active composer, and sends normalized pulse batches to
`stet-vault` through a typed host port. Its MVP surface is a minimal old-school Reddit thread: nested
posts, Reply, Prune (collapsed stub), Cue Turn, associative flair pills, and Reader Mode. It never opens
SQLCipher, holds a key, or writes a post body except through an explicit human editing action.

The author has Summoned (default), Active — Drafting, and Active — Revising profiles. Automatic recipes
are priority-ordered `undo_fork > cut_check > loop_breaker > voice_drift > stall_bridge`; a manual
`whole_work_upgrade` sweep is available in Summoned. Four deterministic runner guardrails apply:
cheap `NO_OP` gatekeeper, single-winner burst arbitration, in-flight `tx_id` staleness drop, and the
3-card budget / 90 s cooldown / post-dismissal mute. `docs/ACTIVE_MODE.md` is binding.

The lineage worker and the gated Active Mode gate/draft calls are the only active model call lanes in
this plan. Neither writes main text, and both fail closed for `vault_only` posts and their descendants.
There is no active MCP tool surface or Hermes `/v1/runs` adapter in the DSH-first path; both are
deferred.

## 6. Non-negotiable invariants

1. **Strict authorship boundary.** A bot has full tool access and can create child posts, margin cards,
   and proposed `post_edges`; it may never mutate human-authored post text. Changes to human prose enter
   only through a margin card a human accepts or modifies. No agent-authored main-document change exists.
2. **Vendored editor and Automerge 3.x rules.** Vendor the ~80-line CM6 + Automerge 3.5.0 binding. Use
   `ImmutableString` for node ids, post ids, enums, and cursors. Blank-line blocks and ATX headings are
   separate persistent anchors. Log explicit undo as a first-class signal. Include the cross-app
   cut/paste register.
3. **Encrypted, durable storage.** SQLCipher from WP2 with WAL, one async write queue, and
   `synchronous=FULL`. Surface durability only on `DurableAck`. Test-key injection is mandatory so tests
   never wait on an OS Keychain.
4. **Silent cryptographic identity.** Generate a `secp256k1` root silently on first launch and derive
   NIP-06 child keys per bot. Recovery-phrase export lives in Settings only; zero onboarding key UI.
5. **Toolchain pinning.** Use Vite 8 and pin the TypeScript version that passes the initial spike; do not
   adopt a newer major blindly. Do not redo the registry version research already recorded in
   `docs/PROPOSAL.md`.
6. **Local by default.** No social/relay networking in the MVP. AI export is opt-in. `vault_only` is a
   hard local refusal, not a UI hint, and covers a post's entire causal subtree.

## 7. DSH-first work packages and phase gates

Work sequentially unless marked parallel; commit and update `docs/STATUS.md` after every work package.

| WP | Scope | Gate |
|---|---|---|
| **WP0** | This spec, `PULSE_SCHEMA.md`, `CORE_SCHEMA.md`, `ACTIVE_MODE.md`, Cargo + pnpm workspace scaffold; Hermes/MCP retired from the active plan | clean commit on `main` |
| **WP1** | `@stet/pulse` L0 plus tiny CM6 adapter and vendored Automerge/ImmutableString boundary | Vitest passes synthetic timing, anchor persistence, `ImmutableString` merge |
| **WP2** | `stet-vault::store` + `burst`: SQLCipher, keys, posts/post_edges, Automerge snapshots, pulse ingestion, L2 metrics | headless `cargo test` for encrypted reload, tree/edge queries, privacy, every burst trigger |
| **WP3** | `dsh-plugin-stet`: settle posts as Markdown, live composer only, Reply/Prune/Cue Turn/flair/Reader Mode, live pulse → vault | plugin loads in DSH, live bursts persist, nested thread + pruned stubs render, Cue Turn creates a child post |
| **WP4** | `stet-vault::lineage`, all four guardrails, Ghost View / margin cards | E2E typing → L2 → L3 → taste → gated Active Mode card plus staleness-drop test |

Hard gates: do not unlock WP2 until WP1's Vitest gate is green; do not unlock WP3 until WP2's
`cargo test` gate is green and committed. Delegation must use the fallback chain
`claude sonnet-5-5` → `agy --model gemini-4-carbon-medium` → `delegate_task` on `zai/glm-5.4`, must
start writing files/tests within the first 25% of its tool budget, and must hand off via
`docs/STATUS.md` with files, exact test commands/results, and the next step.

## 8. Out of scope for the DSH-first MVP

Hermes `/v1/runs`, `stet-mcp`, ACP/webhooks, Nostr relay connections, WebRTC sync, NIP-23 publishing,
multi-user login, a public recipe marketplace, a standalone Tauri shell, and an always-running OS-wide
keystroke capture daemon. Relay/P2P can be added later because identity and CRDTs are multi-actor; none
of it is required for the first local writing loop.
