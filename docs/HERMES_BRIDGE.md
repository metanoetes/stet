# HERMES_BRIDGE — the MCP tool surface and the ACP trigger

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
   └────────────── ACP (child process) ──────────────────┴──>  hermes acp   (agent runs)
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

`COMMENT` routes to `thread_create`/`thread_reply`; `INLINE_EDIT` routes to `proposal_create` (`NewProposalIn`).
Neither path can name a change, so there is no tool in this surface that can name one.

The plan's `anchor_tx_id` is dropped: the anchor is `(node_id, base_heads)`, because in-flight staleness is already
computed from heads and node text (`check_applied_change`), and a third anchor could disagree with both.

---

## 4. Stet → Hermes: the trigger

Two routes exist on this machine, verified:

| route | invocation | shape |
|---|---|---|
| **ACP** (preferred) | `hermes acp` — ACP server for editors, v0.23.5 | stateful session, streams; the editor is the client |
| webhook | `hermes webhook subscribe …`, HMAC POST to `127.0.0.1:8644` | stateless one-shot, testable with `curl` |

ACP is the editor-native fit and is what a Tauri app can speak. Webhook is the fallback while ACP session plumbing is
young — and it is the only route that is trivial to test in CI. Record the choice as D3.

### 4.1 Trigger payload (proposed, versioned)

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

`stage: "gate"` is the two-stage cost gate: a cheap local model answers it, and only a `CARD` verdict wakes the frontier
lane with the same payload at `stage: "draft"`. The gate is deterministic on the Stet side (it runs a local model, not a
prompt trick); the frontier is never woken by a trigger that the gate refused.

### 4.2 Reply

Exactly `docs/active-mode.md` §5 — `{"action":"NO_OP","reason":"…"}` or
`{"action":"CARD","card":{"kind","target_node_id","body","diff","rationale","evidence"}}`. Stet **re-validates** it: the
prompt is not the contract, the validator is. A reply that does not parse, or a card that fails §3's refusals, is a
`failed` job with the reason recorded, and the author sees nothing.

### 4.3 What Hermes must not be handed

No key, no mnemonic, no `taste_profile` write path, no settings mutation, no `am_changes`. The trigger payload is a
*projection*; the model gets text and evidence ids, never a route back into the vault.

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

## 6. D1 — where paragraph text comes from (blocks WP3)

`grep automerge src-tauri/src` → nothing. The vault stores `am_changes` (opaque blobs), `am_change_deps`,
`am_snapshots`, and `nodes` — and `nodes` has **no text column**. The text lives in the webview's Automerge document.
Options:

| option | shape | cost | honestly |
|---|---|---|---|
| **A. webview-projected read model** | the webview maintains a `node_text` table (or a JSON projection per head) inside the same write transaction as the change | one migration, one write per change, +~1 MB per 100k chars | **recommended.** Keeps the CRDT where it is, gives the daemon text for MCP *and* for staleness checks that today need `observed_node_text` passed in from the webview |
| B. daemon-side Automerge | compile `automerge` into Rust, load `am_changes`, project text | a second CRDT implementation in the build; the guardrail tests must learn a new dependency; risk of a projection that disagrees with the webview's | acceptable only if a headless daemon is needed for sync later |
| C. no text through MCP | the tool returns node ids and heads only; Hermes asks the author to paste | zero new storage | defeats the purpose: Active Mode must read the paragraph it is about |

Option A also retires a wart already in the tree: `propose_margin_card`'s `before_text` is currently trusted from the
caller, and `ResolveProposalIn.observed_node_text` is passed in by the webview. With A, the daemon can *check* both
instead of believing them.

---

## 7. Packaging

- `stet-mcp` ships as a binary inside the app bundle; discovery is one line (`hermes mcp add stet --command …`).
- Hermes-side recipes live in the Hermes profile, not in this repo (`~/.hermes/skills/stet/`), because they are prompts
  that will churn faster than the app. The repo pins only what the app validates: §3 and §4.
- The taste provider plugin reads §2.4 read-only at first (D4), and must degrade to "no profile" silently when Stet is
  not running — a writing app that breaks the user's other channels when it is closed is worse than no integration.

## 8. Non-goals

Nostr relay sync, NIP-23 publishing, multi-user, and any tool that writes `l3_lineage`/`taste_profile` on the author's
behalf. `whole_work_upgrade` is a *manual* sweep: it may produce at most `whole_work_cap` cards and must be cancellable
mid-sweep with produced cards left in place.
