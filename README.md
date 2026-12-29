# Stet

A local-first writing instrument. The draft is lossy; the trace is not.

Stet preserves the negative space of writing — cuts, rewrites, pauses, rejected suggestions — and
turns it into private context without asking the author to manage keys. The active implementation plan
is **core-first, DSH-first**:

```text
@stet/trace (L0, browser) → stet-vault (L1 store, L2 burst, L3 lineage) → dsh-plugin-stet (GUI head)
```

The head can be swapped without changing the data layer. `@stet/trace` never uses OS-wide key capture;
`stet-vault` is the only owner of SQLCipher, the signing key, and the files; the DSH plugin never opens
the database. The unified `stet` engine exposes `stet mcp` (18-tool stdio gatekeeper) and headless
prompt/voice hooks for DSH, Antigravity, Hermes, Claude Code, Cursor, and Codex.

> **Unified `v8` Engine, 18-Tool MCP, Epigenetic Memome Crawlers & DSH Sole GUI Head (2026-12-25).**
> `@stet/dsh-plugin-stet` (inside DeepSeek Harness) is now the **sole GUI head**, backed by the
> decoupled headless Rust protocol engine (`stet-vault`, `stet-mcp`, and `stet-cli`) with 18 fail-closed
> MCP tools, lossless prompt + voice capture (`stet ingest`, `stet sensor`, `stet wrap`), epigenetic
> chromatin flags & 5-species Markov crawlers (`stet doctor`, `stet crawl`, `stet flag`, `stet drone`,
> `stet memosomes`, `tools/crawlers/`), and bounded `ReaderPool` / scoped palette IPC:
> - **Protocol (`stet-core/v1` + `stet-trace/v1`):** NIP-06 (`m/44'/1237'/0'/0/0`) 24-word BIP-39
>   root identity, RFC 8785 (JCS) content-addressed `Node` / `Arrow` / `Delegation` / `Attestation`
>   IDs with BIP-340 Schnorr signatures, unsigned `local_meta_json` UI split, Automerge 3.5.0 CRDT
>   binary + DAG head persistence on `live_projections`, non-destructive Essay Edition `Commit`
>   (`settle_edition`), selective-disclosure `stet.trace.v1` Merkle proofs, `.stet.jsonl` + NIP-01
>   Nostr export/import, and cross-slice `compute_superposition`.
> - **End-to-End Biometric Burst-to-Graph Pipeline:** Every sealed typing burst in CodeMirror 6
>   compiles into an immutable `staged` L2 `snapshot` node wired into a trajectory DAG
>   (`replies_to`, `forks_from`, `supersedes`, `compiles_from`) with per-burst semantic `#meme`
>   subgraphs (`canon_hits` surviving prose vs. `ghost_hits` negative-space deletions), recurring
>   `motif` promotion, all 4 `dpo_pairs` preference sources (`burst_rewrite`, `ai_rejection`,
>   `human_edit_of_ai`, `branch_prune`), deterministic Author Taste Profile reanalysis, G1–G4
>   Active Mode margin proposals, and 5-axis witness-cited `get_cognitive_profile`.
> - **Two-Surface Workbench + Interactive 2D Graph Map:**
>   1. **Always-Split Left Column** (`packages/dsh-plugin-stet/src/v8-palette.js`): Head Prompter +
>      vault-global **Essay Palette** (CM6 + Automerge 3.5.0 + `@stet/trace`, Active Mode profile
>      selector, live `◈ Map` 2D Burst & Semantic Graph drawer, inline Margin Cards, `📎 Attach` /
>      `↑ Quote` seam bridge, and Edition `Commit`).
>   2. **4-Tab `Stet` Console** (`src/v8-panel.js`, `src/v8-burst-map.js`, `src/v8-census.js`):
>      **Field & Arrows**, **Burst & Semantic Map** (2D SVG trajectory & `#meme` graph), **Genesis
>      Census v1** (30 Tier 1–3 prompts), and **Credo & `.stet.jsonl` Wire** (`Reanalyze Voice`,
>      Living Credo, peer diff).
> - Read [SPEC.md](SPEC.md), [docs/STATUS.md](docs/STATUS.md), and [docs/PROTOCOL.md](docs/PROTOCOL.md)
>   for the full architecture, measured test gates, and wire specification.

## Verification commands

```sh
python3 .agents/skills/verify-stet/scripts/verify_stet.py   # All 4 gates (JCS/BIP-340, probes, TS/Vitest/DSH, security + cargo workspace)
cargo clippy --workspace --all-targets -- -D warnings       # 0 warnings across stet-vault, stet-mcp, stet-cli
cargo fmt --all -- --check                                  # rustfmt clean
```

The root package is the pnpm workspace root (`packages/trace`, `packages/dsh-plugin-stet`,
`packages/stet-bin/*`). Cargo manages `crates/stet-vault`, `crates/stet-mcp`, and
`crates/stet-cli`. Both the standalone `apps/desktop` shell and the historical pre-v7 `src/` +
`src-tauri/` Tauri prototype have been retired in favor of DSH as the sole GUI head.

## Core invariants

- **Strict authorship & attribution boundary.** Autonomous bots (`stet-mcp`, Active Mode) may only
  create reply nodes, proposal-only `margin_card_proposals`, and `proposed` `arrows` — never
  mutating human prose directly. Foreground AI edits explicitly requested via `stet_composition`
  are signed by a derived `human_accepted_ai` child key unless substantively rewritten by hand.
- **Typed bi-temporal DAG & associative field.** `nodes` are immutable and JCS content-addressed;
  `arrows` enforce 5 closed roles (`causal`, `structural`, `compilation` strictly acyclic;
  `associative`, `preference` cyclic + namespaced `prefix:name` predicates) with `valid_from` /
  `valid_until` and `arrow_witnesses` provenance.
- **CodeMirror 6 + Automerge 3.5.0 + `@stet/trace`**, with persistent paragraph/heading/code
  `ImmutableString` anchors, vendored CM6 binding, and binary Automerge CRDT snapshots on
  `live_projections`.
- **SQLCipher at rest** with WAL, one async write queue, `synchronous=FULL`, and `DurableAck` only
  after transaction commit. Tests use injected entropy/keys and never prompt the OS Keychain.
- **Silent NIP-06 identity.** Local 24-word BIP-39 / `m/44'/1237'/0'/0/0` `secp256k1` root plus
  deterministic derived child actors (`stet.delegation.v1`); recovery export is Settings/CLI-only.
- **`vault_only` fails closed** through recursive `node_effective_visibility` across store reads,
  `stet-mcp`, LLM context assembly, taste/cognitive profiling, and `.stet.jsonl` / Nostr exports.
- **Only the active composer** mounts CM6 + Automerge + `@stet/trace`; settled nodes render as
  lightweight Markdown and interactive 2D SVG graph nodes.

## Documents

| file | what it is |
|---|---|
| [`SPEC.md`](SPEC.md) | binding v8 architecture, data model, layers, invariants, work packages |
| [`docs/PROTOCOL.md`](docs/PROTOCOL.md) | `stet-core/v1` + `stet-trace/v1` wire spec, NIP-06 identity, transport ladder, Genesis Census |
| [`docs/SECURITY.md`](docs/SECURITY.md) | protected assets, B1–B4 trust boundaries, and explicit non-goals |
| [`docs/AGGREGATION.md`](docs/AGGREGATION.md) | multi-user meme-graph overlap, decentralized signing vs. curated aggregation, and Observatory overlays |
| [`docs/TRACE_SCHEMA.md`](docs/TRACE_SCHEMA.md) | exact L0 trace envelope, timing, ring buffer, DiffSnapshot and biometric metrics |
| [`docs/CORE_SCHEMA.md`](docs/CORE_SCHEMA.md) | locked SQL schema: posts tree, post_edges, Automerge changes, pulse/burst rows, v2 taste ledger |
| [`docs/TASTE.md`](docs/TASTE.md) | WP4 Author Taste Profile: positive diction/style evidence, explicit pinned rules, full-corpus reanalysis |
| [`docs/LINEAGE.md`](docs/LINEAGE.md) | WP4 semantic-lineage record and model reply contract; v3 immutable lineage storage |
| [`docs/RUNNER.md`](docs/RUNNER.md) | deterministic Active Mode recipes, reply validation, and G1–G4 guardrail runner |
| [`docs/ACTIVE_MODE.md`](docs/ACTIVE_MODE.md) | priority-ordered recipes, profiles, four runner guardrails; replaces lowercase file |
| [`docs/WP3_HOST_PORT.md`](docs/WP3_HOST_PORT.md) | WP3 sidecar, HTTP host-port methods, and browser-ui boundary |
| [`docs/DSH_COMPATIBILITY.md`](docs/DSH_COMPATIBILITY.md) | DeepSeek Harness (`dsh`) minor-lock policy, seam checklist, and deliberate minor-upgrade ritual |
| [`docs/STATUS.md`](docs/STATUS.md) | the only disk-truth handoff: files, tests, and next step |
| [`docs/PROPOSAL.md`](docs/PROPOSAL.md) | approved pre-core-first compatibility findings and schema history; do not re-verify versions |
| [`docs/DECISIONS.md`](docs/DECISIONS.md) | historical rulings with a top-level supersession note |
| [`docs/DEFERRED_HERMES_BRIDGE.md`](docs/DEFERRED_HERMES_BRIDGE.md) | deferred old MCP/Hermes design, not a current contract |

## Development conventions

- Pure logic stays pure: new core behavior takes no DOM/network/wall clock in its deterministic paths.
- Do not redo npm/Cargo registry research already recorded in `docs/PROPOSAL.md`; Vite 8.4.1 and
  TypeScript 7.0.2 are pinned and pass the current checks.
- Commit and update `docs/STATUS.md` after every work package; run `verify_stet.py`, `cargo clippy -- -D warnings`, and `cargo fmt --check` before landing.
- Delegation order: `claude sonnet-5-5` → `agy --model gemini-4-carbon-medium` → `delegate_task` on
  `zai/glm-5.4`; workers must write files/tests in the first 25% of their budget and leave the
  required disk handoff in `docs/STATUS.md`.
