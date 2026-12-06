# Phase 3 implementation notes

Running log per slice: what was built, the real commands and exit codes observed, and what the next
slice must know. Nothing is claimed that was not run by the orchestrator on the final tree.

## Slice A — model access and Settings

Built by a GLM-5.4 subagent that hit its iteration cap before writing this section; the orchestrator
re-ran every exit criterion on the resulting tree and wrote this record. Two things the subagent left
unfinished were finished here: the `tauri build` observation, and this file.

### Exit-criteria commands (orchestrator, on the final tree)

| # | Command | Exit | Evidence |
|---|---|---|---|
| 1 | `cargo test --manifest-path src-tauri/Cargo.toml` | `0` | **69 unit tests** (42 Phase 1–2 + 12 `core::models` + 9 `net` + 2 `keychain` + 3 `store::model_config` + migration list) + 1 integration (`tests/relaunch.rs`) + 1 `compile_fail` doctest |
| 2 | `npm test` | `0` | Vitest 5.1.2: **22 files, 206 tests** (193 prior + 13: Settings component, port, storage adapters) |
| 3 | `tsc --noEmit` | `0` | clean under TypeScript 7.0.2 |
| 4 | `npm run build` | `0` | Vite 8.4.1; the >500 kB chunk warning predates Phase 3 |
| 5 | `cargo check --features desktop` | `0` | zero warnings |
| 6 | `npm run tauri build -- --debug` | `0` | binary at `src-tauri/target/debug/stet`; generated 8 ACL files including `export_recovery_phrase.toml` |
| 7 | `sqlite3` on `0003_model_configs.sql` | n/a | seeded rows are `background|ollama|0` and `agent|ollama|0` — **AI off by default**, verified in data |

### What exists

- **`src-tauri/src/core/models.rs` (pure):** `build_request` / `parse_reply` for four provider shapes —
  ollama (`POST {base}/api/chat`), openai-compatible (`/v1/chat/completions`, bearer), anthropic
  (`/v1/messages`, `x-api-key` + `anthropic-version`), gemini
  (`/v1beta/models/{model}:generateContent`, key in the `x-goog-api-key` **header** so it never enters a
  URL). Plus the Ollama catalog (`GET /api/tags`) so no model id is ever invented.
- **Redaction is tested, not asserted:** `ModelConfig` has no key field; `HttpRequest`'s `Debug` redacts
  secret headers; a test confirms the key really is in the request and then that it appears as
  `[redacted]` in `Debug`; `redact_secret`/URL-stripping have their own tests.
- **`src-tauri/src/net/` — the only network code.** `Transport` trait + `complete` / `catalog` /
  `test_connection`; one retry only on connect-failure, 429, 5xx/529 — **never on a timeout**; 8 MiB body
  cap, zero redirects, global timeout. `ureq` is an *optional* dependency behind a `net` feature that only
  `desktop` pulls in, so the default `cargo test` build links no HTTP client at all.
- **Keys:** the `KeyStore` trait gained `delete_kek`; refs are `stet.model.<config_id>`; commands are
  `model_set_key` (read-back confirmed), `model_key_status -> {present: bool}`, `model_clear_key`. No
  command returns a key. `export_recovery_phrase` is now real (`RecoveryPhraseOut(Zeroizing<String>)`, no
  `Debug`) and is invoked by exactly one UI path.
- **`0003_model_configs.sql`:** STRICT, `config_id IN ('background','agent')`, `enabled IN (0,1)` default
  0, **no key column and a comment saying why** (the keychain answers "is there a key").
- **Settings UI (`src/app/Settings.tsx`):** a gear in the header, closed on mount (G1: no first-launch
  prompt). Two slots with kind / base URL / model id / Ollama catalog picker / key status / enable toggle
  that **reverts if the vault refuses** / Test connection disabled while dirty. Recovery export is
  confirm → reveal → phrase in the DOM only while revealed, never logged, never auto-copied. The browser
  build renders the panel with fieldsets disabled and an honest "Desktop only" reason.

### The L2 zero-network test was re-scoped, and is now stronger

Phase 3 legitimately added one HTTP client, so the Phase 2 claim "no HTTP crate anywhere in Cargo.toml"
could no longer be the assertion. It was not deleted or softened — it was replaced with a stronger one,
which is the check I care about most in this slice:

1. the client must be `optional = true` with `default-features = false`; `default = []`; only `net` names
   it; `desktop` pulls in `net` — so the test build still links no HTTP client (the same mechanism that
   keeps `keyring` out of test binaries);
2. every *other* HTTP client and every LLM SDK (`reqwest`, `hyper`, `isahc`, `attohttpc`, `minreq`,
   `openai`, `anthropic`, `ollama`) stays out of the manifest and out of `stet`'s lock stanza; `tokio`
   stays `sync`-only;
3. **new:** a scan over every `.rs` file in `src/` — only `net/http.rs` may name the client or
   `std::net`/`TcpStream`/`UdpSocket`, only `commands/` and `net/` may name `crate::net`, and only
   `lib.rs` declares `mod net`. So no Layer 2 module can reach the transport even indirectly.

### What slice B must know

Run a completion with:

```rust
stet_lib::net::complete(&cfg, key.as_deref(), &Prompt::system_user(sys, user), &GenOptions{..}, &transport, timeout)
```

- `cfg: ModelConfig { config_id, kind, base_url: Option<String>, model_id, enabled }` from
  `Vault::model_configs()`; `key` from `keychain::load_model_key(ks, config_id)` (`Option<Zeroizing<String>>`).
- `transport: &dyn Transport` — `HttpTransport` in the desktop runtime; **fake it in tests** by scripting
  `send()` to return recorded bodies from `contract/fixtures/models/`. No test performs a network call.
- Errors come back already key-scrubbed; a timeout is never retried, so an L3 worker must treat it as a
  failed job rather than looping.
- `enabled = 0` for both slots on first launch: **an unconfigured worker is a no-op**, and slice B must
  prove that with a test rather than assume it.
- Catalog: `net::catalog(base_url, &transport, timeout)`; probe: `net::test_connection(...)`.

### Known gaps carried forward

- The `export_recovery_phrase` window is exercised only in component tests; the real Keychain prompt and a
  live WebView remain the one unproven path (unchanged since Phase 1).
- The repo is not `rustfmt`-clean (145 diffs, nearly all pre-existing); not part of any exit criterion.
- `cargo test` with `--features net` alone is not a supported combination (it needs `desktop`'s commands);
  the superset build `--features desktop` is the one that must pass and does.
