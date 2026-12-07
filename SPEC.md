# SPEC

> Pasted 2026-12-06. Authoritative product spec for the Automerge rebuild.

# Project Specification: Local-First AI Prose Writing Harness

## 1. Project Vision & Core Thesis
Build a local-first desktop application for writing prose that preserves a **100% lossless log of every edit, deletion, pause, and AI rejection**. 

Unlike standard AI editors that only see a flattened snapshot of the current document, this harness captures the *negative space of writing*—what was rewritten, what was cut, and what AI suggestions were dismissed—and compresses that history into **Semantic Lineages**. These lineages power two core features from the same underlying engine:
1. **Smart Replay:** A human-facing timeline scrubber and paragraph "Ghost View" to inspect how a piece evolved.
2. **Context-Aware Private AI:** A BYOK (Bring Your Own Key) AI collaborator that infers the author's voice, mental state, and stylistic preferences from their revision history without drowning in raw keystrokes.

---

## 2. Non-Negotiable Design Invariants
1. **Strict Authorship Boundary:** Every character in the main document must be deliberately typed or explicitly accepted by a human author. The AI **never** mutates the main text directly. Even when proposing inline rewrites or continuations, proposals appear as cards in the margin and only enter the main document upon explicit acceptance.
2. **Private AI by Default:** An author's edit history, semantic lineages, taste profile, and AI margin proposals belong strictly to that author's local store. The Author Taste Profile is user-inspectable, editable, and non-destructively resettable—resetting or muting traits never deletes the lossless Layer 1–3 history.
3. **Multiplayer-Ready, Local-First Today:** Do not build social features or relay networking in the MVP, **but** bake in multi-actor CRDTs and cryptographic identity from day one so private P2P multiplayer (Nostr relay signaling + WebRTC + NIP-44 encrypted offline deltas) can be added later without a rewrite.
4. **Zero-Friction Onboarding:** Never ask the user to manage Nostr keys or paste an `nsec` on launch. Generate keys silently under the hood.

---

## 3. Tech Stack
* **Desktop Shell:** Tauri (Rust backend + TypeScript/React frontend)
  * *Why:* Native SQLite persistence, zero CORS restrictions for BYOK LLM APIs, and direct access to local models (Ollama / llama.cpp) for $0 background processing.
* **Editor:** CodeMirror 6 (Markdown-first with Live Preview decorations; styled cleanly for prose, not as a code IDE).
* **CRDT & History Engine:** Automerge (bound to CodeMirror 6) for built-in Git-like DAG history, time-travel, branching, and per-actor attribution.
* **Local Storage:** SQLite (via Tauri Rust backend) for persisting Automerge documents, raw edit metadata, Layer 2 bursts, Layer 3 lineages, margin threads, and key material.
* **Identity Layer:** Local `secp256k1` keypairs. Silently generate a root keypair for the human author on first launch, and deterministically derive (NIP-06 / BIP-32) an operator-linked child keypair for each AI agent. Stamp all edits, comments, and proposals with the actor's `pubkey`.

---

## 4. Architecture: The 3-Layer Data Pipeline

### Layer 1: Immutable Event Log (Lossless, Local)
* Powered by Automerge's change DAG + a local SQLite append-only index.
* Assign a **persistent `node_id`** (anchor) to every paragraph/block so the system can track *what became what* even if a paragraph is cut and pasted elsewhere.
* Every atomic change records: `tx_id`, `timestamp`, `actor_pubkey`, `node_id`, operation type, and diff payload.

### Layer 2: Deterministic Burst Chunking (Zero LLM Cost)
* A fast background worker groups raw Layer 1 edits into **Edit Bursts (`DiffSnapshot`)** without calling any LLM.
* Close a burst and emit a snapshot when any boundary triggers:
  * **Temporal pause:** Typing stops for > 3–5 seconds.
  * **Spatial jump:** Cursor moves to a different `node_id`.
  * **Structural event:** Pressing `Enter`, pasting a block, deleting > 20 characters at once, or accepting/rejecting an AI margin proposal.
* Compute a **friction metric** per burst (e.g., `chars_deleted / chars_inserted`, rewrite count on the same `node_id`, stall duration). Flag high-friction bursts as high-signal events.

### Layer 3: Semantic Lineage Extraction (Async, Local or Cheap BYOK Model)
* Periodically (or after high-friction bursts), send Layer 2 `DiffSnapshots` to a fast, cheap/local model (e.g., Ollama, Gemini Flash, Claude Haiku) to compress them into **Semantic Lineage Nodes** stored in SQLite:
  ```json
  {
    "lineage_id": "lin_104",
    "node_id": "para_8a2f",
    "tx_range": [4010, 4095],
    "classification": "tone_shift | abandoned_branch | ai_rejection | structural_cut | refinement",
    "before_state": "...",
    "after_state": "...",
    "inferred_intent": "Cut explicit emotion and adverbs in favor of a sharper verb.",
    "ai_involvement": "none | accepted_ai_suggestion | modified_ai_suggestion | rejected_ai_suggestion"
  }

```

* Maintain a concise, rolling **Author Taste Profile** synthesized from Layer 3 nodes (weighting human-authored prose and human edits *to* AI proposals highest to avoid model collapse). Synthesis must support non-destructive watermark resets, per-document exclusion/scoping, user-pinned/muted traits, and manual Author Rules (see `docs/taste-profile.md` for the Phase 3 spec).

---

## 5. Interface & AI Interaction Model

* **Canvas:** Clean, distraction-free CodeMirror 6 prose editor with Markdown Live Preview and subtle margin indicators on paragraphs with comments or history.
* **Margin Sidebar (Google Docs-style):**
* Supports threaded comments and **AI Inline-Edit Proposal Cards** (showing a clean diff against the anchored `node_id` with `Accept`, `Modify`, and `Dismiss` actions).
* Accepting a proposal writes it to the Automerge doc attributed to the human's acceptance (preserving provenance of the AI origin). Dismissing it logs an `ai_rejection` event to Layer 2/3. **Modify** means the author edits the proposal *in the card* and applies their edited text as one human-authored change; the diff from proposed to final is the highest-weight taste signal and is kept separately from the before→proposed diff. Every proposal carries the heads it was computed against: a proposal whose heads (or whose anchored paragraph's text) have moved is **stale**, and staleness means recompute — never auto-rebase. Active mode's per-node and per-document cooldowns are part of the feature, not tuning. See `docs/margin-and-modes.md`.


* **AI Mode Toggle:**
* **Summoned Mode (Default):** Silent background logging; AI never interrupts and only responds when explicitly invoked on a selection/paragraph or via a comment.
* **Active Mode:** Grants the AI permission to initiate in the margins *only* when Layer 2 detects a friction trigger (e.g., rewriting the same sentence 3+ times, deleting a full paragraph, stalling). Still strictly margin-only.


* **Main Agent Context Strategy:**
* *Always in context:* Current document (with lightweight attribution markers distinguishing human vs. accepted-AI text) + the rolling Author Taste Profile.
* *On-demand via tool calls:* Expose tools to the agent such as `replay_node_lineage(node_id)` and `get_recent_friction_events(limit)` so it fetches granular history only for the relevant passage.


* **Smart Replay UI:**
* Bottom timeline scrubber with zoom levels: `Keystrokes (L1)` | `Bursts (L2)` | `Milestones (L3)`.
* **Ghost View:** Clicking any paragraph opens a clean side/overlay view of its Layer 3 lineage ("what became what").



---

## 6. Phased Implementation Plan

Execute one phase at a time. Verify each phase works end-to-end before moving to the next.

* **Phase 1 — Foundation & Instrumented Editor:**
* Scaffold Tauri (Rust + React/TypeScript) app with SQLite.
* Implement silent local `secp256k1` root keypair generation + NIP-06 child keypair derivation for the default AI agent.
* Integrate CodeMirror 6 + Automerge with clean prose styling and persistent paragraph `node_id` tracking.
* Persist Automerge changes and Layer 1 event metadata to SQLite.


* **Phase 2 — Burst Chunker & Replay Scrubber:**
* Implement the deterministic Layer 2 burst chunker and friction metric calculator.
* Build the timeline scrubber UI to replay a writing session across Layer 1 and Layer 2 states.


* **Phase 3 — Layer 3 Lineage Worker & Ghost View:** *(implemented — see `docs/STATUS.md`)*
* Settings for model access supporting OpenAI-compatible, Anthropic, Gemini, and local Ollama endpoints, in two slots ("Background/Lineage Model" vs. "Main Writing Agent"). Keys are keychain-only and never stored in the vault; AI is **off** until the author enables it.
* Implement the async Layer 3 lineage extractor and rolling Author Taste Profile (structured traits with `active`/`pinned`/`muted` states, manual Author Rules, non-destructive watermark resets, per-document scoping — spec: `docs/taste-profile.md`).
* Add `Milestones (L3)` to the scrubber and build the per-paragraph Ghost View.


* **Phase 4 — Margin Agent & Mode Toggle:** *(in progress — margin backend is uncommitted; see `docs/STATUS.md`)*
* Build the margin sidebar with threaded comments and inline-edit proposal cards (`Accept` / `Modify` / `Dismiss`; lifecycle, staleness and cooldowns in `docs/margin-and-modes.md`).
* Wire up the Main Agent with tool calls (`replay_node_lineage`, `get_recent_friction_events`), served by a local stdio MCP server (`docs/HERMES_BRIDGE.md`).
* Implement the `Summoned` / `Active — Drafting` / `Active — Revising` modes and the five Active Mode recipes (`docs/active-mode.md`), with the four runner guardrails enforced deterministically in Stet.



*(Out of scope for MVP, do not implement yet: Nostr relay connections, WebRTC P2P sync, NIP-23 publishing, multi-user login UI.)*

**Addendum 2026-12-07 — the agent runtime is delegated, not built here.** Stet keeps the vault, the instrumented editor, the
layers, the deterministic runner and the validator; the *agent* (model routing, tool loop, prompt library) is Hermes.
Stet exposes a local stdio MCP server for reads and for the one margin-card write, and dispatches Active Mode triggers to
Hermes (`hermes acp`, v0.23.5) — contract: `docs/HERMES_BRIDGE.md`. Delegation changes **nothing** about the strict
authorship boundary: no MCP tool, skill or agent session may append an Automerge change, and an Accept is refused unless
the change it names is human-authored and built on the proposal's `base_heads`. The in-process `net/` lanes stay for
offline use. Three decisions gate the bridge — D1 (where paragraph text comes from), D2 (bare coexistence of the two
lanes), D3 (ACP or webhook) — recorded in `docs/STATUS.md` §4; do not assume answers to them.

---

## 7. Instructions for You (the Coding Agent)

1. Start by proposing the **project directory structure**, **SQLite schema**, and **Automerge document schema** for Phase 1.
2. Flag any package compatibility issues (specifically between the latest CodeMirror 6, `@automerge/automerge`, `@automerge/automerge-codemirror`, and Tauri v2) before scaffolding.
3. Wait for my approval on the architecture and schemas, then scaffold and implement **Phase 1** completely before touching Phase 2.
