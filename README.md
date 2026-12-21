# Stet

A local-first writing instrument. The draft is lossy; the trace is not.

Stet preserves the negative space of writing — cuts, rewrites, pauses, rejected suggestions — and
turns it into private context without asking the author to manage keys. The active implementation plan
is **core-first, DSH-first**:

```text
@stet/pulse (L0, browser) → stet-vault (L1 store, L2 burst, L3 lineage) → dsh-plugin-stet (GUI head)
```

The head can be swapped without changing the data layer. `@stet/pulse` never uses OS-wide key capture;
`stet-vault` is the only owner of SQLCipher, the signing key, and the files; the DSH plugin never opens
the database. Hermes and the MCP bridge are deferred and are not part of this build.

## Status (2026-12-20)

**WP0, WP1, and WP2 are complete. WP3 has not started.** WP1 implements the zero-dependency L0 sensor
and the CM6 ↔ Automerge anchor boundary in `packages/pulse/`. WP2 implements the SQLCipher vault and
deterministic burst analyzer in `crates/stet-vault/`: encrypted reload, tree/edge constraints, a single
writer queue with `DurableAck`, append-only Automerge history, pulse ingestion and L2 `DiffSnapshot`
persistence. The DSH plugin is still a WP3 manifest.

The complete prior implementation remains in `src/` and `src-tauri/` as **migration material** from
the pre-core-first model. Its 401 tests still pass, but they encode the old document/thread model and
the old recipe order; they are not acceptance tests for the current WP1–WP4 contracts. Do not treat
that tree as the new structure. `docs/STATUS.md` has the measured commands and the exact boundary.

## Run the existing checks

```sh
pnpm test                                             # 42 files, 485 tests: 401 legacy + 84 WP1
pnpm exec tsc --noEmit                               # TypeScript 7.0.2 / Vite 8
cargo test --workspace                               # WP2 gate: 42 test functions + 2 doctests
cargo test --manifest-path src-tauri/Cargo.toml      # preserved legacy engine: 315 + 1 + 1 tests
pnpm install --lockfile-only --frozen-lockfile --ignore-scripts --offline
```

The root package is the pnpm workspace root (`packages/pulse`, `packages/dsh-plugin-stet`). Cargo has
`crates/stet-vault` as its member and explicitly excludes the legacy `src-tauri/` workspace.

## Core invariants

- **Strict authorship boundary.** Bots may create replies, margin cards, and proposed `post_edges`;
  they may never mutate human-authored post text. Only a human Accept/Modify enters prose.
- **Strict causal tree + associative graph.** `posts.parent_post_id` is an acyclic reply tree.
  `post_edges` are cyclic cross-links, never conversation ancestry. Human edges default `canon`;
  bot edges start `proposed`.
- **One Automerge 3.5.0 document per post**, with persistent paragraph/ATX-heading `node_id` anchors
  and `ImmutableString` ids, enums, and cursors. The CM6 binding is vendored, not wrapped.
- **SQLCipher at rest** with WAL, one async write queue, `synchronous=FULL`, and durability shown only
  on a real `DurableAck`. Tests use an injected key and never prompt the OS Keychain.
- **Silent identity.** Local secp256k1 root plus NIP-06 bot children; recovery export is Settings-only.
- **`vault_only` fails closed**, including the post's whole causal subtree, before any export.
- **Only the active composer** mounts CM6 + Automerge + `@stet/pulse`; settled posts are Markdown.

## Documents

| file | what it is |
|---|---|
| [`SPEC.md`](SPEC.md) | binding DSH-first architecture, data model, layers, invariants, work packages |
| [`docs/PULSE_SCHEMA.md`](docs/PULSE_SCHEMA.md) | exact L0 envelope, timing, ring buffer, DiffSnapshot and biometric metrics |
| [`docs/CORE_SCHEMA.md`](docs/CORE_SCHEMA.md) | locked SQL schema: posts tree, post_edges, Automerge changes, pulse/burst rows |
| [`docs/ACTIVE_MODE.md`](docs/ACTIVE_MODE.md) | priority-ordered recipes, profiles, four runner guardrails; replaces lowercase file |
| [`docs/STATUS.md`](docs/STATUS.md) | the only disk-truth handoff: files, tests, and next step |
| [`docs/PROPOSAL.md`](docs/PROPOSAL.md) | approved pre-core-first compatibility findings and schema history; do not re-verify versions |
| [`docs/DECISIONS.md`](docs/DECISIONS.md) | historical rulings with a top-level supersession note |
| [`docs/DEFERRED_HERMES_BRIDGE.md`](docs/DEFERRED_HERMES_BRIDGE.md) | deferred old MCP/Hermes design, not a current contract |

## Development conventions

- Pure logic stays pure: new core behavior takes no DOM/network/wall clock in its deterministic paths.
- Do not redo npm/Cargo registry research already recorded in `docs/PROPOSAL.md`; Vite 8.4.1 and
  TypeScript 7.0.2 are pinned and pass the current checks.
- Commit and update `docs/STATUS.md` after every work package. Do not unlock WP2 until WP1's Vitest
  gate is green; do not unlock WP3 until WP2's `cargo test` gate is green and committed.
- Delegation order: `claude sonnet-5-5` → `agy --model gemini-4-carbon-medium` → `delegate_task` on
  `zai/glm-5.4`; workers must write files/tests in the first 25% of their budget and leave the
  required disk handoff in `docs/STATUS.md`.
