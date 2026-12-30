# Stet

A local-first writing instrument and 3-plane memory engine. The draft is lossy; the trace is not.

Stet preserves the negative space of writing — cuts, rewrites, pauses, rejected suggestions — and turns it into private, cryptographically signed context without asking the author to manage keys.

```text
@stet/trace (L0, browser) → stet engine (SQLCipher vault + Plane 2 project memory + Plane 3 stet-code + MCP) → modular DSH plugins
```

The GUI head is **6 independent, composable DeepSeek Harness (DSH) plugins** in one repo, backed by a single statically-linked Rust binary (`stet`). Use the full daily-driver studio (`profiles/stet`), run memory-only in stock DSH (`profiles/stet-minimal`), or run headless `stet mcp` + `stet serve` without DSH at all.

---

## Quickstart (Clone → Daily-Driver DSH Studio)

### Prerequisites
- **Rust** (`cargo`, C toolchain) — builds the single self-contained `stet` binary (SQLCipher, OpenSSL, `sqlite-vec`, and `tree-sitter` are bundled; zero runtime system libs).
- **Node.js ≥ 20** and **pnpm 10** — builds browser bundles and links plugins.
- **DeepSeek Harness (`dsh ^0.3.0-rc.4`)** for the GUI head: `npm install -g @deepseek-ai/dsh@0.3.0-rc.4`. *(Optional if you only want headless CLI / MCP / `stet serve`.)*

### 1. Clone, setup, and launch

```sh
git clone https://github.com/metanoetes/stet.git
cd stet
pnpm install
pnpm run setup   # builds release `stet` (-> ~/.stet/bin/stet), builds plugin clients, wires ~/.dsh/profiles/stet
pnpm start       # launches `dsh --profile stet` (your daily-driver Stet studio)
```

Useful `pnpm run setup` flags:
- `--profile stet-minimal` — memory-only DSH head (`@stet/dsh-core` only, 0 KB browser JS, stock DSH UI)
- `--no-cjk` / `--no-brand` / `--no-focus` — omit optional plugins from your profile
- `--vault <path>` — target a specific `vault.db` (defaults to `~/.stet/vault.db`, auto-detecting an existing `~/.dsh/profiles/web/stet/vault.db` if present)

Updating later is non-destructive: `git pull && pnpm run setup` refreshes `stet` and all workspace plugins without touching your vault, chats, or `~/.dsh/profiles/stet/cordis.patch.yml`.

### 2. Wire external AI agents to the same vault (optional)

```sh
~/.stet/bin/stet setup --host all --with-hooks --with-skills
# Supported hosts: claude-code | cursor | antigravity | codex | dsh | hermes | all
```

### 3. Headless-only / no DSH required

```sh
cargo install --path crates/stet-cli
stet setup --host claude-code --with-hooks --with-skills
stet serve   # standalone localhost web studio (no DSH needed)
```

---

## Modular Architecture (Single Repo)

### Rust Engine (`crates/` → one `stet` binary)
- [`crates/stet-ipc`](crates/stet-ipc) — Zero-SQLCipher shared IPC, path discovery, and hardened HTTP/curl transport primitives (`serde_json` + stdlib only).
- [`crates/stet-vault`](crates/stet-vault) — Plane 1 encrypted SQLCipher thought-field + Plane 2 isolated project memory (`slice_id: "project:<slug>"`), NIP-06 / BIP-340 Schnorr signing, RFC 8785 JCS, L2 burst compilation, epigenetic memome & Markov crawlers, `stet-vaultd` Unix-socket daemon.
- [`crates/stet-code`](crates/stet-code) — Plane 3 disposable per-worktree code intelligence (`tree-sitter` + Lisp/Clojure S-expr + optional `sqlite-vec` & SCIP) over `code.sock`, strictly outside encrypted `vault.db`.
- [`crates/stet-mcp`](crates/stet-mcp) — Zero-key stdio MCP gatekeeper (26 fail-closed domain tools + `request_tools`; runtime deps strictly `serde_json` + `stet-ipc`).
- [`crates/stet-cli`](crates/stet-cli) — Unified `stet` CLI (`daemon`, `mcp`, `project`, `code`, `ingest`, `compile`, `analyze`, `doctor`, `crawl`, `flag`, `drone`, `stances`, `memosomes`, `arrow`, `models`, `sensor`, `wrap`, `census`, `export`/`import`, `backup`/`restore`, `keychain`, `setup`, `serve`).

### Independent DSH Plugins (`plugins/`)

Every plugin declares a minor-locked `engines.dsh: "^0.3.0-rc.4"` and can be enabled or omitted independently:

| Plugin | Standalone? | Client size | Responsibility |
|---|---|---:|---|
| [`plugins/dsh-core`](plugins/dsh-core) (`@stet/dsh-core`) | **Yes** (Web, TUI, headless) | `0 KB` | Host-only engine bridge: `stet-vaultd` + `/api/stet-v8`, passive DSH turn capture, `<stet_collisions>`, `stet_field` agent tools, background embedder, Active Mode, Cordis `stetHost` service. |
| [`plugins/dsh-draft`](plugins/dsh-draft) (`@stet/dsh-draft`) | Needs `dsh-core` | `5.3 MB` | Native right-panel `Draft` tab (`CodeMirror 6` + `Automerge 3.5.0` WASM + `@stet/trace`), atomic `.md` bridge (`/api/stet-essay`), `stet_composition` tools, `◈ Map` drawer, Ghost Replay, Margin Rail. |
| [`plugins/dsh-console`](plugins/dsh-console) (`@stet/dsh-console`) | Needs `dsh-core` | `204 KB` | Lightweight 4-tab `Stet` sidebar Console + right-panel thread subgraph (zero CM6/WASM): **Memome · Radial Hasse**, **Field & Arrows**, **Genesis Census v1**, **Credo & `.stet.jsonl` Wire**. |
| [`plugins/dsh-focus-monitor`](plugins/dsh-focus-monitor) (`@stet/dsh-focus-monitor`) | **Yes** (talks to `vault.sock`) | `<30 KB` | Opt-in settled-highlight attention monitor planting decaying epigenetic `promote` flags for crawlers. |
| [`plugins/dsh-cjk`](plugins/dsh-cjk) (`@stet/dsh-cjk`) | **Yes — Stet-independent** | `33 KB` | Offline CJK phrase grouping, tone-marked pinyin, hover-gloss popover, personal overrides, optional LLM fallback across DSH chat + Draft/Console. |
| [`plugins/dsh-brand`](plugins/dsh-brand) (`@stet/dsh-brand`) | **Yes — Stet-independent** | `<25 KB` | Warm archival paper / obsidian theme, proofreader *stet* mark, custom title/favicons, hides DeepSeek branding. |

### Shared Libraries & Profiles
- [`packages/trace`](packages/trace) (`@stet/trace`) — Zero-dependency L0 biometric trace sensor and vendored CM6/Automerge boundary.
- [`packages/ui-shared`](packages/ui-shared) (`@stet/ui-shared`) — Shared pure v8 HTTP/graph helpers, 2D Burst Map widget, and zero-overhead optional bridges (`cjk-bridge`, `draft-bridge`).
- [`packages/stet-bin`](packages/stet-bin) (`@stet/bin-<os>-<arch>`) — Platform binary staging packages for npm distribution.
- [`profiles/`](profiles) — Turnkey DSH profile presets (`stet`, `stet-minimal`) wired by [`scripts/setup.mjs`](scripts/setup.mjs) and launched by [`scripts/start.mjs`](scripts/start.mjs).

---

## Core Invariants

- **Strict authorship & attribution boundary.** Autonomous bots (`stet-mcp`, Active Mode) may only create reply nodes, proposal-only `margin_card_proposals`, and `proposed` `arrows` — never mutating human prose directly. Foreground AI edits explicitly requested via `stet_composition` are signed by a derived `human_accepted_ai` child key unless substantively rewritten by hand.
- **Typed bi-temporal DAG & associative field.** `nodes` are immutable and RFC 8785 (JCS) content-addressed; `arrows` enforce 5 closed roles (`causal`, `structural`, `compilation` strictly acyclic; `associative`, `preference` cyclic + namespaced `prefix:name` predicates) with `valid_from` / `valid_until` and `arrow_witnesses` provenance.
- **SQLCipher at rest** with WAL, one serialized async write queue + bounded read-only `ReaderPool`, `synchronous=FULL`, and `DurableAck` only after commit.
- **Silent NIP-06 identity.** Local 24-word BIP-39 / `m/44'/1237'/0'/0/0` `secp256k1` root plus deterministic derived child actors (`stet.delegation.v1`).
- **`vault_only` fails closed** through materialized `v8_node_effective_visibility` across store reads, `stet-mcp`, LLM context assembly, taste/cognitive profiling, and `.stet.jsonl` / Nostr exports.
- **3-Plane isolation.** Plane 2 project memory (`slice_id: "project:<slug>"`, `thought_field_visible = 0`) never contaminates Plane 1 personal prose/taste, and Plane 3 disposable code indexes (`~/.stet/code/*.db`) live strictly outside encrypted `vault.db`.

---

## Verification Commands

```sh
python3 .agents/skills/verify-stet/scripts/verify_stet.py   # All 4 gates (JCS/BIP-340, probes, TS/Vitest/plugins, security + cargo workspace)
pnpm run check:dsh-compat                                   # Lockstep engines.dsh validation across all 6 plugins/*
cargo clippy --workspace --all-targets -- -D warnings       # 0 warnings across stet-vault, stet-code, stet-mcp, stet-cli
cargo fmt --all -- --check                                  # rustfmt clean
```

## Documents

| file | what it is |
|---|---|
| [`SPEC.md`](SPEC.md) | binding v8 architecture, data model, layers, invariants, work packages |
| [`docs/PROTOCOL.md`](docs/PROTOCOL.md) | `stet-core/v1` + `stet-trace/v1` wire spec, NIP-06 identity, transport ladder, Genesis Census |
| [`docs/SECURITY.md`](docs/SECURITY.md) | protected assets, B1–B4 trust boundaries, and explicit non-goals |
| [`docs/AGGREGATION.md`](docs/AGGREGATION.md) | multi-user meme-graph overlap, decentralized signing vs. curated aggregation, and Observatory overlays |
| [`docs/DSH_COMPATIBILITY.md`](docs/DSH_COMPATIBILITY.md) | DeepSeek Harness (`dsh`) minor-lock policy, seam checklist, and deliberate minor-upgrade ritual |
| [`docs/TRACE_SCHEMA.md`](docs/TRACE_SCHEMA.md) | exact L0 trace envelope, timing, ring buffer, DiffSnapshot and biometric metrics |
| [`docs/TASTE.md`](docs/TASTE.md) | Author Taste Profile: positive diction/style evidence, explicit pinned rules, full-corpus reanalysis |
| [`docs/ACTIVE_MODE.md`](docs/ACTIVE_MODE.md) | priority-ordered recipes, profiles, four runner guardrails |
| [`docs/STATUS.md`](docs/STATUS.md) | disk-truth handoff: active v8.2 layout, crates, plugins, and measured gates |
