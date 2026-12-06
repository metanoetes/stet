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
