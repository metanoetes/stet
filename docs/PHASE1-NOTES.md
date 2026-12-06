# Phase 1 implementation notes

Running log of what each slice actually did, what differs from `docs/PROPOSAL.md`, and what the next slice must know.
Claims below are backed by a command that ran; the exit codes are the ones observed.

## S1 — toolchain, Tauri host, SQLite store

### Exit-criteria commands (run on the final tree)

| Command | Exit | Evidence |
|---|---|---|
| `npm install` | 0 | `up to date`; the first install on a clean `node_modules` added 63 packages |
| `npm test` | 0 | Vitest 5.1.2, node env: 1 file, 2 tests passed |
| `npm run build` | 0 | `tsc --noEmit` clean, then Vite 8.4.1 built `dist/` |
| `npm run journal-test` (= `cargo test --manifest-path src-tauri/Cargo.toml`) | 0 | 9 unit tests + 1 `compile_fail` doctest passed |

Also run:

- `npm run rust-check-desktop` (`cargo check --features desktop`) exit 0. The `commands/` and `desktop.rs` code compiles against Tauri 2.11.5. It was **not** launched, and nothing renders a webview yet.
- `npm run rust-tree` shows the dependency graph for the default (no-feature) build. It has no `tauri`, `wry`, `gtk` or `webkit` crate. (`src-tauri/target/` still holds legacy webview artifacts from the old app. Judge by the graph, not by that directory.)

Rust tests that exist and pass: `store::migration_applies_and_is_idempotent`, `store::append_only_triggers`, `store::pragma_state`, `store::encrypted_at_rest`, `store::queue_acks_after_commit`, `store::crash_durability`. Extra: `store::queue_failed_job_rolls_back_and_reports`, `store::append_change_is_idempotent_on_hash`, `core::tests::doc_id_is_32_lowercase_hex`, and the `DurableAck` `compile_fail` doctest (a struct literal outside `queue.rs` does not compile).

Tests are `include!`d into `store/mod.rs` (not `mod tests`) so the names are exactly `store::<name>` as the spec lists them.

### TypeScript pin: 5.9.3

- 5.9.3 passes `tsc --noEmit` and `npm run build` on this scaffold.
- 7.0.2 (registry latest, per the proposal) **also** passes the same scaffold. I tried it with `npm install --no-save` and ran `npm run build`, then restored 5.9.3.
- **Why 5.9.3 anyway:** this scaffold imports no Automerge or CodeMirror types. A pass says almost nothing about decision #12 ("newest TS that passes the spike"). The spike is S3, so **S3 must re-run `tsc --noEmit` with TS 7.0.2 against real Automerge 3.5.0 and CM6 types** and bump the pin only if that passes.

### SQLCipher

- `rusqlite 0.43.0` with `bundled-sqlcipher-vendored-openssl` **resolved and compiled on this Mac on the first try** (`sqlcipher-src 4.20.0`, `openssl-src 300.6.1`, `libsqlite3-sys 0.40.0`). No fallback to `bundled` was needed, so **there is no unencrypted path in this build**.
- `open()` additionally fails closed with `StoreError::NotSqlcipher` if `PRAGMA cipher_version` is empty, so a future feature-flag slip cannot silently produce a plaintext file.
- `encrypted_at_rest` checks the canary against the main file and the `-wal` file, checks the file lacks the `SQLite format 3` header, and checks a different 32-byte key gets `StoreError::BadKey`. It also checks the right key still opens the file.
- The key is SQLCipher's raw-key form (`x'<64 hex>'`), which skips the passphrase KDF. The hex string lives in a `Zeroizing<String>`, and `Key` is `ZeroizeOnDrop` with a redacted `Debug`.
- The first build is slow because it compiles OpenSSL. Later builds are incremental.

### Changes from `docs/PROPOSAL.md`

1. **`enqueue` returns `oneshot::Receiver<Result<DurableAck, StoreError>>`**, not `Receiver<DurableAck>`. A job that fails and rolls back needs to tell its caller why. With a bare `DurableAck`, a failure would be indistinguishable from a dead writer thread. The ack-only-after-commit guarantee is unchanged.
2. **`tokio` appears as a dependency** (`default-features = false, features = ["sync"]`). It is used only for `oneshot`. No runtime, I/O or net features are enabled. Tests use `Receiver::blocking_recv`, so they need no async runtime.
3. **`ack.commit_seq()`** is an addition: a strictly increasing 1-based counter. The "100 writes ack in order" test uses it.
4. **`nodes` helpers live in `store/events.rs`** (`insert_node`). The PROPOSAL §1 file list has no `nodes.rs`. S4/S5 can split it out.
5. **Legacy code removed.** The old `src/*.ts` and `src-tauri/src/{journal,vaults}.rs` are deleted from the working tree. They are recoverable from commit `8f21726`, and nothing migrates (per the proposal). The legacy `chacha20poly1305`, `argon2` and `base64` dependencies are gone.
6. **`tsconfig.node.json` removed.** It needed `@types/node`, which nothing else wants. `vite.config.ts` is now covered by the main `tsconfig.json`.
7. **`tauri.conf.json`** now sets `app.security.csp` and `devCsp` with `'wasm-unsafe-eval'`, and `withGlobalTauri` is `false`. The capability file lists only `core:default` and `allow-schema-version`; there is no `sql:*` permission.
8. Added two convenience scripts, `rust-tree` and `rust-check-desktop`.

### Deliberately not done in S1

- No identity or keychain code (S2). `Key` is built from raw bytes by the caller. The OS-keychain adapter must arrive as a trait impl that produces a `Key`. No code path reachable from `cargo test` references a keychain.
- `src/commands/` has one command, `schema_version`, with an `// S5` marker. Real append/load commands are not written yet.
- The write queue runs one transaction per job. Group commit under `synchronous=FULL` is a possible later optimisation. It is not needed for correctness.
- `README.md` still describes the legacy app.

### Notes for later slices

- **S3 (WASM):** `vite.config.ts` has a TODO only. In the Vitest **node** environment, `import wasmUrl from "…/automerge.wasm?url"` will not give a fetchable URL. The node-side spike should read the `.wasm` bytes with `fs` and hand them to `initializeWasm`. The browser and Tauri path uses the `?url` import. The CSP already allows `'wasm-unsafe-eval'`.
- **S3:** `package.json` pins `@automerge/automerge` 3.5.0 and `@codemirror/state` and `@codemirror/view` exactly. Check `npm ls @codemirror/state` for a duplicate after the vendored binding lands.
- **S5:** the badge's `StorageState` type only has `{ kind: "memory" }`. Adding a durable state must be paired with a branded `DurableAck` that only `storage/tauri.ts` can construct. `statusLabel` is the single place to change.
- **S5:** SQLite is single-writer by design. Reads for `load_doc` should use a separate read connection (opened with the same `Key`). `queue_acks_after_commit` already demonstrates WAL readers seeing only committed rows.
