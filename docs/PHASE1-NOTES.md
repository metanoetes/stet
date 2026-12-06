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

## S2 — silent identity (keys, seal, keychain port, identity service)

### Exit-criteria commands (run on the final tree)

| Command | Exit | Evidence |
|---|---|---|
| `cargo test --manifest-path src-tauri/Cargo.toml` | 0 | 25 unit tests + 1 `compile_fail` doctest passed. The 10 S1 tests are among them, unchanged |
| `cargo check --manifest-path src-tauri/Cargo.toml --features desktop` | 0 | no warnings; `KeyringStore` and the command stub compile |
| `cargo tree --manifest-path src-tauri/Cargo.toml -e normal,dev -i keyring` | non-zero (error) | "package ID specification `keyring` did not match any packages": the crate is **not in the default (test) build graph**. I ran it piped to `head`, so I did not capture the numeric code |
| `cargo tree … --features desktop -e normal -i keyring` | 0 | `keyring v4.2.0` present only under `desktop` (also piped; it printed the tree) |
| `rg`/Grep for `KeyringStore` in `src-tauri/src` | n/a | hits only in `src/keychain.rs` (definition + doc comment) |

(`cargo test` and `cargo check` were run with no pipe or redirect and the tool reported success, i.e. exit 0. The failing `cargo tree` is the intended outcome, not a problem.)

New tests (all pass, no `desktop` feature): `keys::nip06_vector_0`, `keys::agent_derivation_deterministic`, `keys::mnemonic_roundtrip_and_validation`, `keys::account_debug_never_shows_the_secret`, `seal::roundtrip_and_aad_binding`, `identity::silent_first_run_creates_exactly_two_keys`, `identity::second_run_adds_no_rows`, `identity::seed_mismatch_is_an_error`, `identity::no_plaintext_secret_in_db`, `identity::export_roundtrips_to_the_same_human_key`, plus extras `identity::an_orphaned_kek_is_reused_not_overwritten`, `identity::sealed_column_is_not_the_entropy`, `identity::identity_and_errors_carry_no_secrets`, `keychain::keychain_is_only_reachable_from_the_runtime`, `keychain::ephemeral_store_roundtrips_and_reports_absence`.

`nip06_vector_0` reproduces the published NIP-06 vector (`leader monkey … bean` → `17162c92…cd917`) through the same `seed_from_mnemonic` and `human_key` functions the app uses. Its secret also round-trips through `secp256k1::Keypair::from_secret_bytes` to the same x-only key, so the key type can do BIP-340.

### Guardrail G2: how it is enforced

- `KeyringStore` is **never instantiated by any test**, and in the default build it does not exist. `keyring` is an *optional* dependency behind a new `keychain` feature that only `desktop` turns on, so `cargo test` does not compile or link the crate (the `cargo tree` row above).
- `EphemeralStore` is `#[cfg(test)]` only. A non-test build cannot name it. Every identity test uses it.
- `keychain::keychain_is_only_reachable_from_the_runtime` walks `src/**/*.rs` and fails if any file other than `keychain.rs` calls the `keyring` crate, or if any file other than `keychain.rs`, `desktop.rs` or `commands/**` names the real adapter. I confirmed it bites: a probe file naming the adapter made it fail with `G2 violation`, then I deleted the probe. **S5 note:** constructing `KeyringStore` in `desktop.rs` or `commands/` is already allowed; anywhere else needs a deliberate edit to that allowlist.

### Crates that fought, and how

1. **bip32's `secp256k1` feature is the k256 backend, not the C library.** In bip32 0.6.0, `secp256k1 = ["k256"]`; the libsecp256k1 backend is the feature `secp256k1-ffi`. The brief's `features = ["secp256k1"]` would have silently given k256 keys. I used **`secp256k1-ffi`**, so derivation runs on `secp256k1::SecretKey` (the type that signs BIP-340), and **no fallback to k256 was needed**. The NIP-06 path is unchanged and the vector matches.
2. `bip39` needs its `zeroize` feature for `Mnemonic` to wipe itself on drop; `chacha20poly1305` got `zeroize` too. Both added to `Cargo.toml`.
3. The `secp256k1 0.33` API renamed things: `to_secret_bytes`, `from_secret_bytes`, `XOnlyPublicKey::to_byte_array` (`serialize` is deprecated). Used the new names.

### Zeroizing limitations (stated, not hidden)

- `bip39 3.0.0` exposes `to_seed` and `to_entropy_array` as by-value fixed arrays. We copy into `Zeroizing<[u8; _]>` and wipe the temporaries we hold, but cannot chase stack copies inside the callee.
- `bip32 0.6.0` with the `secp256k1-ffi` backend keeps the intermediate keys (`m`, `m/44'`, …) as `secp256k1::SecretKey`, which has **no wipe-on-drop** (only a manual `non_secure_erase`, unreachable through bip32's API). The k256 backend would wipe them. This is the price of using the C key type. The final account secret we return **is** `Zeroizing`; the intermediates are not. If this matters more than the key type, switching to `bip32`'s `secp256k1` (k256) feature is a two-line change and gives identical keys.
- Mnemonic strings: `mnemonic_from_entropy` writes into one pre-sized `Zeroizing<String>`, so there is no reallocation and no stray copy. `export_mnemonic` returns it directly. `bip39`'s `Display` formats into that buffer; I know of no other `String` made.
- `KeyStore::load_kek` returns a plain `Vec<u8>` (the trait signature in the brief). Every caller wraps it in `Zeroizing` immediately; the trait itself cannot enforce that.

### Decisions and deviations (please read)

1. **`ensure_identity(conn, ks, now_ms)` takes a third argument.** The brief had two. `core/**` is clock-free per DECISIONS, and `keys.created_ms` needs a time, so the caller passes it. S3/S5 pass `now_ms` from wherever they already read the clock.
2. **`core/mod.rs` "no rng" amended** as approved, but to name **three** exceptions, not two: `keys::new_entropy()`, the nonce inside `seal::seal`, and `seal::Key32::random()` (the KEK, which `identity` needs and the brief did not list).
3. **Existing KEK is reused, not overwritten** (approved). After storing or reusing it, `create` reads it back from the keychain and refuses (`KekNotPersisted`) if it did not stick, so we never commit a seed we could not reopen. A malformed existing item is a hard error (`KekMalformed`).
4. **`verify` is stricter than the brief.** On every later call it re-derives *every* row in `keys` (not just accounts 0 and 1) and requires an exact match. A tampered human row fails earlier, as `Seal(Open)`, because the human pubkey is the AAD. A tampered agent row fails as `KeyMismatch`. Neither path writes anything; a missing KEK writes nothing either (no second seed is ever minted next to an existing one).
5. **`seed_from_mnemonic` accepts any valid BIP39 length** (the NIP-06 vector is 12 words). `entropy_from_mnemonic` (the recovery path) accepts only 24 words, since the app only ever mints 24.
6. **`keys.label` for the human row is `''`**; the agent row's label is `"default agent"`.
7. **Tests are `include!`d** (`keys_tests.rs`, `seal_tests.rs`, `identity_tests.rs`, `keychain_tests.rs`) to match S1, so names read `core::keys::nip06_vector_0` etc.
8. **`no_plaintext_secret_in_db` is a weaker check than it looks on its own.** The file is SQLCipher-encrypted, so "the entropy is not in the raw bytes" would pass even if the seed were stored in the clear. So the test *also* scans every value of `key_seed` and `keys` as the keyed connection sees them, and has scanner controls (it must find `stet.seed.v1` and a pubkey). That decrypted-view scan is the real guard against a plaintext seed column.

### Command stub

`commands::export_recovery_phrase` is a `#[tauri::command]` that only returns `Err("not wired yet (S5)")`. It is marked `// S5: wire to Settings only (G1)` and is **not** in `desktop.rs`'s `invoke_handler`, so the webview cannot call it. There is no first-launch UI, modal, prompt or React code.

### Notes for later slices

- **S3/S4:** `core::identity::ensure_identity(&mut Connection, &dyn KeyStore, now_ms) -> Identity { human_pubkey, agent_pubkey }` is the entry point. It writes, so call it before the write queue starts or on the writer thread. Use `human_pubkey` for `am_changes.author` and `l1_events.actor_pubkey`; `agent_pubkey` for `proposals.agent_pubkey`. Tests pass `EphemeralStore`.
- **S5:** the runtime builds `KeyringStore::new()` (feature `keychain`, on under `desktop`), and builds the SQLCipher `store::Key` from a **separate** keychain reference. S2 deliberately did not bind the two. `keychain::SEED_KEK_REF` is `"stet.seed.v1"`; pick a different reference for the DB key (e.g. `"stet.db.v1"`). Note the chicken-and-egg: the seed lives *inside* the encrypted DB, so the DB key cannot be derived from the seed.
- **S5:** `KeyringStore` has never run against the real macOS Keychain in this repo. First real use will raise the OS prompt once; that path is untested by design.
- **Signing (later):** `keys::nip06_account` returns the 32-byte secret in a `Zeroizing`. `secp256k1::Keypair::from_secret_bytes(*acct.secret)` gives the BIP-340 signer (proved in `nip06_vector_0`). Derive, sign, drop.
- `src/store/tests.rs:99` still has an unused `mut` warning from S1; left alone because S2 does not touch the store.
