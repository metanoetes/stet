# STATUS — DSH-first disk handoff

**Revised 2026-12-20. Read this before any other doc for what is actually on disk.**
Working branch: `main`. **WP0, WP1, and WP2 are complete; WP3 has not started.**

The active plan is the DSH-first core rebuild: `@stet/pulse` → `stet-vault` → `dsh-plugin-stet`.
Hermes and `stet-mcp` are deferred and have no active workspace package. The old implementation under
`src/` and `src-tauri/` is migration material, not an implementation of the new contracts.

## 1. WP2 result (current)

`crates/stet-vault` now implements the encrypted store and deterministic Layer 2 analyzer. The WP2
headless `cargo test` gate is green.

### Files added

- `crates/stet-vault/src/store/{mod,error,key,model,schema,queries,validate,vault,writer}.rs` — the
  SQLCipher store: injected `Key`, locked `docs/CORE_SCHEMA.md` STRICT schema and triggers, one writer
  thread, `DurableAck`, actors, causal posts/reparenting, associative edges, recursive `vault_only`,
  Automerge changes/snapshots/node projections, validated pulse-batch ingestion and immutable bursts.
- `crates/stet-vault/src/burst/{mod,types,analyzer}.rs` — pure deterministic L2 analyzer with thresholds,
  ordered `BurstEvent` input, incremental `BurstAnalyzer`, full `analyze`, exact `stet.burst.v1`
  DiffSnapshot shape, summary statistics and friction rules.
- `crates/stet-vault/tests/store_floor.rs` — 15 encrypted-store tests.
- `crates/stet-vault/tests/burst_analyzer.rs` — 26 analyzer tests.
- `crates/stet-vault/tests/wp2_gate.rs` — analyzer draft → `Vault::insert_burst` → reload integration.
- `crates/stet-vault/Cargo.toml` — pinned `rusqlite` with `bundled-sqlcipher-vendored-openssl`,
  `serde`, `serde_json`, `thiserror`, `sha2`, `hex`, `tokio` sync and dev `tempfile`.

### Test gate (measured)

| command | result |
|---|---|
| `cargo test -p stet-vault` | exit 0 — **26 burst + 15 store + 1 integration + 2 doctests**; 0 failures |
| `cargo test --workspace` | exit 0 — same stet-vault gate (only workspace member) |
| `cargo check -p stet-vault` | exit 0 |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo clippy -p stet-vault --all-targets -- -D warnings` | exit 0 |
| `pnpm test` | exit 0 — 42 files, 485 tests (unchanged legacy 401 + WP1 84) |
| `pnpm exec tsc --noEmit` | exit 0 |
| `cargo test --manifest-path src-tauri/Cargo.toml` | exit 0 — preserved legacy suite |

### What the WP2 gate proves

- SQLCipher fails to open with no/wrong key; reopen after close reloads rows and bytes identically.
- `journal_mode=WAL`, `synchronous=FULL`, `foreign_keys=ON`, schema `user_version`, and required
  tables/indexes/triggers are checked. In-memory vaults honestly report `journal_mode=memory`.
- The writer is a single FIFO thread; the `DurableAck` only exists after the SQL transaction commits.
  A test holds a conflicting write transaction to prove no ack or visible row arrives early.
- Self-parent and three-node cycles abort on insert and reparent; associative edge cycles are accepted;
  reparenting leaves edges intact; invalid visibility/status values are rejected by the schema.
- Bot-created edges can only be `proposed`; bots cannot change edge status, reparent, or author body
  changes. Humans can canonize/prune proposed bot edges. Actor kind is looked up by pubkey.
- A `vault_only` ancestor gates every descendant through the recursive CTE; reads fail with `VaultOnly`.
- `append_change` assigns AUTOINCREMENT `tx_id` inside the committed transaction, detects a stale
  `base_tx_id`, rejects duplicate hashes, and keeps `post_changes` append-only at the SQL layer.
- Pulse ingestion validates schema, `doc_id`/post, batch sequence continuity, event sequence ordering
  and payload enum shapes. Burst rows are immutable; the store validates redundant columns against
  the snapshot JSON, injects the store-assigned `burst_id`, and serializes that committed snapshot.
- The analyzer covers every closing trigger and precedence order, strict thresholds, cross-burst
  pair exclusion, nearest-rank percentiles, zero-input nulls, rewrite/oscillation windows, rhythm
  and stall friction, incremental-vs-rebuild equality, and no model/network/clock/random references in
  the deterministic path. The integration test persists an actual draft and reloads it from disk.

### Contract notes / known limits

- **Threshold range:** `BurstThresholds::validate()` enforces the `pause_us` 3–5 s range at the settings
  boundary; the pure analyzer accepts any thresholds it is given so stored historical thresholds can
  be replayed. The store validates snapshot columns but does not re-check the `pause_us` range.
- **Draft fields:** `DiffSnapshot.node_id`, `tx_first`, and `tx_last` are optional because L0 anchors
  can be null and pulse events carry no transaction. The host must attach a non-null node and
  enclosing post-change tx ids to each event before persisting; unanchored/tx-less drafts stay drafts.
- **Single writer scope:** the guarantee is per opened `Vault`. Opening the same SQLCipher file through
  two `Vault`s (or raw SQLite) bypasses the queue; the future host must own exactly one writer.
- **Authentication scope:** store authorization uses the supplied pubkey's stored `actors.kind`.
  Cryptographic identity/signature verification and the OS-keychain-backed key lifecycle are host
  responsibilities (WP3+); this crate never calls a keychain. Key bytes are best-effort wiped on drop;
  transient `PRAGMA`/SQLCipher copies are not explicitly zeroized.
- `bursts` rows are immutable through the added `bursts_no_update/delete` triggers. `snapshot_json`
  is re-serialized when the store injects `burst_id`; field values are preserved, formatting/key order
  may differ from the analyzer's draft string.
- `createStetEditor` from WP1 remains separate; the DSH UI head that wires live sensors to this store is
  WP3 and is still locked.

## 2. WP1 result (historical)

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
| `cargo test --workspace` | exit 0 at the WP1 gate — scaffold compiled, 0 new tests (WP2 tests are in §1) |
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
  remain migration material. At the WP1 gate WP2 was the next locked package; it is now complete — see §1.

## 3. What is actually on disk and what is not

| area | status |
|---|---|
| WP0 docs | complete: `SPEC.md`, `docs/PULSE_SCHEMA.md`, `docs/CORE_SCHEMA.md`, `docs/ACTIVE_MODE.md`, this file |
| `packages/pulse` | **WP1 complete** — L0 sensor, CM6/Automerge boundary, 84 tests |
| `crates/stet-vault` | **WP2 complete** — SQLCipher store + deterministic burst analyzer + 42 test functions + 2 doctests |
| `packages/dsh-plugin-stet` | manifest only; WP3 implements the GUI head |
| legacy `src/` + `src-tauri/` | preserved old phase implementation; migration source only, not WP1–WP4 acceptance |
| Hermes / `stet-mcp` | **deferred, not active**; old code in `src-tauri/src/{bridge,mcp}.rs` is legacy and excluded from the new workspace |
| `apps/desktop` | deferred placeholder only |

The old `integrations/dsh` directory is the prior trace-only DSH integration; it is not the new
`packages/dsh-plugin-stet` and is not part of the active core-first path.

## 4. Next step — WP3, not started

WP2's headless `cargo test` gate is green and committed. **WP3 is the `@stet/dsh-plugin-stet` GUI head**:

1. Build the DSH host port that owns one `Vault`/writer and passes typed operations to the client.
2. Mount the live CM6 + Automerge + `@stet/pulse` stack only for the active composer; settled posts are
   lightweight Markdown.
3. Implement thread rendering, Reply/Prune/Cue Turn, the active-mode and Reader Mode boundaries, and
   live pulse → vault / burst persistence.
4. Gate: plugin loads in DSH, live bursts persist, nested threads and pruned stubs render, Cue Turn
   creates a child post. Record commands/results here and commit; WP4 stays locked until then.

Canonical WP details live in `SPEC.md` §7. The delegation fallback chain and disk-handoff rules remain
in force; a future worker must leave commands/results here, not only in its message.
