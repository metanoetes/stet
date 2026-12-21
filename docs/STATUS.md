# STATUS — DSH-first disk handoff

**Revised 2026-12-20. Read this before any other doc for what is actually on disk.**
Working branch: `main`. Working tree: clean after the WP0 commit. **WP0 is complete; WP1 is not
started.**

The active plan is the DSH-first core rebuild: `@stet/pulse` → `stet-vault` → `dsh-plugin-stet`.
Hermes and `stet-mcp` are deferred and have no active workspace package. The old implementation under
`src/` and `src-tauri/` is migration material, not an implementation of the new contracts.

## 1. WP0 result

Files created/modified in WP0:

- Rewritten: `SPEC.md`, `README.md`, `docs/STATUS.md`.
- Added: `docs/PULSE_SCHEMA.md` (L0 envelope, timing, ring-buffer, L2 DiffSnapshot and metric formulas).
- Added: `docs/CORE_SCHEMA.md` (locked SQL schema for posts/post_edges, tree triggers, Automerge changes,
  pulse/burst rows).
- Renamed and rewritten: `docs/active-mode.md` → `docs/ACTIVE_MODE.md` (exact new recipe order, profiles,
  four guardrails).
- Added Cargo + pnpm workspace structure:
  - `Cargo.toml`, `Cargo.lock`
  - `crates/stet-vault/{Cargo.toml,src/lib.rs,src/store/mod.rs,src/burst/mod.rs,src/lineage/mod.rs}`
  - `pnpm-workspace.yaml`, `pnpm-lock.yaml`
  - `packages/pulse/{package.json,README.md}` (`@stet/pulse`, scaffold only)
  - `packages/dsh-plugin-stet/{package.json,README.md}` (`@stet/dsh-plugin-stet`, scaffold only)
  - `apps/desktop/README.md` (deferred placeholder)
- Updated: root `package.json` (`packageManager: pnpm@10.30.3`, workspace-test/cargo scripts),
  `.gitignore` (root `target/`), legacy `src-tauri/` explicitly excluded from the new Cargo workspace.
- Converted lockfile: `pnpm import` produced `pnpm-lock.yaml`; the old `package-lock.json` was removed.
- Retired from the active plan: `docs/HERMES_BRIDGE.md` → `docs/DEFERRED_HERMES_BRIDGE.md` with a
  visible deferred banner. `docs/DECISIONS.md`, `docs/margin-and-modes.md`, and `docs/thread-dag.md`
  now point at the superseding core-first contracts. No `packages/hermes` or `crates/stet-mcp` was
  scaffolded.

The new crate and packages are deliberately empty scaffold: `stet-vault` exposes only the `store`,
`burst`, and `lineage` module placeholders; the pnpm packages have manifests and READMEs only.
No WP1 code or tests have been written.

**Branch reconciliation:** `main` was at `8f21726`; I fast-forwarded it to the existing
`phase1-automerge` tip `fa3f40b` before WP0 so the prior 40 commits were not lost. That was a
non-destructive ancestor fast-forward, not a WP0 content change. The `phase1-automerge` and
`ui/polish` branches were left untouched.

## 2. Tests measured on this tree

| Command | Result |
|---|---|
| `pnpm test` | exit 0 — 34 files, **401 tests passed** |
| `pnpm exec tsc --noEmit` | exit 0 |
| `cargo test --manifest-path src-tauri/Cargo.toml` | exit 0 — **315 lib + 1 relaunch + 1 doctest passed**; 5 pre-existing compiler warnings, no failures |
| `cargo test --workspace` | exit 0 — new scaffold compiles, 0 new tests |
| `pnpm install --lockfile-only --frozen-lockfile --ignore-scripts --offline` | exit 0 |
| `pnpm -r list --depth -1` | root `stet@0.1.0`, `@stet/pulse@0.1.0`, `@stet/dsh-plugin-stet@0.1.0` |

These green tests belong to the **pre-core-first implementation**. In particular its recipe test
still asserts the retired order `undo_fork > cut_check > voice_drift > loop_breaker > stall_bridge`
and its schema is still document/thread based. The code and tests have not been migrated in WP0 and
must not be cited as evidence that WP1–WP4 satisfy the new docs. The new skeleton's 0 tests are exactly
that: a compile check, not a feature gate.

## 3. What is actually on disk and what is not

| area | status |
|---|---|
| WP0 docs | complete: `SPEC.md`, `docs/PULSE_SCHEMA.md`, `docs/ACTIVE_MODE.md`, this file |
| `crates/stet-vault` | empty WP2 destination; compiles with no dependencies and no tests |
| `packages/pulse` | manifest only; WP1 implements the sensor and CM6 adapter |
| `packages/dsh-plugin-stet` | manifest only; WP3 implements the GUI head |
| legacy `src/` + `src-tauri/` | preserved old phase implementation; 401 TS + 315 Rust tests pass; migration source only |
| Hermes / `stet-mcp` | **deferred, not active**; old code in `src-tauri/src/{bridge,mcp}.rs` is legacy and excluded from the new workspace |
| `apps/desktop` | deferred placeholder only |

The old `integrations/dsh` directory is the prior trace-only DSH integration; it is not the new
`packages/dsh-plugin-stet` and is not part of the active core-first path.

## 4. Next step — WP1, not started

**Do not start WP1 until the WP0 diff is reviewed and the next instruction says to proceed.** When
unlocked, WP1 is:

1. Implement zero-dependency `@stet/pulse` at `packages/pulse/` from `docs/PULSE_SCHEMA.md`: exact
   envelope, `KeyboardEvent.timeStamp` → µs clock, dwell/flight/rollover, paste/undo/redo/IME,
   ring-buffer batching and overflow records.
2. Add the tiny CodeMirror 6 adapter and vendor the ~80-line CM6 ↔ Automerge 3.5.0 binding with
   persistent blank-line/ATX-heading anchors and `ImmutableString` IDs/enums/cursors.
3. Add Vitest tests for synthetic dwell/flight/negative-rollover/paste/undo timing, anchor persistence
   through split/merge/undo, and ImmutableString merge semantics.
4. Update this file with exact commands/results and commit the green WP1 gate.

Hard gate after WP1: WP2 stays locked until that Vitest gate is green. WP3 (DSH plugin) stays locked
until WP2's headless `cargo test` gate is green and committed. The delegation fallback chain and
disk-handoff rules are in `SPEC.md` §7.
