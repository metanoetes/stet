# DEFERRED — old Hermes/MCP bridge (not in the DSH-first plan)

> **Deferred 2026-12-20.** The active DSH-first build drops Hermes and `stet-mcp` from the plan. This
> file describes the earlier document-centric design and is retained only as history. Nothing here is
> a current contract; use `SPEC.md`, `docs/PULSE_SCHEMA.md`, and `docs/ACTIVE_MODE.md`.

# HERMES_BRIDGE — the MCP tool surface and the loopback run lane

Status: **design, 2026-12-07.** Binding for WP3 (WP4/WP5 consume it). Nothing here is built yet; every shape below is
either taken from code that exists (named inline) or marked *proposed*.

Read `docs/STATUS.md` first. This document exists because the delegation plan was written against a pre-Automerge
baseline; the schemas below are the plan's five tools reconciled with the rows the app actually stores.

---

## 0. The one invariant the bridge exists to keep

**No AI tool may mutate the main document.** In this repo that is not a policy, it is a shape:

- the only command that appends an Automerge change is `append_change`, and the webview alone calls it;
- `workers/propose.rs` holds no Automerge actor and has no way to name one;
- an Accept is refused unless the change it names exists, is authored by the **human** key, and was built directly on
  the proposal's `base_heads` (`core::proposals::check_applied_change` → `ChangeNotHuman`, `ChangeMissing`).

The bridge must not add a sixth door. Everything below is a read, or a row that a human must then click.

---

## 1. Topology: one process holds the key

```
Stet (Tauri)  ──owns──>  SQLCipher vault  (WAL, one write queue, DurableAck)
   ▲   │
   │   └── local IPC (unix socket / Tauri IPC) ──>  stet-mcp  (stdio MCP server, thin client)
   │                                                    │
   └────────────── HTTP `/v1/runs` (loopback :8642) ─────┴──>  hermes gateway (agent runs, SSE events)
```

`stet-mcp` **never opens the database.** Reasons, all of them already true of the app: the key lives in the OS keychain
and is fetched by the daemon; the writer queue is single-writer and the durable badge is a `DurableAck`, so a second
process writing would break the only honest signal the UI has; and a `query_only` reader opened by a foreign process
cannot see the daemon's open WAL state consistently with the heads the app is showing.

So `stet-mcp` is ~200 lines: parse MCP over stdio, forward each tool call to the daemon, return the daemon's JSON. Its
own tests fake the IPC port — the same pattern `net::Transport` uses, which is why no test in this repo opens a socket.

Verified against the installed Hermes (v0.23.5):

```bash
hermes mcp add stet --command /Applications/Stet.app/Contents/MacOS/stet-mcp
hermes mcp test stet            # discovery + tool listing
```

---

## 2. Read tools (four)

**Status (2026-12-07): built at the data layer** — `store::tools`, with no socket, no MCP framing and no Tauri, so every
refusal below is decided in one place and the transport cannot forget one. Each tool asks `vault_only` first, before it
reads a row (`docs/DECISIONS.md` § *a model call never rides…* and §6's second constraint). The transport (`stet-mcp`, §7)
and the remaining §3 refusals are the next slice.

All four are served from a `query_only` reader inside the daemon, the same path Ghost View uses
(`store/ghost.rs`, `store/taste.rs`). None of them can write; none takes a key; none makes a model call.

Payloads below are **snake_case** for MCP convention. The wire DTOs they are built from are camelCase in JSON; the
mapping is mechanical and must be written once, in Rust, not in the plugin.

### 2.1 `get_document_with_attribution(doc_id)`

**Blocked on D1 (§6)** — Rust cannot project text today. The contract, so the shape is fixed before the source is:

```json
{
  "doc_id": "d_…",
  "heads": ["<64-hex>", "…"],
  "paragraphs": [
    {
      "node_id": "n_…",
      "index": 0,
      "kind": "heading" | "paragraph",
      "text": "…",
      "attribution": { "human_chars": 412, "accepted_ai_chars": 96, "rejected_ai": false }
    }
  ],
  "open_proposals": [
    { "proposal_id": "p_…", "node_id": "n_…", "stale": true, "staleness": "heads_changed" }
  ]
}
```

`heads` is not decoration: it is what `propose_margin_card` must echo back as `base_heads`, and it is how staleness is
computed without ever storing a flag.

### 2.2 `replay_node_lineage(doc_id, node_id)`

Exactly `store::ghost::lineage_for_node` (`LineageForNodeOut`), renamed fields only:

```json
{
  "node_id": "n_…",
  "lineage": [
    { "lineage_id": "l_…", "node_id": "n_…", "tx_range": [41, 63],
      "classification": "tone_shift" | "abandoned_branch" | "ai_rejection" | "structural_cut" | "refinement",
      "before_state": "…", "after_state": "…", "inferred_intent": "…",
      "ai_involvement": "none" | "accepted_ai_suggestion" | "modified_ai_suggestion" | "rejected_ai_suggestion",
      "model_id": "…", "created_ms": 0 }
  ],
  "nodes": [
    { "node_id": "n_…", "witness": "alive" | "merged_into" | "deleted", "born_kind": "init" | "split" | "paste" | "move" | "repair",
      "born_tx": 12, "parent_id": null, "split_from": null, "merged_into": null, "end_tx": null, "lineage_count": 3 }
  ]
}
```

A paragraph the document does not have answers **empty**, not an error — same as the command. The `witness` field is the
honest one: a deleted paragraph's text is gone, and the tool must not pretend otherwise.

### 2.3 `get_recent_friction_events(doc_id, limit)`

`Vec<BurstDto>` (`store/wire.rs`), newest first, `limit` clamped to 100:

```json
{ "bursts": [
  { "burst_id": 7, "doc_id": "d_…", "node_id": "n_…", "tx_first": 41, "tx_last": 63,
    "t_start_ms": 0, "t_end_ms": 0, "close_reason": "pause" | "node_jump" | "enter" | "paste" | "big_delete" | "ai_resolution",
    "chars_ins": 120, "chars_del": 96, "del_ins_ratio": 0.8,
    "rewrite_count": 3, "stall_ms": 24000, "high_friction": true,
    "config_json": "…" }
] }
```

`high_friction` is what the Active-Mode trigger reads; `config_json` is the burst's thresholds, included so a recipe can
say *why* it fired instead of asserting it.

### 2.4 `get_taste_profile(doc_id?)`

`TasteProfileOut` (composition lives in `store/taste.rs::build_profile`, one read snapshot). Ship the **effective**
block, not the raw rows, plus the negative space:

```json
{
  "doc_id": "d_…",
  "doc_scope": "global" | "document_only" | "excluded",
  "effective": {
    "traits": [ { "trait_id": 4, "statement": "…", "weight": 0.7, "status": "in_context" | "omitted" | "muted" } ],
    "rules":  [ { "rule_id": 2, "text": "…", "priority": 10 } ],
    "negative": [ { "trait_id": 9, "statement": "never uses em-dash asides" } ]
  },
  "watermarks": { "global_reset_at_ms": null, "doc_reset_at_ms": null }
}
```

`negative` is the point of the tool: Active Mode's first rule is "read the negative space first", and a muted trait is a
constraint, not a statistic.

---

## 3. The one write tool: `propose_margin_card`

The plan gives one tool with `action ∈ {COMMENT | INLINE_EDIT}`. The repo already splits those into two stores — a
comment is a `thread_messages` row, an inline edit is a `proposals` row with `before_text`/`proposed_text`/`base_heads`.
Keep one tool, one schema, a discriminated payload, and let the *daemon* route it:

```json
{
  "doc_id": "d_…", "target_node_id": "n_…", "action": "COMMENT",
  "body": "…", "thread_id": null
}
```
```json
{
  "doc_id": "d_…", "target_node_id": "n_…", "action": "INLINE_EDIT",
  "before_text": "<exact current paragraph text>", "base_heads": ["<64-hex>", "…"],
  "proposed_text": "…", "rationale": "…", "thread_id": "t_…",
  "evidence": { "lineage_ids": ["l_…"], "burst_ids": [7] },
  "idempotency_key": "<sha256 of doc_id|node_id|recipe|tx_last>"
}
```

Answers `{ "written": true, "id": "p_…|t_…", "commit_seq": 12 }` or `{ "written": false, "refused": "<code>", "why": "…" }`.

**Refusals, all fail-closed, none retried:**

| code | when |
|---|---|
| `unknown_node` | `target_node_id` not in `nodes` for this doc, or `end_kind IS NOT NULL` |
| `stale` | `base_heads` ≠ current heads, or `before_text` ≠ the paragraph's text now |
| `nothing_to_propose` | `proposed_text` == `before_text`, or either is empty |
| `not_one_paragraph` | `proposed_text` contains a blank line (a card is one paragraph) |
| `bad_evidence` | a `lineage_id`/`burst_id` the app cannot show the author |
| `recipe_not_enabled` | the recipe is not licensed by the current profile (`drafting` gates by name, not by prompt) |
| `over_budget` | ≥3 unread AI cards, inside the 90 s cooldown, or muted on `(node_id, recipe_id)` |
| `duplicate` | `idempotency_key` already written |

**Status (2026-12-07): built at the data layer** (`store::tools::propose_margin_card`), deciding **all nine** refusals:
`vault_only`, `unknown_node`, `stale` (heads *and* the paragraph's projected text), `nothing_to_propose`,
`not_one_paragraph`, `bad_evidence`, `recipe_not_enabled`, `over_budget`, `duplicate`.

Two of them are not the tool's to know alone, and are passed in rather than guessed: `CardPolicy` carries the recipe, the
session profile's answer for it (`recipe_enabled` — the mode lives in the runner's memory), the session's mutes and its
start time. `over_budget` is the three §6 conditions one call can see (a mute on the recipe, a card less than 90 s old, three
unread agent cards); the runner's per-paragraph dismissal rule stays where the session is. `duplicate` is `0010_tool_calls`,
keyed `(doc_id, idempotency_key)`, and the refusal names the id the first call produced. A transport that omits the key
gets no idempotency — it is the caller's promise, not the store's guess.

`COMMENT` routes to `thread_create`/`thread_reply`; `INLINE_EDIT` routes to `proposal_create` (`NewProposalIn`).
Neither path can name a change, so there is no tool in this surface that can name one.

The plan's `anchor_tx_id` is dropped: the anchor is `(node_id, base_heads)`, because in-flight staleness is already
computed from heads and node text (`check_applied_change`), and a third anchor could disagree with both.

---

## 4. Stet → Hermes: one lane — `POST /v1/runs` on loopback

**D3 is ruled (2026-12-07): loopback `/v1/runs` is the primary and only MVP lane. ACP is deferred. Webhook is ruled
out.** Everything below is verified against the installed Hermes v0.23.5 (`~/.hermes/hermes-agent`), with file:line.

| lane | why it lost or won |
|---|---|
| **`/v1/runs` (ruled in)** | Stateless HTTP on `127.0.0.1:8642` (`api_server.py:171`); takes explicit `conversation_history` per turn, per-request `model` / `provider` / `instructions`, and `session_id`; concurrent runs are independent; `curl`-testable; absent server is a connection refusal, which degrades to "AI off" with one sentence |
| `hermes acp` (deferred) | Single-session editor buffers over stdio JSON-RPC. Multi-branch, multi-bot concurrency means babysitting a child process; nothing Stet needs is unreachable over HTTP. Revisit only if buffer-level IDE sync is ever wanted |
| `hermes webhook` (ruled out) | Inverts control flow: the desktop app would have to expose a listener, and streaming, approvals and cancellation would have to be rebuilt on top of it (`WEBHOOK_PORT` 8644, `config_defaults.py:3055`) |

The auth and the endpoint list are real, not assumed:

- `API_SERVER_KEY` is required even on loopback (`_require_auth` on the session and run routes);
- `GET /v1/capabilities` lists `runs`, `run_events`, `run_stop`, `sessions`, `session_fork`, `session_chat` by name
  (`_CAPABILITY_ENDPOINTS`, `api_server.py:60`) — Stet probes it once on launch and enables the lane only if `runs` and
  `run_events` are listed;
- `POST /v1/runs` returns a `run_id` immediately and the turn streams from `GET /v1/runs/{run_id}/events` (SSE,
  `api_server_runs.py:1256`), which carries tool progress and `subagent.start` / `subagent.complete` — the collapsed
  trace under a bot's reply is that event stream, not a second API.

### 4.1 No `previous_response_id`, on any turn

The chain looks like free state and is not. Measured in the source:

- the response store keeps `conversation_history` as **`[{role, content}]` text pairs** —
  `_resolve_conversation_history` is typed `list[dict[str, str]]` (`api_server_runs.py:494`). No tool calls, no tool
  results, no loaded skills. The "Hermes rebuilds everything server-side" economy does not exist;
- the store is an **LRU of 100** responses (`MAX_STORED_RESPONSES`, `api_server_response_store.py:17`);
- a miss is **silent**: an unknown id leaves history empty and the turn runs with no context and no error
  (`api_server_runs.py:516-521`).

So the chain buys nothing and fails quietly. **Every turn sends explicit `conversation_history`, assembled from Stet's
own rows.** It is deterministic, it cannot evict, and provider-side prompt caching keys on the token prefix either way,
so nothing is lost.

Two behaviours of that field are load-bearing, both from `api_server_runs.py:850-852`:

- **A supplied history is authoritative.** `session_history_delivery` is `False` whenever `conversation_history` is
  non-empty, so Hermes does not also fold its own SessionDB row into the turn and there is no double context, no drift
  between the two copies.
- **An EMPTY history is not the same request.** With `conversation_history: []` and a `session_id`, Hermes loads the
  session's stored transcript itself — so a Stet bug that sends nothing would still produce a plausible answer from the
  *wrong* history. For a non-root post Stet must never send an empty array; the branch's own rows are the context, and a
  post with no history is a root.

### 4.2 The call

```http
POST http://127.0.0.1:8642/v1/runs
Authorization: Bearer $API_SERVER_KEY
X-Hermes-Session-Key: stet:<doc_id>:<post_id>      # optional: isolates long-term memory per post
Content-Type: application/json
Idempotency-Key: <proposal_id>                     # one card per attempt; a replay is the same run
```

```json
{
  "session_id": "stet-<post_id>",
  "input": "<the trigger object below, rendered as one user message>",
  "instructions": "<persona + Author Taste Profile + the §3 output contract>",
  "conversation_history": [ { "role": "user", "content": "…" }, { "role": "assistant", "content": "…" } ],
  "model": "<optional>", "provider": "<optional>"
}
```

`session_id` is stable per post (`stet-<post_id>`); Hermes keeps the transcript under it, and a run with no
`session_id` simply gets one (`session_id = run_id`, `api_server_runs.py:841`), which is how a root post starts.

`conversation_history` is the branch's own story, built by walking `thread_messages` up the post's causal edges and
stopping at the root — the same rows the margin draws. It excludes the current turn (that is `input`). A merged reply
walks to its **first** parent and carries the other parents' text inside `input`: Hermes has one parent per session, and
the extra parents are content, not ancestry.

`X-Hermes-Session-Key` is a memory-scope key, not an auth token: one per post keeps a pruned experiment out of the
document's long-term memory (`_parse_session_key_header`, and the declared-conversation tests).

### 4.3 Trigger payload (versioned, unchanged in shape)

```json
{
  "type": "stet.active_mode.trigger", "version": 1,
  "stage": "gate" | "draft",
  "doc_id": "d_…", "node_id": "n_…",
  "profile": "summoned" | "drafting" | "revising",
  "recipe": "undo_fork" | "cut_check" | "voice_drift" | "loop_breaker" | "stall_bridge" | "whole_work_upgrade",
  "trigger": { "burst_ids": [7], "lineage_ids": ["l_…"], "t_ms": 0,
               "metrics": { "rewrite_count": 3, "stall_ms": 24000, "del_ins_ratio": 0.8, "high_friction": true } },
  "context": { "doc_text_with_markers": "…", "before_text": "…", "heads": ["…"],
               "taste_profile": { "…": "§2.4 payload" },
               "negative_space": [ { "classification": "abandoned_branch", "before_state": "…", "after_state": "…" } ] },
  "limits": { "max_cards": 1, "max_body_sentences": 2, "timeout_ms": 20000 },
  "reply_schema": "stet.active_mode.v1"
}
```

`stage: "gate"` is the two-stage cost gate: a cheap local model answers it, and only a `CARD` verdict wakes the
frontier lane with the same payload at `stage: "draft"`. The gate is deterministic on the Stet side (it runs a local
model, not a prompt trick); the frontier is never woken by a trigger that the gate refused.

### 4.4 The reply, and the failure modes

The reply is exactly `docs/ACTIVE_MODE.md` §5 — `{"action":"NO_OP","reason":"…"}` or
`{"action":"CARD","card":{…}}` — arriving as the terminal event of the run, not as a prompt convention. Stet
**re-validates** it (`core::recipes::validate_card`): the prompt is not the contract, the validator is. A reply that
does not parse, or a card that fails the six refusals, is a `failed` job with the reason recorded and nothing shown.

| failure | what Stet says |
|---|---|
| connection refused (no server) | "Hermes is not running." The lane is off; writing is unaffected |
| 401 / 403 | "Hermes rejected the key." Once, in the log; never retried in a loop |
| 429 + `Retry-After` | respected; the turn is re-queued, not hammered (`config_defaults.py:2187` bounds runs) |
| SSE stream ends with only `subagent.*` events | `failed`, reason "the run produced no verdict". No retry with a firmer prompt |

### 4.5 The plaintext boundary — and the guardrail it demands

Stet's vault is encrypted at rest and AI-off keeps everything inside SQLCipher. Cueing a turn crosses that boundary:
the paragraph text, the branch history and the bot's reply are written to Hermes's **plaintext** local store —
`~/.hermes/state.db` (sessions, transcripts) and `~/.hermes/response_store.db` — and then to whichever upstream
provider Hermes routes to. `docs/DECISIONS.md` must say that out loud rather than let the README's "nothing leaves
the device" imply more than it can.

The mechanical guardrail (spec'd here, **not built**): a per-document `vault_only` flag on `docs`, default **off**, that
disables every outbound lane for that document — no Active Mode trigger, no Summoned turn, no Whole-Work sweep — and
is refused in Rust, not merely hidden in the UI. It is the same shape as `docs.taste_scope`: an ALTER-able column the
store already tolerates, so it is `0007` when the lane exists, not a rebuild.

### 4.6 What Hermes must not be handed

No key, no mnemonic, no `taste_profile` write path, no settings mutation, no `am_changes`. The trigger payload is a
*projection*: text and evidence ids, never a route back into the vault. Stet holds the SQLCipher key; `stet-mcp` (WP3)
is a thin IPC client that never opens the database, and this lane never sees the file at all.

---

## 5. Both lanes, and why the plan's "remove the adapters" is wrong

Phase 3 shipped `net/` with four providers, keys keychain-only, AI off by default, and recorded fixtures. The two slots
are `background` (Layer 3 lineage, `workers/l3.rs`) and `agent` (the Main Writing Agent, `workers/propose.rs`).

Delegating the agent to Hermes adds a lane; it does not remove one. Three reasons to keep the in-process lane:

1. **Offline.** A private local vault that cannot propose anything without Hermes running is not local-first.
2. **Lineage.** `background` must stay cheap and local; routing L3 extraction through an agent session would cost the
   thing the taste profile is meant to save.
3. **Testability.** The `net/` seam is faked in 322 webview tests and 208 Rust tests today. The bridge adds a second,
   *deterministic* path (IPC fake) beside it, rather than replacing the one that is proven.

So D2 is a real question, not a formality: whichever way it goes, the answer goes in `docs/DECISIONS.md`, because the
guardrail tests will otherwise be updated by whoever is in a hurry.

---

## 6. D1 — ruled: the webview projects `node_text` (blocks WP3)

`grep automerge src-tauri/src` → nothing. Rust cannot read a paragraph's text: `am_changes` are opaque blobs,
`am_change_deps` are hashes, and `nodes` has no text column. The text lives only in the webview's Automerge document.

**Ruled 2026-12-07: the webview maintains the projection.** On the same write transaction as the change — the batch
`append_change` already commits — it also upserts the text of every paragraph the change touched into a
`node_text(node_id, doc_id, text, heads_json, tx_id)` row. `stet-mcp` and the daemon read that table like any other.

Why not the alternatives:

| option | why not |
|---|---|
| compile `automerge` into Rust and project there | a second CRDT implementation in the build, and the guardrail tests that scan for dependencies would have to learn a new one; two projections can disagree, and the one the author sees would be the wrong one to trust |
| no text over MCP (ids and heads only) | Active Mode must read the paragraph it is about. A tool that cannot show the text is a tool that cannot propose an edit |
| ask the author to paste | the same thing, with extra steps and a worse privacy story |

What the projection buys beyond WP3:

- `propose_margin_card`'s `before_text` is currently *trusted* from the caller. With `node_text` the daemon can check it.
- `ResolveProposalIn.observed_node_text` is an attestation from the webview for the same reason. It can become a check.
- `get_document_with_attribution` gets its paragraph text, and its attribution comes from the existing `ai` /
  `ai_modified` marks (`docs/binding-provenance.md`), which the webview already projects per paragraph.

Cost, stated: one migration (`0008`), one write per change (an upsert per touched paragraph, not per keystroke — the
batch already knows which paragraphs the change touched), and ~1 MB per 100k characters of prose. The `heads_json` on
the row is what makes a stale projection detectable instead of silently wrong: a read whose heads do not match the
document's `am_changes` frontier is refused, not served.

Two constraints the projection inherits, both load-bearing:

1. **Same transaction as the change.** `node_text` is upserted in the transaction that already commits the Automerge
   change, so no reader can ever see a `tx_id` whose text row is stale. A projection written by a second connection or a
   later job would make `before_text` and staleness checks race the document — a false stale card, or worse, a card that
   looks fresh against text that no longer exists. The row carries the heads it was written at for exactly this reason.
2. **`vault_only` is checked at every MCP door, not only in the runner.** A vault-only document is refused by
   `proposal_request`, `proposal_recompute` and the Layer 3 worker today. The four read tools are a *new* way for prose to
   leave the vault — into `~/.hermes/state.db` — so `get_document_with_attribution`, `replay_node_lineage`,
   `get_recent_friction_events` and `get_taste_profile` must refuse it too, and `propose_margin_card` must refuse to write
   a card into one. The check belongs in the IPC handler in the daemon (one place, before any row is read), not in each
   tool's SQL.

**Built (2026-12-07, `0008_node_text`).** `ChangeMeta` carries `heads` and `texts`; `vault.append_change` upserts them in
the change's own transaction; `store::text` reads them back (`text_of`, `texts_of`) and answers [`is_current`] by
recomputing the document's frontier from `am_changes`/`am_change_deps` — no CRDT in the crate, so a reader can tell a
current projection from a stale one without parsing a change. Residue, stated: a paragraph deleted before this build has
no row, and an old vault's first projection covers only the paragraphs the author edits afterwards (there is no backfill;
`is_current` returns false until the next change lands).

---

## 7. Packaging

**Built (2026-12-07).** `stet-mcp` is a second binary (`cargo build --bin stet-mcp`) that needs no window, so it builds in
the default profile. It is MCP over stdio (JSON-RPC 2.0, `initialize` / `tools/list` / `tools/call`, notifications
unanswered) and forwards each call verbatim to the app's socket. It holds no state, opens no database, and makes no
decision: a refusal from the daemon becomes MCP content with `isError: true`, so the model reads it rather than
mistaking it for a dead server, and a dead server is `-32000` with "Stet is not answering".

Discovery, development build (no bundle yet):

```bash
cargo build --bin stet-mcp
hermes mcp add stet --command "$(pwd)/target/debug/stet-mcp"
hermes mcp test stet        # needs the app running: it binds the socket at launch
```

`STET_DATA_DIR` overrides the app-data directory the socket and token are read from (the default is
`~/Library/Application Support/com.stet.app`). **Not verified here:** the live handshake, because it needs the app running
and this machine has no display for it. The binary's stdio loop, the tool schemas, the refusal mapping and the socket
client are covered by nine tests, and the daemon side by ten more.

- `stet-mcp` ships as a binary inside the app bundle once the app is packaged; the line above is the whole discovery.
- Hermes-side recipes live in the Hermes profile, not in this repo (`~/.hermes/skills/stet/`), because they are prompts
  that will churn faster than the app. The repo pins only what the app validates: §3 and §4.
- The taste provider plugin reads §2.4 read-only at first (D4), and must degrade to "no profile" silently when Stet is
  not running — a writing app that breaks the user's other channels when it is closed is worse than no integration.

## 8. Non-goals

Nostr relay sync, NIP-23 publishing, multi-user, and any tool that writes `l3_lineage`/`taste_profile` on the author's
behalf. `whole_work_upgrade` is a *manual* sweep: it may produce at most `whole_work_cap` cards and must be cancellable
mid-sweep with produced cards left in place.
