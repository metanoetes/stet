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

## S3 — Automerge layer (WASM boot, schema, CM binding, attribution, spike)

`src-tauri/` was not touched.

### Exit-criteria commands (run on the final tree, no pipe, so the tool's success is the exit code)

| Command | Exit | Evidence |
|---|---|---|
| `npm test` | 0 | Vitest 5.1.2: 4 files, **54 passed, 1 skipped**. The 2 S1 `statusLabel` tests are among them |
| `npm run build` | 0 | `tsc --noEmit` (TypeScript **7.0.2**) clean, then Vite 8.4.1 built `dist/` |
| `npm ls @automerge/automerge @codemirror/state @codemirror/view` | 0 | exactly one version of each (below) |
| `npx tsc --noEmit` on TS 5.9.3, before the bump | 0 | no output |
| `npx tsc --noEmit` on TS 7.0.2 (`npm install --no-save`) | 0 | no output |
| same, with a planted probe file | 1 | 3 errors that name the real types (below), so the pass is not vacuous |
| `npm run build` with `ensureReady` temporarily imported from `main.tsx`, then reverted | 0 | emitted `dist/assets/automerge-*.wasm` (3.6 MB) as a separate asset; no plugin, no top-level await |

`npm ls` output:

```
stet@0.1.0
├── @automerge/automerge@3.5.0
├── @codemirror/state@6.7.6
├─┬ @codemirror/view@6.44.2
│ └── @codemirror/state@6.7.6 deduped
└─┬ codemirror@6.0.2
  ├── (autocomplete, commands, language, lint, search: each @codemirror/state@6.7.6 and view@6.44.2 deduped)
  ├── @codemirror/state@6.7.6 deduped
  └── @codemirror/view@6.44.2 deduped
```

`@automerge/automerge-codemirror` is not installed, so the two-copies hazard is absent by construction.

### TypeScript pin: bumped 5.9.3 → **7.0.2**

Decision #12's condition ("newest TS that passes the spike") is met. 7.0.2 passes `tsc --noEmit` against the real Automerge 3.5.0 and CM6 types, with the S3 code and tests in the project. To prove it type-checks and is not skipping `node_modules` types, I planted a file with `const heads: number = A.getHeads(A.init())` and `const st: string = EditorState.create(...)`. It failed with:

```
zz_probe.ts(3,14): error TS2322: Type 'string' is not assignable to type 'number'.
zz_probe.ts(4,14): error TS2322: Type 'Heads' is not assignable to type 'number'.
zz_probe.ts(5,14): error TS2322: Type 'EditorState' is not assignable to type 'string'.
```

`Heads` and `EditorState` come from Automerge and `@codemirror/state`. The probe is deleted. `package.json` now pins `7.0.2` and `package-lock.json` grew by about 370 lines: TS 7 ships per-platform native packages as optional dependencies (`@typescript/typescript-darwin-arm64`, etc.). Only the host one installs. `tsconfig.json` needed no change.

### Provenance: the binding is NOT a verbatim vendor (read this)

Decision #1 / the brief asked for a vendor of `@automerge/automerge-codemirror@0.2.0` with its MIT header. **I could not read its source**, and I did not fake the header.

- `npm pack` worked and the tarball is at `node_modules/.cache/amcm-pack/automerge-automerge-codemirror-0.2.0.tgz` (git-ignored; I used that instead of `/tmp` because `mkdir /tmp/…` needed an approval I could not get). The package is **not** in `package.json` or `node_modules/@automerge`.
- Unpacking it needed `tar` or `node` running a script. Both were refused as "requires approval", even though `Bash(node:*)` is allowlisted. A web-fetch agent for the same files from unpkg was permission-denied too. I did not route around either denial.
- So `src/automerge/cmBinding.ts` is an **original implementation of the same role**, written without reading 0.2.0. Its header says so. It meets the brief's three functional requirements (slim import, `onChange` inside the change, no duplicate instance) and is covered by tests and a fuzz, but nobody has diffed it against upstream.
- **To finish the vendoring step (human, ~2 minutes):** run `node node_modules/.cache/amcm-pack/untar.mjs node_modules/.cache/amcm-pack/automerge-automerge-codemirror-0.2.0.tgz node_modules/.cache/amcm-pack/x`, read `x/package/dist/{plugin,amToCodemirror,codeMirrorToAm}.js`, and either copy any code worth keeping into `cmBinding.ts` under the upstream MIT header plus "vendored 2026-12-06 from @automerge/automerge-codemirror@0.2.0; see docs/PROPOSAL.md §4.1", or record that nothing was copied. The fuzz will still gate whichever you pick.

### Spike verdicts

| # | Premise | Verdict |
|---|---|---|
| 1 | `author` accepts a 64-hex pubkey | **PASS.** `init({author})` → `getAuthor` returns it; `getChangesMetaSince` carries it on every change; it survives `save`/`load` (history authors come from the bytes, not the loader's `author`). Shape report below |
| 2 | `getCursor` inside `change()` survives a concurrent peer | **PASS** for insert-before, insert-after and delete-around: same character on both merged peers. **Delete-across the witness: identity is lost**, as PROPOSAL §3 assumed: with `move:"after"` the cursor resolves to index 2 (the deletion point), with `move:"before"` to index 1 (the previous character). Deleted-vs-merged must be classified at edit time, as decision #2 says. Anchors minted by two peers under distinct ids never conflict |
| 3 | `ai` mark survives a merge | **PASS.** `expand:"none"`: a peer insert strictly inside [10,20) is covered (`[12,24)` = `"ABCDE<<FGHIJ"` after outside inserts at both ends); inserts exactly at either edge are not; a **concurrent** insert into a not-yet-marked range is covered once merged (`[10,22)`); both peers resolve identical spans. **But** the PROPOSAL's `{proposal, modified}` object value is **rejected by the runtime** (`Invalid mark value`); mark values are scalars only |
| 4 | `save`/`load` round trip | **PASS.** body, anchors (cursor strings), marks, heads, `equals`, and every change's `hash:author` identical; cursors still resolve to the same character after reload |
| 5 | Two peers converge | **PASS.** Different paragraphs, concurrent: `equals`, equal heads, body `"para ONE\n\npara two\n\npara 3"` on both |
| 6 | `assertNoAgentAuthors` bites | **PASS.** Human-only history (incl. a merged second human): no throw. A change authored by a non-human key: throws naming the change hash and the author. **No author at all also throws** (fail closed). An empty allowed set throws (no vacuous pass) |
| 7 | Vendored binding round-trips | **PASS for the sync logic, heads-off** (`EditorState` through a `CmPort`). Byte-identical round trip incl. `é`, `日本語`, `𝒳`; multi-change transactions; `onChange` in the same change: edit + hook-written anchor = **exactly one** change (count +1, not +2), and the cursor taken inside resolves against the post-edit text; a throwing hook aborts the change. 8-seed × 250-step fuzz of interleaved local and remote edits holds `CM text == body` throughout. **The real `attach(ref, view)` wiring is an explicit `it.skip`**: no DOM exists in this repo (no jsdom/happy-dom). `attach` is `appendConfig(updateListener → Sync.onTransaction)` plus `new Sync`; only that one line is unexercised |

Other verdicts:

- **Mutation check on the fuzz:** forcing the "no pending remote" branch (always `A.change`, never `changeAt`) made 9 tests fail (the targeted one and all 8 seeds). So the fuzz does exercise the pending-remote path.
- **WASM boot:** `ensureReady()` is idempotent and single-flight; a failure names the source (`file …` or `url …`) and may be retried. A test scans `src/` and fails if anything other than `init.ts` calls `initializeWasm`, or imports the non-slim `@automerge/automerge`. **Not run:** the browser path in a real webview. I proved only that Vite emits the asset and builds.
- **CSPRNG:** `globalThis.crypto.getRandomValues` (Node 24.18 here; no `node:crypto` fallback was needed, and Tauri's webview has it).

### What `author` accepts (measured, `AUTHOR-SHAPES` in the test output)

| input | result |
|---|---|
| 64-hex lowercase | accepted, returned as given |
| 64-hex UPPERCASE | accepted, **stored and returned lowercase** (Automerge normalises) |
| 66-hex, 2-hex | accepted (any **even-length** hex) |
| `""` | accepted, and the change reads `author === ""`, which is **different from `null`** |
| odd-length hex (`"abc"`), `npub1…`, non-ASCII | **rejected** at `init`: `could not parse Actor ID as a hex string: Invalid author` |

So the field is "an arbitrary-length hex blob", not "a 32-byte key". Nothing in Automerge enforces 32 bytes. It is also unsigned: two replicas can both claim the same `author` (tested). That is decision #7 (stamp-only), but note that `assertNoAgentAuthors` therefore proves "no change **claims** an agent key", not "no agent wrote it". `am_changes.author BLOB CHECK (length = 32)` is the only length check on the path, so S4/S5 must hex-decode and validate there, and must lower-case before comparing.

### Findings that change PROPOSAL §3

1. **Mark values are scalars.** `{proposal, modified}` does not exist. `markAi` writes `"ai" = <opaque proposal id string>`. If Phase 4 needs `modified`, use a second mark (`ai_modified = true`) over the same range, or encode it in the id. Not decided here.
2. **Surrogate pairs.** Automerge text is indexed in UTF-16 units, but an index between the two halves of a pair **snaps** (`splice(…, 2, 1)` on `"a𝒳b"` deletes `"b"`; `splice(…, 1, 1)` deletes the whole `𝒳`). CM's own commands never split a pair. `cmBinding` therefore refuses, **before** touching the doc, any transaction whose range splits a pair or whose inserted text has a lone surrogate. This is loud on purpose. Any other S4 code that computes positions (the paragraph splitter, the node reconciler) must use code-point-safe indexes.
3. **`changeAt` is required, not optional.** If a remote merge lands in `ref.doc` and the user types before `pull()`, the CM index refers to the *old* text. The binding applies the edit with `changeAt(doc, synced, …)` so the splice lands where the user meant. The mutation check above shows what breaks otherwise.
4. **`put` on `body` is a hazard.** Assigning `d.body = "…"` replaces the text object and yields a `put` patch, not splices. `pull()` detects it and does a full resync. S4 must still never assign `body`.

### Deviations from the brief and PROPOSAL

- **`attach(ref, view, opts)`, not `attach(doc, view, opts)`.** An Automerge doc is an immutable value and every change yields a new one, so the first argument is a box, `DocRef = { doc }`. `attach` returns `{ sync, pull, detach }`. `pull()` is explicit (S4's session calls it after merging remote changes); nothing subscribes.
- **`onChange(d, patches, tr)` has a third argument**, the CM `Transaction`, so S4 can read `tr.startState` for the pre-edit paragraph map. `d` is the mutable doc with the edit already applied. `patches` are `del`/`splice` in post-edit coordinates.
- **The sync logic is a class, `Sync`, over a `CmPort`** (`state` + `dispatch`), with `attach` as a thin wrapper. That is what makes test 7 heads-off.
- **`detach()` is a flag.** The `updateListener` stays installed and no-ops. A `Compartment` is the real removal; not needed yet.
- **`initDoc(docId, { author? })`** has an optional second argument (not in the brief), so the session can stamp the human key from the first change.
- **Files:** attribution is split into `invariant.ts` (`assertNoAgentAuthors`) and `marks.ts` (`agentMarkId`, `markAi`, `aiSpans`). `src/automerge/node-fs.d.ts` declares the tiny `node:fs` surface used by `init.ts` and one test, because `@types/node` is deliberately not a dependency (S1 note 6). `src/automerge/testkit.ts` is test-only.
- **`mintNodeId`**: `n_` + 12 chars of `a-z2-7`; `byte & 31` is unbiased over 32 symbols. It satisfies the SQLite `nodes.node_id` CHECK (length 14, `GLOB 'n_[0-9a-z]*'`).

### Files created / changed

Created: `src/automerge/{init,cmBinding,testkit}.ts`, `src/automerge/node-fs.d.ts`, `src/automerge/{init,spike,cmBinding}.test.ts`, `src/core/schema/doc.ts`, `src/core/attribution/{invariant,marks}.ts`. Changed: `package.json` and `package-lock.json` (TS pin), `vite.config.ts` (stale TODO comment). Nothing committed.

### Notes for S4

- **Own the box.** `session.ts` holds one `DocRef`; remote merge = `ref.doc = A.merge(ref.doc, A.clone(remote)); sync.pull()`. Always `A.clone` the argument (merge freezes both sides). Make the session the only writer of `ref.doc`.
- **Anchor writes go in `onChange`**, using `d` (post-edit) and `tr.startState` (pre-edit). Classify deleted vs merged there from the pre-edit paragraph map; cursor identity cannot tell you afterwards (verdict 2).
- **Cursors in anchors** are stored as `ImmutableString`. `getCursorPosition` works on any merged copy and after save/load. `move:"after"` is the default; a deleted witness lands on the next surviving character.
- **Mark `modified` is open** (finding 1). Do not write the object form.
- **Validate author on ingest** (length 64 hex, lower-case) before it reaches `am_changes.author`; Automerge will not.
- **`ensureReady()` before any Automerge call**, from the vault-open sequence. Nothing else may call `initializeWasm`.
- **A real-view test is still owed.** Either add a DOM environment for one test file, or cover `attach` in the Tauri e2e (`tests/e2e/relaunch`). Until then the updateListener line is unexercised.
- **Anchor reconciliation is not written.** `resolveAnchors` / `reconcileAnchors` (PROPOSAL §3) are S4. The fuzz here is only text sync, not paragraph identity.

## S4 — anchor identity and the editor shell

`src-tauri/` was not touched. Nothing is committed.

### Exit-criteria commands (final tree, no pipe, so the tool's success is the exit code)

| Command | Exit | Evidence |
|---|---|---|
| `npm test` | 0 | Vitest 5.1.2: **15 files, 168 tests passed, 0 skipped** (S3 ended at 54 passed + 1 skipped). The 2 S1 `statusLabel` tests and all S3 tests are among them. **An earlier version of this row said 14 files / 155 tests; on the orchestrator's machine one of those files, `src/editor/lineage.test.ts`, failed to load ("Cannot bundle Node.js built-in `node:sqlite`") so its tests never ran there. See "Test split" below. On mine it had loaded.** |
| `npm run build` | 0 | re-run after the split; `tsc --noEmit` clean, Vite built `dist/` |
| `npm exec tsc -- --noEmit` | 0 | no output; TypeScript 7.0.2 pin unchanged |
| `npm run build` | 0 | `tsc --noEmit` clean on TypeScript **7.0.2** (unchanged pin), then Vite 8.4.1 built `dist/` (wasm still a separate 3.6 MB asset) |
| Grep `setTimeout\|requestIdleCallback` over `src/editor` and `src/core` | no matches | the anchor write path has no timer, no idle callback, no `await`. (The only hit in all of `src/` is a 20 ms poll loop in the test `src/app/app.test.ts`, waiting for WASM boot.) |
| `npm ls @codemirror/state @codemirror/view @automerge/automerge` | one version each | state 6.7.6, view 6.44.2, automerge 3.5.0; everything else `deduped` |
| fuzz in the run | not `.skip` | `FUZZ seed=20261206 …` printed on every run (below) |

Packages added (exact pins): `@codemirror/lang-markdown` 6.5.3, `@codemirror/language` 6.13.1, `@codemirror/commands` 6.11.2, `@lezer/highlight` 1.2.5 (the last three were only transitive before; the editor imports them directly), and dev `jsdom` 31.0.1.

### Verdicts the five `classify` cases actually produced

Pre-text `"alpha beta\n\ngamma\n\ndelta"` (paragraphs a, b, c). Asserted in `classify.test.ts`, not eyeballed.

| Edit | Per-paragraph verdicts | Notes |
|---|---|---|
| type `X` inside `a` | `kept:a  kept:b  kept:c` | nothing born, nothing ended, no witness refresh |
| Enter (`"\n\n"`) after `alpha` | `split:a  kept:b  kept:c` | one fresh block, `parent = a`; `a` keeps the head |
| **Backspace at the start of `b`** (delete the `\n` before it) | `kept:a  merged:b>a  kept:c` | **never `deleted`**; also true for deleting either of the two separator newlines |
| **select all of `b`, Delete** | `kept:a  deleted:b  kept:c` | **never `merged`**; same for every way of taking the separators with it (`[12,19)`, `[10,17)`, `[11,18)`), for the first and last paragraph, and for select-all |
| paste over a selected `b` | `kept:a  kept:b(rewrite)  kept:c` | `b` keeps its id, witness refreshed (its old witness character died) |
| type over a selected `c` | `…  kept:c(rewrite)` | same rule |

The delete/merge pair is also the first thing the mutation checks below break. Two cases that look like they should be `deleted` and are not: deleting `b` **and both separators** (`[10,19)`) gives `deleted:b, merged:c>a`, because `a` and `c` really did end up in one block; and a selection from mid-`a` to mid-`b` gives `merged:b>a` (the surviving half of `b` joined `a`).

### Lineage walk (the Ghost View contract), through the real editor and the real `nodes` table

**Test split (why there are two lineage files).** Vite 8's *client* environment cannot resolve Node built-ins, and the editor test needs jsdom (a client environment). So the contract is hosted in two files that import neither each other nor, in the jsdom one, anything from `node:*`:

| File | Env | Drives | Proves | Cannot prove |
|---|---|---|---|---|
| `src/editor/lineage.test.ts` (5 tests) | jsdom | a real `EditorView` + real Automerge doc, rows asserted **in memory** (`nodeRows`, `origin`, `carriers`, via `NodeLedger`) | one Automerge change per Enter (`+1`, and that change alone replayed onto the pre-split doc yields text **and** `parent`); Backspace → `merged`, select-delete → `deleted`; the walk for both halves; cut/paste → `move` | that SQLite accepts the rows |
| `src/core/nodes/lineage-db.test.ts` (13 tests) | node | the **pure** planner (`PureEditor`: the same `planTransition` the editor runs, ops applied to a plain anchor map) into the real `0001_init.sql` on in-memory `node:sqlite` | FKs and both CHECKs accept the split → merge → delete → cut/paste rows; 6 malformed rows are rejected (merged without target, target without merged, kind without tx, tx without kind, dangling `parent_id`/`merged_into`, bad `born_kind`/id shape); the same three contract properties on rows read **back from SQLite**; a control that strips `parent_id` | exactly-one-Automerge-change (there is no Automerge here: "same change" is, in this file, "same `planTransition` call"); that a *keypress* produces these ops |

All three contract properties (parent written with the split; delete is `deleted`, never `merged`; walk non-empty for both halves) are asserted in **both** files. The one property that is now proven only in jsdom is the one-change-per-edit count; the one proven only in node is the SQLite constraint acceptance. No test was deleted or weakened: the 5 editor tests keep every behavioural assertion, and the SQLite assertions moved to the new file (and grew from 0 negative tests to 6). `rg "node:" src` now hits only `init.ts` (dynamic `@vite-ignore`, which every jsdom test already loaded before), `init.test.ts` (node env) and `lineage-db.test.ts` (node env).

Shared helpers moved out of the jsdom file into `src/core/nodes/testutil.ts` (`NodeLedger`, `PureEditor`; plain TypeScript, no Node, no DOM). `NodeLedger` also emits parents before children, which closes the dependency-order hazard in "What S5 must know" below for the deriver sketch (S5 still has to do it for real). `node-sqlite.d.ts` moved with the test to `src/core/nodes/`.

I could not reproduce the failure: on my machine the jsdom file loaded and passed (static `import { readFileSync } from "node:fs"` plus a dynamic `node:sqlite`). The change is therefore verified by design (no `node:*` import is left in any jsdom test) and by the three commands re-run on the split tree, not by seeing the original error disappear.

The earlier SQLite-in-jsdom text, for the record: `lineage.test.ts` used to apply the real `src-tauri/migrations/0001_init.sql` to an in-memory SQLite (`node:sqlite`) and play the deriver's role: INSERT the node at birth, UPDATE `end_*` when the anchor ends. The schema's FKs and both CHECKs (`end_kind IS NULL = end_tx IS NULL`, `merged ⇔ merged_into`) accepted every row. That part now runs in `lineage-db.test.ts`.

Doc `"alpha beta\n\nomega"`; P = `alpha beta`, O = `omega`. `origin` walks `parent_id` (where the text came FROM); `carriers` walks `merged_into` and split/move children to LIVE nodes (where it went TO).

| Step | text | origin(P) | origin(T) | carriers(P) | carriers(T) |
|---|---|---|---|---|---|
| Enter after `alpha` | `alpha⏎⏎ beta⏎⏎omega` | `[P]` | **`[T, P]`** | **`[P, T]`** | `[T]` |
| Backspace at the tail | `alpha⏎ beta⏎⏎omega` (T `merged_into` P) | `[P]` | `[T, P]` | `[P]` | **`[P]`** |
| delete `omega` | `alpha⏎ beta⏎⏎` (O `deleted`) | `[P]` | `[T, P]` | `[P]` | `[P]`; `carriers(O) = []` (honest: that text is gone) |

Non-empty for both halves at every step. The control test strips `parent_id` from the same rows: `origin(T)` collapses to `[T]` and `carriers(P)` to `[P]`, i.e. the tail has no way back to the pre-split history. That is the blank-Ghost-View failure the contract test exists to catch. A fourth test shows cut-and-paste: cut `beta` → `end_kind='deleted'`; paste it at the end within TTL → a new node `born_kind='move', parent_id=<cut node>`; `carriers(<cut node>) = [<moved node>]`.

`split_writes_parent_in_the_same_change`: Enter produced exactly **one** new Automerge change (`+1`, not `+2`). Applying that one change alone to the pre-split document yields the new text AND `anchors[tail] = { born:'split', parent:<source>, at:<cursor on the tail's first character> }`, so the two cannot be separated by sync or by a crash.

### Fuzz

`src/editor/fuzz.test.ts`, real sessions over real Automerge docs, deterministic. Seed **20261206** (override: `STET_FUZZ_SEED`, printed every run; a failure prints `seed`, peer count, step, op and the text).

- **1000 operations over 1, 2 and 3 peers** (250 / 350 / 400): 282 insert, 150 delete, 138 split, 86 paste, 74 cut, 60 paste-the-last-cut, 66 replace, 102 sync, 42 merge-without-pull (so the next local edit goes through `changeAt`). **Wall time 1.1 s**, well under the 20 s budget, so no reduction to 300 ops was needed.
- After every op, for every peer not holding unpulled remote changes (802 checks; 162 skipped because the peer had merged but not pulled): CM text == `doc.body`; StateField `[id,start,end]` == `resolveAnchors(doc)`; no anomalies. After a **local** edit it also requires the document to be already settled: nothing to merge, repair, orphan or re-point. That last part is the real claim: the edit-time plan leaves no work for a reconcile.
- End of run: peers sync to a fixpoint; texts equal, **paragraph ids equal on every peer**, `assertNoAgentAuthors` holds.
- Sweep: 12 more seeds × 250 ops (3000 ops, 2.7 s). I also ran 60 seeds × 250 (15 000 ops, 15 s) once while developing: no invariant failure; it only hit Vitest's 5 s per-test default, so the committed sweep is 12.
- `src/core/nodes/fuzz.test.ts` is the cheap one, plain Vitest, no Automerge, no CM: it simulates a CRDT's character identity **including tombstones** (insert lands before the tombstones that follow, as measured) and checks `plan.paras` against `resolveAnchors` over the anchors alone, 12 seeds × 400 edits (kept 5967, deleted 921, merged 215, split 433, rewrite 262, witness-refresh 775, born init/split/paste/move 526/456/117/5; the test fails if any kind is never seen).
- **Mutations I ran to check the fuzz bites** (each reverted, `git diff` clean afterwards): dropping the witness refresh → 3 unit tests and the core-fuzz seeds fail; turning every `deleted` into `merged` → 10+ unit tests, the core-fuzz coverage test, and `lineage::merge_writes_merged_into` fail; never writing `merged` ends → the editor fuzz fails at step 10 with "unsettled merge after a local edit"; removing the `updateListener` call in `attach` → the unskipped S3 test fails, plus 10+ editor/lineage tests (I read the first ten failures, not a total).

### Per-keystroke cost

Classification re-splits the post-edit text, so it is O(document) per keystroke. Measured (`perf.test.ts`, 1000 paragraphs, 84 888 chars): type a character 2.3 ms, Enter 2.9 ms, delete across a boundary 0.6 ms. Fine for a chapter. A 10× longer document will want an incremental splitter, not before.

### What S3's verdicts changed (and where I followed them instead of the brief)

1. **`attach(ref, view)` takes a box, and `createEditor({ parent, doc, binding })` follows suit**: `doc` is a `DocRef`, `binding` defaults to the vendored `attach` and exists so a test can wrap it.
2. **Anchors are ImmutableStrings**, never marks, so verdict 1 (scalar marks only) does not touch them. `Anchor.end` is a map of two ImmutableStrings (`kind`, `into`), which Automerge accepts as a map value.
3. **Verdict 2 (delete-across-the-witness loses identity) is the design**: classification runs inside `onChange` from the pre-edit map, and `end` is written then. Reconcile (load / remote merge) can only see state, so it writes `merged` for a multi-witness block and `deleted` for a live anchor whose witness is in no block. Those two state-derived verdicts are weaker than the edit-time ones (see limits).
4. **`resolveAnchors` takes resolved witnesses, not a doc**: `resolveAnchors(text, [{id, pos, alive}])`, not PROPOSAL §3's `(text, resolvedIndices, anchors)`. Resolving a cursor needs the WASM, and the brief wants `core/**` fuzzable in plain Vitest. `alive` is new (below).
5. **Surrogate pairs (finding 2)**: all positions are UTF-16 units; the fuzzes snap to pair-safe indexes exactly as S3's did and include `𝒳`. The binding's refusal is unchanged.
6. **`body` is never assigned**; nothing in `src/editor` or `src/core/nodes` writes it except through `A.splice` in the binding.
7. **The S3 skip is gone**: `cmBinding.test.ts` 7e now runs a real `EditorView` (docblock `// @vitest-environment jsdom` on that file only; the pure tests stay on the node environment).
8. **Edits to S3 files** (none touch the binding's logic; `cmBinding.ts` is byte-identical to S3): `src/automerge/init.ts` `isNode()` no longer requires `window` to be undefined, because Vitest's jsdom has both `window` and Node's `process` and the old test sent jsdom down the `?url` path, which fails; a real webview has no `process.versions.node`, so the browser path is unaffected. `node-fs.d.ts`: `readFileSync` now also accepts a `string` path. `cmBinding.test.ts`: the docblock and the unskipped test.

### Judgement calls (the brief did not decide these; each is easy to reverse)

- **Enter inserts a paragraph break (`"\n\n"`).** A node is a blank-line block, so a bare `"\n"` would only be a soft line break inside the same node and "Enter splits a paragraph" would be false. `src/editor/enter.ts` does this except inside a closed fenced block and on a list line (both fall through to the default). Shift-Enter is the soft break. Enter at the very end of a paragraph makes no node until text is typed (an empty tail has no block).
- **A paragraph rewritten in one edit keeps its id** (`kept`, `rewrite: true`): if one edit deletes all of P's ink and inserts ink at the same place (type over a selection, paste over it), P was replaced, not removed. A selection deleted with nothing (or only whitespace) inserted is `deleted`. If you would rather a rewrite be `deleted` + a new `paste` node, it is one branch in `classifyTransition`, and `lineage` would then lose the link from the new text to the old.
- **Only CLOSED fences are blocks.** An unclosed ``` line is ordinary text (CommonMark would swallow the rest of the document). Otherwise typing the three backticks would write an authoritative `end=merged` for every later paragraph. Closing the fence later still merges the paragraphs inside it (correctly: they are one block now), and reopening it splits them with new tail ids whose `parent` is the survivor, so the walk still resolves.
- **Witness = the block's first non-whitespace character.** It is carried through edits by the ChangeSet and only rewritten (`anchor.at`, same change) when its character dies. A paragraph's home block is the block holding its witness, which makes the edit-time verdict agree with `resolveAnchors` even after the witness has drifted off the first character (tested).
- **`alive` witnesses.** A cursor string is the op id of its character, so `getCursor(doc, pos) === at` tells a live witness from a tombstone that resolved onto a neighbour. In a multi-witness block a dead one never outranks a live one, ties break by position then id (deterministic across peers). Probe, measured on 3.5.0: `getCursor(…,0)` = `5@actor`, `"before"` = `-5@actor`; after replacing `abc` with `ZZZ`, the old cursor resolved to 3 (after `ZZZ`), and `getCursor(…,3)` was `8@actor`, a different string.
- **Cut register**: records a cut only if all its ink lies in one paragraph; a multi-paragraph cut records nothing. Matching is on the normalised text of a fresh block, so a cut line pastes back as a `move`; a hit is consumed. TTL 30 s inclusive.
- **Reconcile (load, remote pull) is its own change**, authored by the local human. It writes `repair` anchors for blocks with no witness, `merged` ends for multi-witness blocks, `deleted` ends for orphans, and re-points dead witnesses. Two peers can both write the same `end` (same value, harmless) or both mint a `repair` for the same block (the next merge collapses them to one winner; the fuzz's fixpoint asserts it converges).
- **`App`** mounts `EditorPane` with an in-memory doc that has **no `author`** yet (S5 supplies the human pubkey). `statusLabel` is untouched and a test asserts the badge still reads "In memory". I did not fake an author.
- No `history()`: decision #8 (explicit undo events). `Mod-z` currently does nothing.

### Limits, stated rather than hidden

- **Concurrent delete-versus-split across peers is not recoverable from state.** If peer B deletes a paragraph while peer A splits it, A's tail witness can be tombstoned. Reconcile then sees an orphan (marks it `deleted`) or a dead witness landing in a neighbour (it loses to the neighbour's live one and is marked `merged`). Either label can be wrong. The fuzz asserts convergence and invariants for 3 concurrent peers, not that these labels are semantically right.
- `end` is "set once" only locally. Two peers killing the same anchor differently is an LWW conflict on `anchors[id].end`.
- A tail minted while a remote change is pending is positioned against `synced` heads (via `changeAt`), which the fuzz exercises (42 `merge-no-pull` ops). Not exercised: a remote merge that lands **between** keydown and `updateListener` (JS is single-threaded, so it should be impossible).
- Not run: a real webview, IME composition, real clipboard events (jsdom: I dispatch `userEvent: "input.paste" / "delete.cut"`, which is what CM sets), the gutter's visual rendering (jsdom has no layout; the test reads the marker set and the DOM class). **No screenshot, no launch.**
- `nodeRows` returns rows sorted by id, which is **not** parent-first order (see S5).

### What S5 must know

**Deriving L1 rows from the ChangeSet the binding already sees.** `cmBinding` calls `onChange(d, patches, tr)` inside the change; `createSession` already installs one. S5 needs a *second* consumer that runs after the change lands (the change hash is only known afterwards). Add `onLocalChange?: (e) => void` to `SessionDeps`, invoked at the end of the same `onTransaction` turn (wrap the `bind` result, or call it from `onChange` with a deferred read of `A.getHeads(ref.doc)`; do not `await`/timer before the **append** is enqueued). Per local transaction you have, all synchronously:

- `tr.changes.iterChanges((fromA, toA, fromB, toB, inserted) => …)`: one L1 row per range: `inserted = inserted.toString()`, `deleted = tr.startState.doc.sliceString(fromA, toA)`, `chars_ins/del` from the lengths, `ord` = range index (`UNIQUE(change_hash, ord)`).
- `node_id` for the row: the pre-edit paragraph containing `fromA`, from `tr.startState.field(paraField).paras` (or `plan.transition.verdicts` for the affected ones). For a range that creates a block, the new id is in `plan.ops` (`op:'born'`).
- `op_type`: verdict `split` → `'split'`; `merged` → `'merge'`; `tr.isUserEvent('input.paste')` → `'paste'`; `delete.cut` → `'cut'`; an edit with both a delete and an insert → `'replace'`; else `'insert'`/`'delete'`. The verdicts are `plan.transition.verdicts`, already computed.
- `change_hash`: `A.getHeads(ref.doc)[0]` after the change (one local change per transaction, so there is one head from this peer, or use `A.getLastLocalChange` + `A.decodeChange`). `t_ms`: the session's `now()`.
- `nodes` rows come from the anchor ops in `plan.ops` (`born` → `INSERT`, `end` → `UPDATE`) or, for remote changes, from diffing `nodeRows(plainAnchors(doc))` against what you already wrote. `plainAnchors` + `nodeRows` are written and tested against the real schema.

**Schema hazards I hit while writing the SQLite test:**

1. `nodes.born_tx` is `NOT NULL` and is an `l1_events.tx_id`, but `l1_events.node_id` has an FK to `nodes(node_id)`: each side needs the other first. Do both inserts in one transaction with `PRAGMA defer_foreign_keys = ON` (insert the L1 row, then the node with `born_tx = last_insert_rowid`), or insert the node with the predicted next AUTOINCREMENT id. My test sidesteps it with a step counter.
2. `parent_id` and `merged_into` are FKs: insert in **dependency order** or defer. `nodeRows` sorts by id, which is not parent-first. A batch of remote anchors can contain a child before its parent. (`NodeLedger.step` in `testutil.ts` orders inserts parents-first and `lineage-db.test.ts` shows a child-before-parent INSERT is rejected; copy the idea, not the test helper.)
3. Validate and lower-case `author` before `am_changes.author` (S3's note stands); `session.ts` never touches author.

**Other:**

- The session is the only writer of `ref.doc`. Remote merge = `ref.doc = A.merge(ref.doc, A.clone(remote)); session.pull()`. Always `session.pull()`, not `sync.pull()`: the first leaves the paragraph map settled, the second leaves it holding only positional entries.
- After load, `createSession` runs `reconcile()` which may write one change (repair anchors) before the first keystroke. S5's append path must persist it like any other change, and a document loaded from SQLite will hit it exactly once if it predates anchors.
- Ids are minted in the StateField update (injectable `mint`; production uses the CSPRNG `mintNodeId`). A speculative `state.update()` that is never applied wastes an id and nothing else.
- `paraConfig.register` is per editor, in memory (decision #11). It is not persisted and not shared between documents.
- The gutter, theme and `Enter` binding are in `src/editor/{gutter,theme,enter}.ts`; `App` mounts them via `src/app/EditorPane.tsx`. Replace `newDocId()` / the author-less `initDoc` there with the real load (S5).
- The fuzz seed is a constant (`20261206`) so CI is deterministic; a cron/nightly that sets `STET_FUZZ_SEED` to a fresh value is cheap (1.1 s) and is how a seed-specific bug would be found.

## S5 — durable Layer 1 persistence, storage port, and honest status badge

Nothing is committed.

### Correction after the slice closed (orchestrator, 2026-12-06)

Check #6 now **passes**. The skew it diagnosed was real, and it was one command away: I aligned the Rust
crate to the npm side with `cargo update -p tauri --precise 2.13.0` (which also pulled `wry` 0.55.1 →
0.58.2, `tauri-macros` 2.8.0). `cargo check --features desktop` still passes, and then:

```
$ npm run tauri build -- --debug
   Built application at: /Users/peterwei/wokshop/stet/src-tauri/target/debug/stet
TAURI_BUILD_EXIT=0
```

That is a real end-to-end product build: `beforeBuildCommand` ran `tsc --noEmit && vite build`
(emitting `automerge-*.wasm` as its own 3.64 MB asset plus an 799 kB app bundle), then Cargo built the
desktop binary. **Everything else in this section stands — including check #7, which remains NOT DONE.**

Check #7 is the only unproven path left in Phase 1, and it is narrow: the Rust durability proof uses an
injected key plus an in-memory keystore, so the *unexercised* code is `KeyringStore` against the live
macOS Keychain and the WebView actually rendering. Nothing in the build above touches either.

---

### Seven verification checks (run unpiped on the final tree)

| # | Command | Exit | Evidence |
|---|---|---|---|
| 1 | `cargo test --manifest-path src-tauri/Cargo.toml` | `0` | 28 unit tests (all 25 S1–S2 tests + 3 new S5 wire/batch tests) + 1 integration test (`tests/relaunch.rs`) + 1 `compile_fail` doctest passed; no `desktop` feature; `cargo tree -e normal,dev -i keyring` still exits `101` (absent) |
| 2 | `npm test` | `0` | Vitest 5.1.2: **19 files, 188 tests passed, 0 skipped** (all 168 S1–S4 tests preserved + 20 new S5 tests across `derive.test.ts`, `memory.test.ts`, `tauri.test.ts`, `persist.test.ts`, `status.test.ts`) |
| 3 | `npm run build` | `0` | `tsc --noEmit` (TypeScript 7.0.2, including `@ts-expect-error` barrier assertions) clean, then Vite 8.4.1 built `dist/` (`automerge-*.wasm` 3.64 MB asset + app bundle) |
| 4 | `cargo check --features desktop` (in `src-tauri/`, plus `--bins`) | `0` | `commands/mod.rs`, `desktop.rs`, `build.rs` ACL manifest (`append_change`, `append_events`, `load_doc`, `identity_status`), and `KeyringStore` compile cleanly with zero warnings |
| 5 | **Durability, headless:** `cargo test --manifest-path src-tauri/Cargo.toml --test relaunch` | `0` | `relaunch_persists_change_l1_row_and_commit_seq_continuity`: opens a temp SQLCipher `Vault` with an injected 32-byte `Key` + in-memory `KeyStore`, appends 1 change (`commit_seq = 1`) and 1 `EventsBatch` (1 node birth + 1 `l1_events` row, `commit_seq = 2`) **through `WriteQueue`**, awaits both `DurableAck`s, drops the `Vault`, verifies a wrong key fails closed as `undecryptable`, reopens with the same key, asserts `default_doc_id` + identity pubkeys + `load_doc` change bytes + `l1_events`/`nodes` (`born_tx == tx_id`) survived on disk, appends a post-relaunch change and asserts **`commit_seq == 3`** (monotonic across relaunch), and verifies a rolled-back job does not advance `commit_seq` (next valid commit is `4`) |
| 6 | `npm run tauri build -- --debug` | `1` | **FAILED** at `@tauri-apps/cli` preflight version check before invoking Cargo (verbatim output below) |
| 7 | **UI relaunch e2e** | n/a | **NOT DONE** (reasons and human reproduction steps below; no `.skip` test was added) |

Verbatim output of check #6 (`npm run tauri build -- --debug`, exit `1`):

```text
> stet@0.1.0 tauri
> tauri build --debug

        Info Looking up installed tauri packages to check mismatched versions...
Found version mismatched Tauri packages. Make sure the NPM package and Rust crate versions are on the same major/minor releases:
tauri (v2.11.5) : @tauri-apps/api (v2.13.0)
       Error Found version mismatched Tauri packages. Make sure the NPM package and Rust crate versions are on the same major/minor releases:
tauri (v2.11.5) : @tauri-apps/api (v2.13.0)
```

Why check #7 (UI relaunch e2e) is **NOT DONE**:

1. `npm run tauri build -- --debug` (and `tauri dev`) is blocked by the pinned S1 lockfile minor skew between Rust `tauri v2.11.5` (`src-tauri/Cargo.lock`) and npm `@tauri-apps/{api,cli}@2.13.0` (`package.json`), which we did not alter under S5's pinned-dependency rule.
2. On macOS, Tauri's WebDriver bridge (`tauri-driver`) has no WKWebView backend, and launching the real `desktop` binary invokes `KeyringStore::new()` against the live macOS Keychain (`us.chiasm.stet` / `stet.db.v1` and `stet.seed.v1`), which raises an interactive OS Keychain modal on first access (S2 note; Guardrail G2).
3. **What a human should run to verify UI relaunch end-to-end:** first align the Tauri minor versions (`cargo update -p tauri -p tauri-build --manifest-path src-tauri/Cargo.toml` to 2.13.x, or pin `@tauri-apps/api` and `@tauri-apps/cli` to `2.11.5`), then run `npm run tauri dev`, approve the one-time macOS Keychain access prompt if shown, confirm the header status badge moves from `"In memory"` to `"Saved to this device"`, type two paragraphs separated by `Enter`, quit (`Cmd-Q`), re-run `npm run tauri dev`, and verify both paragraphs, their gutter anchor dots, and `"Saved to this device"` appear immediately on launch.

### Code review of the partial S5 commit (`4a70713`) — what changed vs what was accepted as-is

**Fixed after review and testing:**

1. **`src/core/events/derive.ts` (`rangesFromPatches`) — multi-range coordinate bug and root `put` check:** the partial tree's fixed-point solver initialized `fromA = x` (in post-earlier-patch coordinates) and checked `r.fromA + r.del <= fromA`. Whenever an earlier range in a multi-range edit shrank the text (`ins.length < del`) and a second edit lay within the old span's coordinate shadow, `fromA = x` was a false fixed point and threw `"cannot place a body edit at X: it falls inside a deletion of the same change"`; it also threw if `A.diff` emitted chunked `del` or `splice` ops at the same gap, and skipped `{ action: "put", path: ["body"] }` because `path.length !== 2` ran before `action === "put"`. Replaced with a canonical piece-table replay over sequential `del`/`splice` patches and moved the `put` guard ahead of `path.length !== 2`.
2. **`src/core/events/derive.ts` (`patchesToL1Events`) — silent row drop on separator-spanning deletes & leading-newline inserts, plus parent-first ordering:** `node_id` lookup previously tested only the single point `r.fromA` / `r.fromB`. Deleting a paragraph together with one newline on each side (S4's `[11,18)` case) left both `fromA` and `fromB` in separator whitespace and **silently dropped the L1 delete row**; deleting `[10,17)` attributed `b`'s deletion to `a` (`fromA == a.end`); inserting `"\n\nhello"` into an empty doc or `"\nbeta"` after `"alpha\n"` dropped the insert row because `fromB < block.start`. Fixed to check strict pre-edit interior overlap (`[fromA, toA)`), then pre-edit boundary, then strict post-edit overlap (`[fromB, toB)`), then post-edit boundary, and sorted `births` parents-first (ties broken by `node_id`) and `ends` by `node_id`.
3. **`src/core/schema/doc.ts`, `src/core/events/{derive,rebuild}.ts`, `src/editor/persist.ts` — genesis crash on uninitialised `A.init()` `before` doc:** before `initDoc` runs, `A.init()` has `body === undefined` and `anchors === undefined`. `EditorPane` passes `genesis = { before: base, after: d, patches: [], tr: null }` to `persistChange`, which called `paraEntriesOf(c.before)` -> `resolveAnchors(undefined, ...)` and threw `TypeError`, **quarantining the status badge on first launch**; `rebuildAll` crashed identically on change 0 and also hit Automerge's genesis `{ action: "put", path: ["body"], value: "" }` allocation patch. Guarded `plainAnchors`, `readWitnesses`, `paraEntriesOf`, `deriveEvents`, and `rebuildEvents` for uninitialized `before` docs, and stripped only the empty-string `body` allocation `put` when `before.body === undefined` (any later `put` on `body` still throws).
4. **`src/app/EditorPane.tsx` — snapshot-only reload:** changed `if (loaded.changes.length > 0)` to `if (loaded.snapshot !== null || loaded.changes.length > 0)` so a compacted document with a snapshot and zero trailing changes keeps `base` instead of overwriting it with an empty `initDoc`.
5. **Missing Rust command wiring, capabilities, and golden frame fixture completed:** `4a70713` stopped before touching `src-tauri/src/{commands/mod.rs,desktop.rs}`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, or `contract/fixtures/doc_frame_v1.hex` (which both `wire.rs` and `frame.ts` already referenced). Wired the four commands (`append_change` over `InvokeBody::Raw` + `x-stet-meta`, `append_events`, `load_doc` returning raw `Response`, `identity_status`), built `KeyringStore` and `DB_KEY_REF = "stet.db.v1"` solely inside `commands/mod.rs` (with the seed-inside-encrypted-DB chicken-and-egg documented and missing-key-for-existing-DB failing closed as `undecryptable` without overwriting the keychain), kept `export_recovery_phrase` out of `invoke_handler` (G1), updated `build.rs` and `capabilities/default.json` to allow only those four commands, added `validate_doc_id` and `ApiError::from_vault_open` to `store/wire.rs`, and created `contract/fixtures/doc_frame_v1.hex`.

**Accepted as-is (verified by reading and covered by new tests):**

- `src-tauri/migrations/0002_commit_seq.sql` and `src-tauri/src/store/{migrate,open,queue,batch,vault}.rs`: `store_meta` bumps `commit_seq` inside the same `synchronous=FULL` transaction (`UPDATE ... RETURNING v`), `open_reader` opens `query_only` WAL readers, `PRAGMA defer_foreign_keys = ON` resolves the `l1_events.node_id <-> nodes.born_tx` cycle atomically, and `append_if_new` / `node_exists` provide idempotent re-delivery without `INSERT OR IGNORE` swallowing `CHECK` errors.
- `src/storage/{port,tauri,memory,frame,index}.ts`: private `const DURABLE: unique symbol` in `tauri.ts`, single-tail FIFO IPC promise chain (no timers), `{ kind: "memory" }` browser adapter, `window.__TAURI_INTERNALS__` host detection, and `doc_frame_v1` binary framing.
- `src/app/{App.tsx,status.ts}`, `src/automerge/cmBinding.ts`, `src/editor/{anchors,createEditor,session,testkit}.ts`: synchronous `onLocalChange` hook after `ref.doc` settles, `appendChanges`-before-`appendEvents` call order in `persistChange`, and absorbing `quarantined` / `undecryptable` badge states.
- **Note on `rebuild_equals_incremental` (documented in `derive.ts` and tested in `derive.test.ts`):** CRDT change bytes carry `born: 'paste' | 'move'` for pasted/moved blocks, so block pastes, splits, merges, inserts, deletes, and replaces rebuild identically from `am_changes` bytes alone. The sole editor-only signal not present in CRDT bytes is a CodeMirror `userEvent` (`input.paste` / `delete.cut`) on an *inline* edit within an existing paragraph, which derives `paste` / `cut` incrementally and `insert` / `delete` on byte-only rebuild.

### Grep proofs (`DurableAck` barrier & no timers on the write/ack path)

`rg -n "DurableAck" src/` — the **only** runtime construction site is `mintAck` in `src/storage/tauri.ts:62-66` (`{ kind: "durable", commitSeq: out.commitSeq, __brand: DURABLE }`); the two object literals in `src/storage/memory.test.ts:31,34` are deliberate `@ts-expect-error` proofs that forging fails `tsc --noEmit`:

```text
src/storage/port.ts:12:import type { DurableAck } from "./tauri";
src/storage/port.ts:14:export type { DurableAck, EventsBatch };
src/storage/port.ts:21:export type WriteAck = DurableAck | MemoryAck;
src/storage/index.ts:18:export type { Storage, WriteAck, DurableAck, ChangeMeta, LoadedDoc, Identity, MemoryAck, ApiErrorCode, EventsBatch } from "./port";
src/storage/memory.test.ts:6:import type { ChangeMeta, DurableAck, EventsBatch } from "./port";
src/storage/memory.test.ts:30:    // @ts-expect-error deliberate: DurableAck requires the private brand from storage/tauri.ts
src/storage/memory.test.ts:31:    const unbranded: DurableAck = { kind: "durable", commitSeq: 1 };
src/storage/memory.test.ts:34:    const wrongBrand: DurableAck = { kind: "durable", commitSeq: 1, __brand: localSym };
src/storage/tauri.ts:23:const DURABLE: unique symbol = Symbol("DurableAck");
src/storage/tauri.ts:26:export type DurableAck = { readonly kind: "durable"; readonly commitSeq: number; readonly __brand: typeof DURABLE };
src/storage/tauri.ts:62:function mintAck(out: AckOut): DurableAck {
```

`rg -n "setTimeout|requestIdleCallback" src/` — zero matches anywhere in `src/storage`, `src/editor/persist.ts`, `src/core`, or `src/app/status.ts` (the sole hit in `src/` remains S4's WASM boot wait in `src/app/app.test.ts:25`):

```text
src/app/app.test.ts:25:    for (let i = 0; i < 50 && !host.querySelector(".cm-editor"); i++) await new Promise((r) => setTimeout(r, 20));
```

### Phase 1 status

Phase 1's core data path, cryptographic identity, paragraph lineage, and durable storage engine are implemented and verified headlessly end-to-end: SQLCipher-at-rest (`synchronous=FULL`, WAL, single-writer `WriteQueue`, append-only triggers, durable `commit_seq` across relaunches), silent NIP-06 human/agent key derivation with sealed BIP-39 entropy and zero keychain reachability from automated tests (`cargo test`: 28 unit + 1 relaunch integration + 1 `compile_fail` doctest passing), Automerge 3.5.0 + CodeMirror 6 prose editing with same-change split/merge/delete/cut-move paragraph lineage, pure deterministic Layer 1 event derivation (`rebuild_equals_incremental` proven over real Automerge change bytes and `0001_init.sql`), raw-byte Tauri IPC commands, and a type-branded `DurableAck` status badge that cannot read `"Saved to this device"` in browser/memory mode or before fsync (`npm test`: 19 files / 188 tests passing; `npm run build` and `cargo check --features desktop` clean). Three items remain open for a human before cutting a release build: (1) aligning the pinned S1 Tauri minor version skew (`tauri v2.11.5` in `src-tauri/Cargo.lock` vs `@tauri-apps/{api,cli}@2.13.0` in `package.json`) so `npm run tauri build -- --debug` gets past CLI preflight, (2) running the interactive desktop launch + quit + relaunch smoke check on macOS (`KeyringStore` against the real OS Keychain + WKWebView), and (3) S3's optional two-minute upstream diff/attribution check on `src/automerge/cmBinding.ts`.
