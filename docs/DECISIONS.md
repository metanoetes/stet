# Decisions — approved 2026-12-06

> **Core-first supersession — 2026-12-20.** The DSH-first rebuild is authoritative in `SPEC.md`,
> `docs/PULSE_SCHEMA.md`, and `docs/ACTIVE_MODE.md` wherever this file differs. In particular the
> post-centric `posts`/`post_edges` model, the precedence
> `undo_fork > cut_check > loop_breaker > voice_drift > stall_bridge`, and the four guardrails in
> `docs/ACTIVE_MODE.md` supersede older document/thread/cooldown rulings below. Hermes and MCP are
> deferred. The rest of this file is historical and migration reference.

Authoritative for the pre-core-first implementation. Any coding agent working in this repo reads this before `SPEC.md` §7 work resumes.
`docs/PROPOSAL.md` is the analysis; this file is the ruling.

## The twelve open questions

| # | Decision |
|---|---|
| 1 | **Vendor** the CM↔Automerge binding (~80 lines, MIT, attributed). Do not install `@automerge/automerge-codemirror@0.2.0`. |
| 2 | **Accept** cursor-witness anchors; `end` is written at edit time from the pre-edit paragraph map and is authoritative from then on. |
| 3 | Paragraph = blank-line-separated block **plus ATX headings as their own node**. |
| 4 | Keychain-backed silent identity. Recovery phrase **export exists in Phase 1** — see guardrail G1. |
| 5 | Keep **NIP-06** (`m/44'/1237'/<account>'/0/0`) despite its `unrecommended` flag. Interop wins. |
| 6 | **SQLCipher at rest in Phase 1**, keyed from the same KEK — see guardrail G2. |
| 7 | Stamp-only signatures in Phase 1 (`author` field; `sig` columns NULL). |
| 8 | **Explicit undo events**, not CM `history()`. Undo is a Layer 3 signal. |
| 9 | Spike that the `ai` mark survives merge. **Do not productize** it in Phase 1. Mark values must be **scalars** (measured: Automerge 3.5.0 rejects objects with "Invalid mark value"), so attribution is two marks — `ai` = proposal id, `ai_modified` = `"1"` — not one object. |
| 10 | One append per Automerge change, acked before the badge reads durable — see guardrail G3. |
| 11 | Accept the in-process "last cut" register; cross-app pastes mint new nodes. |
| 12 | Vite 8 adopted. **TypeScript 7 is not adopted blind** — pin the newest TS that passes the spike. |

**Closed fork (2026-12-06): stay on `bip32`'s `secp256k1-ffi` backend; do not switch to `k256`.** The
argument for `k256` was wipe-on-drop of the intermediate `m/44'/1237'/…` scalars, which `secp256k1-ffi`
leaves in freed memory. On inspection it buys nothing at this threat model: the 32-byte seed and the
account secret are live in the same process for the whole derivation, so anyone who can read a freed
heap can read the live secret too. Zeroizing the intermediates would be hygiene theatre, paid for with
churn in the one module where a mistake is expensive. The final secret is already `Zeroizing`, the
`Account` `Debug` is redacted, and `Account::secret` is the only exit. If signing ever moves to a
long-lived process or a memory-hardening story appears (mlock, separate key daemon), revisit then.

## Guardrails (binding, from the author)

**G1 — #4:** Recovery-phrase export lives **only** behind a Settings/Export action. First launch stays silent:
no key UI, no modal, no prompt. Invariant 4 is not negotiable.

**G2 — #6:** The Rust store must accept an **injected key**. Automated tests (`cargo test`, CI, headless)
use an ephemeral/test key and must never touch the OS keychain — no keychain prompts, no hangs. The
keychain is a runtime adapter behind a trait, never a test dependency.

**G3 — #10:** WAL mode **plus an async write queue**, so `synchronous=FULL` never blocks the CodeMirror
input loop on rapid typing. `DurableAck` is minted by the queue's commit, not by the keystroke handler.

## Phase 3 ruling — Author Taste Profile (decided 2026-12-06, spec: `docs/taste-profile.md`)

- The profile is **user-inspectable, editable and non-destructively resettable**. Reset and mute are
  watermarks and states, never deletes: `l1_events`, `l2_bursts`, `l3_lineage` and every Ghost View
  evidence pointer survive a reset untouched.
- Traits carry `active` / `pinned` / `muted` states plus hand-written **Author Rules**. `muted` traits
  are excluded from the Main Agent's context **and** passed to the Layer 3 worker as negative
  constraints, so the extractor stops re-deriving what the author refused.
- Per-document scoping: `global` | `document_only` | `excluded`, held on `docs.taste_scope`.
- **Phase 1 builds none of this.** No `taste_traits`, no `taste_settings`, no `author_rules`, no taste
  UI, no extraction. The only Phase 1 obligation is that `docs` stays ALTER-able, proven by
  `store::docs_accepts_taste_columns_future_migration` (verified on system SQLite 3.53.1: existing rows
  read `'global'`, the CHECK bites, no table rebuild).

## Phase 4 ruling — margin proposals, Modify, staleness, Active mode (decided 2026-12-06, spec: `docs/margin-and-modes.md`)

**Active Mode has its own binding spec: `docs/ACTIVE_MODE.md` (2026-12-07).** It supersedes any looser
reading of the toggle below: three modes (Summoned / Active-Drafting / Active-Revising), five named
recipes with explicit `NO_OP` contracts, one shared system prompt, and an output schema whose violations
are rejected by a validator rather than by retrying with a firmer prompt. Profiles gate recipes **by name
in the runner**, so Drafting physically cannot reach `undo_fork`/`cut_check`/`voice_drift`.

- **Split/merge lineage is Phase 1, not Phase 4.** `nodes.parent_id` / `merged_into` / `end_kind` and
  `Anchor.parent` / `end.into` already exist; S4 must **write** them in the same Automerge change as
  the edit and prove a lineage walk resolves for both halves of a split. Without it Ghost View silently
  goes blank on half of every split paragraph, which breaks the product's central claim.
- **Modify** = the author edits the proposal **in the card**, then applies; the document receives
  `final_text` as one **human-authored** change with `ai` mark `{proposal, modified: true}`. Both diffs
  are kept: `before_text → proposed_text` (what the model wanted) and `proposed_text → final_text`
  (what the author corrected — the highest-weight Layer 3 signal in the system). Never collapse them.
- **Staleness**: a proposal carries `base_heads`. It is stale if current heads differ **or** the
  anchored node's text is no longer `before_text`. Stale proposals cannot be accepted or modified —
  the card offers recompute. **No auto-rebase** (applying an old diff to new text is how the wrong
  sentence lands in the wrong paragraph), and the check plus the write happen inside one change
  callback with no `await` between them.
- **Active mode cooldowns are the feature, not tuning**: per-node 20 min, per-document 6 nudges/hour,
  one dismissal silences that node for the session, two silence the document. Every nudge names the
  friction event that fired it. Cooldown state is in memory, never in the CRDT.

## Thread DAG ruling — threads are two levels, not a tree of arbitrary depth (decided 2026-12-07, spec: `docs/thread-dag.md`)

- **Two levels, enforced in the schema.** Level 1 is a comment on the paragraph (`thread_messages`, no causal edge);
  level 2 is a reply, with one `reply` parent or two-or-more `merge` parents. A message with a causal parent may not
  parent another: `0006`'s `thread_edges_two_levels` trigger refuses it. The renderer therefore has one indent and no
  collapse-inside-collapse; relaxing the cap later means dropping one trigger, not rewriting the margin.
- **A merge is why this is a DAG and not a tree.** Synthesising two comments into one reply is the case a `parent_id`
  column cannot express, so edges are their own table and are **append-only**.
- **Associative kinds make no claim about descent.** `contradicts`, `echoes` and `tag` exist in `thread_edges` and are
  tested at the store layer, but no command writes them yet: a flair is a UI affordance that has to earn its place.
- **What the schema cannot check, the store checks first.** `merge` needs two or more distinct parents; a per-row
  trigger cannot see a final count inside a transaction, so `thread_reply_to` validates and the trigger stays the
  second belt.
- **Nothing is silently re-parented.** An edge to a message outside the thread is refused; an edge the renderer cannot
  place (a hand-written third level, or a cycle) becomes an *orphan* the margin reports, never a promoted root.

## Hermes lane ruling — D3: loopback `/v1/runs`, and nothing else in the MVP (decided 2026-12-07, detail in `docs/DEFERRED_HERMES_BRIDGE.md` §4)

- **The lane is `POST http://127.0.0.1:8642/v1/runs` + `GET /v1/runs/{id}/events`.** ACP is deferred (single-session
  stdio, awkward for concurrent branches); webhook is ruled out (inverts control flow onto the desktop app). The lane is
  enabled only after `GET /v1/capabilities` lists `runs` and `run_events`; otherwise Stet says AI is unavailable and
  writes nothing.
- **`previous_response_id` is never sent.** Measured in v0.23.5: the response store keeps `[{role, content}]` text pairs
  only, is an LRU of 100, and an unknown id silently runs the turn with no history. **Explicit `conversation_history`
  every turn, built from Stet's own rows.** A supplied history is authoritative (Hermes does not also fold its own
  SessionDB row in); an EMPTY one is not the same request — Hermes then loads its own transcript, so a post with a parent
  must never send an empty array.
- **The plaintext boundary is stated, not implied.** Cueing a turn writes paragraph text and bot replies into
  `~/.hermes/state.db` and `~/.hermes/response_store.db`, plaintext, and then to whatever provider Hermes routes to.
  The vault stays encrypted; the agent's copy does not. A per-document `vault_only` flag (default off, refused in Rust,
  enforced on every outbound lane) is the guardrail; it is not built yet and is `0007` when the lane exists.
- **The in-process `net/` lane is untouched.** This adds a lane; it does not retire one (D2 stays open, and the
  guardrail tests keep scanning for a second door).

## Document policy ruling — `vault_only`, and D1 (decided 2026-12-07)

- **`docs.vault_only` (0007) is the author's promise, enforced in Rust.** With it on, the in-process agent lane
  (`proposal_request`, `proposal_recompute`) and the Layer 3 worker refuse a document, and the Hermes lane will refuse it
  at its door. The panel toggle only records the flag; hiding a button is not a guardrail. Default off, reversible, and
  read from the same row and the same panel as the taste scope because it is a column on `docs`, not a taste trait.
- **Queued `l3_jobs` rows are skipped, not deleted,** while the flag is on: turning it back off resumes the work
  instead of losing it.
- **D1 is ruled and now built (`0008_node_text`, 2026-12-07).** The webview projects `node_text`. Rust cannot read a paragraph (no `automerge` in the crate), so the
  write that commits a change also upserts the text of the paragraphs it touched, with the heads it produced. A read
  whose heads do not match the frontier is refused rather than served. This also turns `before_text` in
  `propose_margin_card` and `observed_node_text` in a resolution from *trusted* into *checked* (`docs/DEFERRED_HERMES_BRIDGE.md`
  §6). Cost: migration `0008`, one upsert per changed paragraph, ~1 MB per 100k characters.

## Invariant ruling — a model call never rides the persistence chain (decided 2026-12-07)

- Every IPC call goes through one promise chain so that `append_events` for change N cannot overtake `append_change` N.
  **Model-backed commands are detached from it**: `proposal_request`, `proposal_recompute` and the six `agent_*` calls.
  A 60 s call (about 120 s with the connect retry) on the chain queued every keystroke's `append_change` behind it, so
  the badge sat silent while the author typed into a document that was not persisting.
- `DurableAck` is the only honest persistence signal the interface has. Nothing slow may delay it, and nothing may make
  the badge lie.
- The price is ordering, paid at the call site: a detached command that inserts a row naming a fresh paragraph waits for
  the caller's own write first (`lastPersist` in the pane), and Rust still refuses a row whose node it has not seen.
- Pinned by a test: a keystroke's `append_change` must settle while `proposal_request` is still in flight. Put the call
  back on the chain and it hangs.

## Phase 3 ruling — model access and the taste profile (decided 2026-12-06)

- **AI is off until the author turns it on.** No provider is configured on first launch; nothing is
  fetched, no background model is contacted, and the app is a plain writing instrument until Settings
  says otherwise. This is the only default that keeps "private AI by default" literally true.
- **Local-first recommendation: Ollama on loopback** (`http://127.0.0.1:11434`). The panel probes
  `/api/tags` and lists installed models rather than inventing a model id. Cloud providers
  (OpenAI-compatible, Anthropic, Gemini) live in the **same** panel as BYOK, so a cloud key is always an
  explicit act with a visible endpoint.
- **API keys live in the OS keychain, never in SQLite and never in the webview.** Commands may set a key
  and report whether one exists; no command ever returns a key to the renderer.
- **Two separate configs**: the Background/Lineage model (small, cheap, runs often) and the Main Writing
  Agent (frontier, runs when summoned). They are different jobs and must not share a default.
- Settings is also where **recovery-phrase export** finally lands (guardrail G1): first launch stays
  silent, export is an explicit action behind a confirmation.
- Taste profile: `docs/taste-profile.md` is authoritative for Phase 3 — structured traits with
  `active`/`pinned`/`muted`, manual Author Rules, watermark resets that never touch L1–L3, and
  per-document scope `global` | `document_only` | `excluded`.

## Standing rules for this repo

- Pure logic is pure: `src/core/**` and `src-tauri/src/core/**` take no DOM, no Tauri, no network, no clock.
- Durability is never faked. The browser adapter cannot mint a `DurableAck`.
- The AI never holds an Automerge actor. `assertNoAgentAuthors` enforces it.
- Append-only tables are enforced by SQLite triggers, not by convention.
- A claim of "done" means the exit criterion ran, not that the code looks right.
