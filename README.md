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
the database. Hermes is deferred; the v8 `stet-mcp` stdio gatekeeper is active.

> **Unified `v8` Protocol & 2-Column Workbench update (2026-12-22).** `v8` (`v8Field: true`) is now
> the full primary head and protocol engine:
> - **Protocol (`stet-core/v1` + `stet-trace/v1`):** NIP-06 (`m/44'/1237'/0'/0/0`) 24-word BIP-39
>   root identity, RFC 8785 (JCS) content-addressed `Node` / `Arrow` / `Delegation` / `Attestation`
>   IDs with BIP-340 Schnorr signatures, unsigned `local_meta_json` UI split, non-destructive Essay
>   Edition `Settle` (`snapshot` + reused unchanged `block`s + `associative.supersedes` +
>   `stet.trace.v1` commitment), Margin Card resolution (`dpo_pairs`), `v8` DSH turn import, and
>   `.stet.jsonl` public export / peer verification.
> - **Two-Surface DSH GUI:**
>   1. **Always-Split Left Column** (`@local/dsh-chat-columns` + `packages/dsh-plugin-stet/src/v8-palette.js`):
>      Head 1-off Lexical Prompter + horizontal drag-splitter/collapse seam + vault-global **Essay
>      Palette** (CM6 + Automerge 3.5.0 + `@stet/pulse`, 1.2s autosave, optional `.md` sync,
>      `📎 Attach` / `↑ Quote` seam bridge, inline Margin Cards, and Edition `Settle`).
>   2. **3-Tab Sidebar `Stet` Console** (`src/v8-panel.js`, `src/v8-census.js`): **Field & Arrows**,
>      **Genesis Census v1** (30 Tier 1–3 prompts), and **Credo & `.stet.jsonl` Wire**.
> - Read [docs/STATUS.md](docs/STATUS.md) and [docs/PROTOCOL.md](docs/PROTOCOL.md) for the exact
>   measured test gates and wire specification.

## Status (2026-12-20)

**WP0, WP1, WP2, and WP3 are complete. WP4 is in progress — its deterministic taste foundation,
semantic-lineage record/parser/storage, in-memory Active Mode guardrail runner, and persistent
margin-card store are landed; the manual whole-work sweep engine is implemented. The host DSH-`llm`
gate/draft orchestrator and high-friction lineage classifier are wired after `ingestPulse`; a
live-provider smoke test, L1 burst facts, and manual-summon wiring are next.
The margin-card host API + DSH Accept/Modify/Dismiss UI and deterministic reanalysis due policy are
implemented, and reanalysis now runs at host startup/every five minutes plus a manual button; the
scripted headless ACTIVE_MODE test floor is green.** The
`@stet/dsh-plugin-stet` bundle is installed
and its `stet` main panel and sidebar launcher are active. The host owns a Rust vault sidecar and the
`POST /api/stet` route; the installed head renders nested posts, pruned stubs, Reply/Prune/Cue Turn,
flair pills and Reader Mode. Its single active composer is the real CodeMirror 6 + Automerge 3.5.0 +
`@stet/pulse` stack, with live anchors and batched pulse delivery. The browser layout and the
authenticated route have not been visually exercised; 31 host/client tests and the real sidecar cover
the gate behavior. WP4 is now unlocked.

The complete prior implementation remains in `src/` and `src-tauri/` as **migration material** from
the pre-core-first model. Its 401 tests still pass, but they encode the old document/thread model and
the old recipe order; they are not acceptance tests for the current WP1–WP4 contracts. Do not treat
that tree as the new structure. `docs/STATUS.md` has the measured commands and the exact boundary.

## Run the existing checks

```sh
pnpm test                                             # 42 files, 485 tests: 401 legacy + 84 WP1
pnpm -r test                                          # pulse 84 + DSH plugin 31 tests
pnpm exec tsc --noEmit                               # TypeScript 7.0.2 / Vite 8
cargo test --workspace                               # 47 functions + 2 doctests (WP2 + sidecar)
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
| [`SPEC.md`](SPEC.md) | binding v8 architecture, data model, layers, invariants, work packages |
| [`docs/PULSE_SCHEMA.md`](docs/PULSE_SCHEMA.md) | exact L0 envelope, timing, ring buffer, DiffSnapshot and biometric metrics |
| [`docs/CORE_SCHEMA.md`](docs/CORE_SCHEMA.md) | locked SQL schema: posts tree, post_edges, Automerge changes, pulse/burst rows, v2 taste ledger |
| [`docs/TASTE.md`](docs/TASTE.md) | WP4 Author Taste Profile: positive diction/style evidence, explicit pinned rules, full-corpus reanalysis |
| [`docs/LINEAGE.md`](docs/LINEAGE.md) | WP4 semantic-lineage record and model reply contract; v3 immutable lineage storage |
| [`docs/RUNNER.md`](docs/RUNNER.md) | deterministic Active Mode recipes, reply validation, and G1–G4 guardrail runner |
| [`docs/ACTIVE_MODE.md`](docs/ACTIVE_MODE.md) | priority-ordered recipes, profiles, four runner guardrails; replaces lowercase file |
| [`docs/WP3_HOST_PORT.md`](docs/WP3_HOST_PORT.md) | WP3 sidecar, HTTP host-port methods, and browser-ui boundary |
| [`docs/STATUS.md`](docs/STATUS.md) | the only disk-truth handoff: files, tests, and next step |
| [`docs/PROPOSAL.md`](docs/PROPOSAL.md) | approved pre-core-first compatibility findings and schema history; do not re-verify versions |
| [`docs/DECISIONS.md`](docs/DECISIONS.md) | historical rulings with a top-level supersession note |
| [`docs/DEFERRED_HERMES_BRIDGE.md`](docs/DEFERRED_HERMES_BRIDGE.md) | deferred old MCP/Hermes design, not a current contract |

## Development conventions

- Pure logic stays pure: new core behavior takes no DOM/network/wall clock in its deterministic paths.
- Do not redo npm/Cargo registry research already recorded in `docs/PROPOSAL.md`; Vite 8.4.1 and
  TypeScript 7.0.2 are pinned and pass the current checks.
- Commit and update `docs/STATUS.md` after every work package. The WP2 and WP3 gates are in
  `STATUS.md`; WP4 is in progress, with its full gate still to be green.
- Delegation order: `claude sonnet-5-5` → `agy --model gemini-4-carbon-medium` → `delegate_task` on
  `zai/glm-5.4`; workers must write files/tests in the first 25% of their budget and leave the
  required disk handoff in `docs/STATUS.md`.
