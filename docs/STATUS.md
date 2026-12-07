# STATUS — the disk-first handoff

**Revised 2026-12-07. Read this before any other doc; it is the only file in `docs/` that claims to describe what is
actually on disk right now.**

HEAD: the slice-B test commit. Working tree **clean**.

## 1. Test state (measured on this tree, not asserted)

```
npm test                                                  32 files, 365 tests — PASS   (6.2 s)
cargo test --manifest-path src-tauri/Cargo.toml           241 lib + 1 relaunch + 1 doctest — PASS
npm exec tsc -- --noEmit                                  exit 0
```

Run both before believing anything else in this file. The crate-wide guardrail
`workers::l2::l2_has_zero_network_or_llm_dependency_surface` scans every `.rs` file for network reach, so a green
`cargo test` is also a statement about the architecture, not only about behaviour.

## 2. Where the phases actually stand

| Phase | Commit(s) | State |
|---|---|---|
| 1 — vault + instrumented editor | `e045f38`…`51ad09a` | shipped |
| 2 — Layer 2 bursts + scrubber | `e90f424` | shipped |
| 3A — model access + Settings (AI off by default) | `bb0fc8b`, `8307cef`, `ff24cbf` | shipped |
| 3B — L3 extraction + Taste Profile | `4f927c4`, `c079ec9` | shipped |
| 3C — Ghost View + L3 timeline | `ff843ea` | shipped |
| 4A — the margin: threads, cards, Accept/Modify/Dismiss, staleness | `35f776b` | committed |
| 4A′ — threads are a **two-level DAG** (`docs/thread-dag.md`) | `43c694c` | **committed.** `0006` + `thread_edges`; replies, merges, associative links; no command writes a link yet |
| 4B — Active Mode: recipes, runner, guardrails, mode UI | `1fc673d`, `9c8d9a7` + this commit | **pure half verified** (24 tests, 5 mutation checks). Runner, mode toggle and Whole-Work still absent — see §3 |
| WP3 — `stet-mcp` + ACP bridge | — | not started (blocked by D1) |
| WP5 — Hermes skill pack + taste plugin | — | not started (blocked by D2, D4) |

## 3. Slice 4B is parked mid-build — review it, do not trust it

Two commits are on disk and green *for the tests that exist*:

- `1fc673d` — `migrations/0005_agent.sql` only: `proposals.kind` (`edit` | `comment`; Rust refuses Accept/Modify on a
  comment), `trigger_json` (names the friction that fired a card; **cooldowns are derived from these rows, never
  stored**), `rationale`, `evidence_json`, plus an append-only `agent_turns` table (one row per model turn; the
  `UNIQUE (doc_id, node_id, recipe, trigger_key)` is the dedup that stops a `NO_OP` being re-bought every tick).
  It also replaced the two hardcoded `latest_version() == 4` pins with the stronger invariant **schema version ==
  number of shipped `.sql` files** (`store/proposals_tests.rs:430`), alongside explicit `== 5` pins. That invariant
  is now load-bearing: adding a migration means adding a test file or the count breaks.
- `9c8d9a7` — `src-tauri/src/core/recipes.rs`, 1,119 lines: `allowed_recipes()` as a table lookup (profiles gate
  recipes *by name*, so Drafting physically cannot reach `undo_fork`/`cut_check`/`voice_drift`), one predicate per
  recipe with the `NO_OP` column as an early return, `evaluate()` with the documented precedence and
  one-fire-per-paragraph, `hold()` deriving cooldowns from rows, `build_prompt()` that keeps muted traits out of the
  agent context, `validate_card()` with the six rejections.

**It now has tests** (`core/recipes_tests.rs`, 24 of them, written from the spec — see `docs/PHASE4-NOTES.md`
§ *Slice B, first half*). The module itself needed no change; four fixture assumptions did. The gate, the precedence,
every recipe's NO_OP column, the 13 validator refusals, the cooldowns and the prompt are all exercised, and five
mutations of the module are each caught. What remains is the runner, not the logic.

**What does not exist at all:** the runner that ticks the recipes, the cooldown/budget/dismissal wiring, the
Summoned/Drafting/Revising toggle, `Whole-Work Review`, and any TS counterpart. `docs/PHASE4-NOTES.md`
§ *What 4B must know* is the interface brief (`proposal_create` enqueue path, `base_heads` + `before_text` taken in one
turn, the pure TS reducer recommendation for mode state).

## 4. Slice A invariants (already enforced — do not rebuild)

- A proposal is a **row**, never a change: `workers/propose.rs` holds no Automerge actor, and `core/proposals.rs`
  refuses an Accept whose named change is not human-authored (`ChangeNotHuman`) or was not built on the proposal's
  `base_heads`.
- Staleness is **computed, never stored**: heads differ, or the anchored paragraph's text is no longer `before_text`.
- Modify keeps two diffs (before→proposed, proposed→final), the second being the highest-weight taste signal.
- Dismiss names no change and closes the Layer 2 burst with `ai_resolution`.
- `applyProposal` is the only path from a card to text; `assertNoAgentAuthors` is asserted after every Accept/Modify.

## 5. Where the pasted WP0–WP6 delegation plan stands

The plan was written against `8f21726`, the pre-Automerge snapshot. **Do not re-execute it as written.**

| WP | Plan says | Reality |
|---|---|---|
| WP0 | write `ACTIVE_MODE.md`, `HERMES_BRIDGE.md`, update `SPEC.md` | **done** (`7c06c06`, `f33d017`). File is `docs/active-mode.md`, lowercase |
| WP1 | build Phase 1 core vault + editor | **shipped** |
| WP2 | build Layer 2 chunker + scrubber | **shipped** |
| WP4 | build Layer 3 worker + Ghost View | **shipped** |
| WP6 | margin UI + guardrails + E2E | margin UI **shipped** (`35f776b`); guardrails **half** (§3); E2E suite is the only untested claim |
| WP3 | MCP server + ACP bridge | **not started** — no `mcp`/`acp` code in the tree |
| WP5 | Hermes skill pack + taste plugin | **not started** |

Three premise corrections, all material:

1. **Do not delete the provider adapters.** The plan says to remove the BYOK OpenAI/Anthropic/Gemini settings path.
   Phase 3 ruled the opposite way and shipped it: AI **off** by default, keys keychain-only, four transports with
   recorded fixtures (`contract/fixtures/models/`), configs in `0003_model_configs.sql`. The two slots are
   `background` (Layer 3 lineage) and `agent` (Main Writing Agent). A Hermes lane is a *third* lane —
   `docs/HERMES_BRIDGE.md` §5.
2. **Recipe precedence is `undo_fork > cut_check > voice_drift > loop_breaker > stall_bridge`** (`docs/active-mode.md`
   §4, committed and decided). The plan's `… > loop_breaker > voice_drift > …` is not in force.
3. **The plan's "typeScript version passes the spike" pin is already resolved** — Vite 8 is in, TS is pinned to
   whatever passes `npm exec tsc --noEmit` (currently clean).

## 6. Open decisions (each blocks a work package)

| # | Decision | Blocks | Where the argument is |
|---|---|---|---|
| D1 | Where does `get_document_with_attribution` get paragraph text? Nothing in Rust has Automerge; `am_changes` are opaque, `nodes` has no text column | WP3 | `docs/HERMES_BRIDGE.md` §6 — option **A** (webview-maintained `node_text` projection written in the same transaction as the change) is recommended; it also lets the daemon *check* `before_text` instead of trusting the caller. `0006` + one write per change |
| D2 | Keep the in-process agent lane (`workers/propose.rs` → `net::complete`) and add a Hermes lane, or retire it once the Hermes lane works? | WP3, WP5 | `docs/HERMES_BRIDGE.md` §5 |
| D3 | **RULED 2026-12-07: loopback `POST /v1/runs` (:8642) is the only MVP lane**; ACP deferred, webhook ruled out; `previous_response_id` never used | — | `docs/HERMES_BRIDGE.md` §4, `docs/DECISIONS.md` |
| D4 | Does the taste plugin read only, or may it write observations back into `taste_profile`? | WP5 | `docs/HERMES_BRIDGE.md` §7 |

D3 is ruled. D1, D2 and D4 are not.

## 7. Next line of work (in order)

0. **The thread DAG is done** (`43c694c`, spec `docs/thread-dag.md`): `thread_edges` is append-only, depth is capped
   at two levels by a trigger, merges take two or more distinct parents, and the margin draws one indent with a merge
   pill. What it does *not* have is a command for the associative kinds — stated in the spec, not an oversight.

1. **Slice 4B, tests first.** Write `core/recipes_tests.rs` against §7 of `docs/active-mode.md` and restore
   `include!`; expect the preserved module to lose arguments — it has never been executed. Then the runner, then the
   mode toggle.
2. **Rule D1–D3** in `docs/DECISIONS.md` (one paragraph each). WP3 cannot start without D1, and D1 is a migration.
3. **WP3:** `stet-mcp` as a thin IPC client to the running daemon, never a second opener of the encrypted DB.
4. **E2E:** the plan's WP6 walkthrough (trigger → gatekeeper → Hermes call → card → staleness drop → accept + dismiss)
   has never been run end to end. Nothing in the repo claims otherwise, and nothing should until it has.
