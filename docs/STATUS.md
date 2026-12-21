# STATUS — DSH-first disk handoff

**Revised 2026-12-20. Read this before any other doc for what is actually on disk.**
Working branch: `main`. **WP0 and WP1 are complete; WP2 has not started.**

The active plan is the DSH-first core rebuild: `@stet/pulse` → `stet-vault` → `dsh-plugin-stet`.
Hermes and `stet-mcp` are deferred and have no active workspace package. The old implementation under
`src/` and `src-tauri/` is migration material, not an implementation of the new contracts.

## 1. WP1 result (current)

`@stet/pulse` is implemented under `packages/pulse/` and its Vitest gate is green. The WP0 scaffold
READMEs are replaced by working code and tests.

### Files added

- `packages/pulse/src/types.ts` — exact L0 envelope, payloads, selection anchors, batch and sink types.
- `packages/pulse/src/pulse.ts` — `PulseSession` / `attachPulse`: event-timestamp µs clock plus explicit
  performance fallback; dwell, positive flight and deferred rollover flight; repeat and Shift handling;
  composition and focus breaks; beforeinput, selection, paste/cut privacy, explicit undo/redo; ring
  threshold, interval, blur, manual and detach flush; explicit contiguous drop ranges under backpressure.
- `packages/pulse/src/automerge/{doc,init,cmBinding,testkit}.ts` — StetDoc schema, slim-WASM `ensureReady`,
  vendored CM6 ↔ Automerge 3.5.0 sync, and test material.
- `packages/pulse/src/anchors/{split,resolve,classify,plan,lastCut,lineage,write,paraField,session,index}.ts`
  — ported pure paragraph/ATX-heading anchor planner, in-change anchor writer and CM state field.
- `packages/pulse/src/codemirror.ts` — CM6 boundary: `createStetEditor`, `attachStetEditor`,
  `stetExtensions`, `anchorPointAt`, `selectionRangeFor`, `ensureReady`, `initDoc`, `loadDoc` and exports.
- `packages/pulse/src/codemirror-pulse.ts` — L0 adapter on CM6 contentDOM plus transaction-annotation
  undo/redo (one record per action; history-kind beforeinput is ignored there).
- `packages/pulse/src/stet-codemirror-pulse.ts` — combined `attachPulseToStetEditor`; reads live anchors
  through `editor.selectionAnchors()` at capture time.
- `packages/pulse/src/index.ts` — package exports; `packages/pulse/package.json` — exports and test script.
- `packages/pulse/tests/*.test.ts` — 8 files / 84 tests covering the WP1 gate.

Root config now includes `packages/pulse` in `tsconfig.json` and its tests in `vite.config.ts`.

### Test gate (measured)

| command | result |
|---|---|
| `pnpm test` | exit 0 — **42 files, 485 tests passed** (401 preserved legacy tests + 84 new WP1 tests) |
| `pnpm exec tsc --noEmit` | exit 0 |
| `cargo test --workspace` | exit 0 — scaffold compiles, 0 new tests |
| `cargo test --manifest-path src-tauri/Cargo.toml` | exit 0 — preserved legacy suite still passes |

WP1 new-test breakdown: sensor `pulse.test.ts` 17, CM6 pulse adapter 3, Stet editor+pulse integration 1,
and 62 anchor/Automerge tests across `anchor-plan`, `automerge-doc`, `automerge-init`,
`automerge-binding`, and `codemirror`. The suite uses synthetic DOM-event timestamps for timing and
real Automerge slim WASM for anchor and merge persistence.

### Contract notes / known limits

- **`Anchor.id` addition:** anchor records now carry an explicit `id: A.ImmutableString` in addition to
  the `anchors` map key. This satisfies the new SPEC requirement that a stored `node_id` itself is an
  LWW ImmutableString through merge. `parent`, `end.into`, `born`, `end.kind`, `at`, `schema`, and
  `doc_id` remain ImmutableString values. No other shape departed from the approved plan.
- **Selection nulls:** selection endpoints in a blank-line gap have no live anchor and return `null`
  instead of a fabricated node id. The CM editor's paragraph field settles synchronously; the sensor
  re-reads the range on every capture (never caches it).
- **History policy:** explicit undo/redo is recorded from CM6 transaction annotations in the CM adapter.
  Generic DOM `historyUndo`/`historyRedo` beforeinput maps to history for non-CM surfaces; the CM adapter
  disables that fallback so one human action is one record. Cause is `command` for CM transactions.
- **Rollover timing:** a rollover keydown initially has `flight_us: null, rollover: true`; if the
  previous key's keyup arrives before that batch is accepted, the flight is resolved (negative) in the
  buffered record. Accepted records are never rewritten.
- **Scope:** the sensor supports all four adapter labels and attaches to any opted-in EventTarget. Only
  CodeMirror 6 has a dedicated transaction/history adapter in WP1; textarea/DSH-slot/tauri-webview
  surfaces can use generic `attachPulse` plus their own live anchor range provider. No OS-wide hook,
  network, storage, or OS keychain is used by `@stet/pulse`.
- `createStetEditor` does not install CodeMirror history; pass `extensions: history()` so explicit undo is
  an observable user event. The browser `?url` WASM branch is retained but only Node was exercised.
- The preserved legacy suite (401 tests) is not evidence for WP2–WP4; its old schema and recipe order
  remain migration material. WP2 is still locked by the new contract.

## 2. What is actually on disk and what is not

| area | status |
|---|---|
| WP0 docs | complete: `SPEC.md`, `docs/PULSE_SCHEMA.md`, `docs/CORE_SCHEMA.md`, `docs/ACTIVE_MODE.md`, this file |
| `packages/pulse` | **WP1 complete** — L0 sensor, CM6/Automerge boundary, 84 tests |
| `crates/stet-vault` | still empty WP2 destination; compiles with no dependencies and no tests |
| `packages/dsh-plugin-stet` | manifest only; WP3 implements the GUI head |
| legacy `src/` + `src-tauri/` | preserved old phase implementation; migration source only, not WP1–WP4 acceptance |
| Hermes / `stet-mcp` | **deferred, not active**; old code in `src-tauri/src/{bridge,mcp}.rs` is legacy and excluded from the new workspace |
| `apps/desktop` | deferred placeholder only |

The old `integrations/dsh` directory is the prior trace-only DSH integration; it is not the new
`packages/dsh-plugin-stet` and is not part of the active core-first path.

## 3. Next step — WP2, not started

WP1's Vitest gate is green and committed. **Do not start WP3 until WP2's headless `cargo test` gate is
green and committed.** WP2 is the Rust `stet-vault` implementation from `docs/CORE_SCHEMA.md` and
`docs/PULSE_SCHEMA.md`:

1. SQLCipher at rest, WAL, `synchronous=FULL`, a single async writer queue, and a real `DurableAck`.
2. `store` for posts/post_edges (cycle triggers, authorship boundaries, `vault_only` closure) and
   per-post Automerge change/snapshot persistence plus pulse-batch ingestion.
3. `burst` deterministic DiffSnapshot worker: all closing triggers, strict thresholds, nearest-rank
   percentiles, cross-burst pair exclusion, zero-input nulls, rebuild equality, and no LLM/network
   dependency on that path.
4. Headless `cargo test` for encrypted reload, tree/edge queries, privacy and every burst trigger, then
   update this file with exact commands/results and commit the green WP2 gate.

Canonical WP details live in `SPEC.md` §7. The delegation fallback chain and disk-handoff rules remain
in force; a future worker must leave commands/results here, not only in its message.
