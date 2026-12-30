# STATUS — Current v8.2 Disk Truth

## Architecture Snapshot (2026-12-30)

- **5 Rust Crates (`crates/` → unified `stet` binary):**
  - `crates/stet-ipc`: zero-SQLCipher shared transport, path/socket/`.stet-project` discovery, POSIX `api_key_env` validation, zero-tempfile `curl --config -` HTTPS client, and NDJSON Unix-socket RPC framing (`serde_json` + stdlib only).
  - `crates/stet-vault`: Plane 1 encrypted SQLCipher thought-field + Plane 2 isolated project memory (`slice_id: "project:<slug>"`, `thought_field_visible = 0`), NIP-06/BIP-340 signing, RFC 8785 JCS, L2 burst compilation, epigenetic memome & 5-species Markov crawlers, `stet-vaultd` Unix-socket daemon. Retains only `Key`, `StoreError`, `DurableAck`, and the v1–v6→v7→v8 schema migration path (legacy `stet-vault-host` binary and v1–v7 `store::Vault` runtime retired).
  - `crates/stet-code`: Plane 3 disposable per-worktree code intelligence (`tree-sitter` + Clojure/Lisp S-expr + FTS5 + optional `sqlite-vec` & SCIP) over `code.sock`, strictly outside `vault.db`.
  - `crates/stet-mcp`: zero-key stdio MCP gatekeeper (**26 fail-closed domain tools** [22 vault/project + 4 strictly-local `code_*`] + `request_tools`; runtime deps strictly `serde_json` + `stet-ipc`), supporting `--surface`, `--advertise core|full`, and split-engine `--remote`.
  - `crates/stet-cli`: unified `stet` binary (`daemon`, `mcp`, `project`, `code`, `ingest`, `compile`, `analyze`, `doctor`, `crawl`, `flag`, `drone`, `stances`, `memosomes`, `arrow`, `models`, `sensor`, `wrap`, `census`, `export`/`import`, `backup`/`restore`, `keychain`, `setup`, `serve`).
- **6 Modular Lockstep DSH Plugins (`plugins/dsh-*`, `engines.dsh: "^0.3.0-rc.4"`):**
  - `plugins/dsh-core` (`@stet/dsh-core`, 0 KB browser JS): Host-only `stet-vaultd` + `/api/stet-v8`, DSH turn capture, `<stet_collisions>`, `stet_field` tool, semantic embedder backfill, Active Mode G1–G4, Cordis `stetHost` service.
  - `plugins/dsh-draft` (`@stet/dsh-draft`): Native `sidebarRight` `Draft` tab (`CodeMirror 6` + `Automerge 3.5.0` WASM + `@stet/trace`), `/api/stet-essay` `.md` bridge, `stet_composition` tool, Ghost Replay, 2D Burst Map, Margin Rail.
  - `plugins/dsh-console` (`@stet/dsh-console`): Lightweight 4-tab `Stet` Console + right-panel thread subgraph (Memome Radial Hasse, bounded Field & Arrows, Genesis Census v1, Credo & `.stet.jsonl` Wire + Model Routing).
  - `plugins/dsh-focus-monitor` (`@stet/dsh-focus-monitor`): Reading/highlight attention monitor planting decaying epigenetic `promote` flags (prefers `stetHost.hostCall()` with standalone `vault.sock` fallback, same-origin + owner guarded).
  - `plugins/dsh-cjk` (`@stet/dsh-cjk`, standalone): Offline CJK phrase/pinyin/gloss annotator (`/api/stet-cjk`, `cjk-lexicon.json.gz`, DOM observer, `window.__STET_CJK_BRIDGE__`).
  - `plugins/dsh-brand` (`@stet/dsh-brand`, standalone): Stet mark, favicons, archival paper/obsidian & burnished gold theme.
- **Shared Packages, Profiles & Tooling:**
  - `packages/trace` (`@stet/trace`), `packages/ui-shared` (`@stet/ui-shared`), `packages/stet-bin` (`@stet/bin-<os>-<arch>`), `profiles/{stet,stet-minimal}`, `scripts/{setup,start,check-dsh-compat}.mjs`, `tools/{sync_all.py,build_cjk_lexicon.py,crawlers/{harness,wen}.py}`.

## Streamlining & Hardening Pass (2026-12-30)

- **Shared Transport Crate (`crates/stet-ipc`) & Security Hardening:**
  - Consolidated 4× duplicated vault/code socket discovery, 4× `.stet-project` slug discovery, 4× Unix-socket NDJSON RPC framing, and 3× HTTP/`curl` clients into zero-SQLCipher `crates/stet-ipc`, closing tempfile races, weak `api_key_env` checks, and plaintext non-loopback `http://` Bearer sends in `stet-code/src/embed.rs` and `stet-mcp/src/lib.rs`.
  - Fixed `stet-code/src/sync.rs` SCIP `code_fts` wipe, `scip.rs` `.stet-project` pin discovery, `stet-code/src/daemon.rs` missing `active_clients` idle-shutdown guard, `stet-mcp` `request_tools` spurious `list_changed` & `stale_anchor` recovery hint, `dsh-focus-monitor` `sameOrigin` + `stetHost.hostCall()`, `dsh-core` KV-cache `turnCacheKey` + binary-resolver precedence, and `dsh-cjk`/`dsh-console` package `files`.
- **Legacy v1–v7 & Dead-Code Retirement (~29,000+ LOC removed):**
  - Removed retired `stet-vault-host.rs` binary (2.7k LOC), legacy v1–v7 `store/*` runtime (~6.9k LOC), 13 legacy Rust integration test suites (11.5k LOC), `lineage/manual_sweep.rs`, dead v8 methods/RPCs, 25/25 orphaned `contract/fixtures/*`, 575-LOC dead v7 composer in `dsh-draft/src/composer.js`, 270-LOC dead `createStetMemeBridge` in `dsh-core/host/v8-ontology.js`, legacy `pulse` shims in `@stet/trace`, `tools/agent-run.sh`, and 8 unused Rust/npm dependencies (`tokio`, `sha2`, `serde`, `codemirror`, `@codemirror/language`, `@lezer/highlight`, `@types/react`, `@types/react-dom`).
  - Archived 11 superseded v7/v8.0 docs into `docs/archive/`, removed 5 pre-v7 Tauri build logs, trimmed `docs/STATUS.md`, and synced all 8 canonical docs + `SPEC.md` + `README.md` + `AGENTS.md` + `verify-stet`.

## Verification Gates

Run the full 4-gate adversarial suite before shipping:

```sh
python3 .agents/skills/verify-stet/scripts/verify_stet.py
pnpm run check:dsh-compat
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

*(Historical milestone logs from 2026-12-20..29 are preserved in git history and `docs/archive/`.)*
