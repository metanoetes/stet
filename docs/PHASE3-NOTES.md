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

## Slice B1 — Layer 3 lineage extraction (prompt, strict parser, worker, persistence)

Extraction only. No `taste_*` tables, no `author_rules`, no settings UI, no Ghost View, no migration, no TypeScript.
**The worker is built and tested but deliberately not started by the desktop runtime** — see "Decisions I made that
you may want to overrule", item 5.

### Exit-criteria commands (run unpiped on the final tree)

| # | Command | Exit | Evidence |
|---|---|---|---|
| 1 | `cargo test --manifest-path src-tauri/Cargo.toml` | `0` | **123 unit tests** (69 prior + **28** `core::lineage` + **26** `workers::l3`) + 1 integration (`tests/relaunch.rs`) + 1 `compile_fail` doctest; no warnings |
| 2 | `npm test` | `0` | Vitest: 22 files, **206 tests** (unchanged; no TS touched) |
| 3 | `npm run build` | `0` | `tsc --noEmit` + Vite; the >500 kB chunk warning predates Phase 3 |
| 4 | `cargo check --manifest-path src-tauri/Cargo.toml --features desktop` | `0` | zero warnings |
| 5 | `npm run tauri build -- --debug` | `0` | **vacuous, see below** |
| 5b | `npm run tauri build -- --debug --features desktop` | `0` | 1 m 15 s; recompiled `stet` with tauri + keyring + the HTTP client; `Cargo.lock` untouched |

**Row 5 proves nothing about Rust.** `[[bin]]` has `required-features = ["desktop"]`, so without the flag Cargo prints
`target filter 'bins' specified, but no targets matched`, finishes in 0.24 s, exits 0, and prints "Built application at
…/stet" while the binary on disk is months old (mtime Aug 24, older than every file in this slice). I only noticed
because 0.24 s was too fast. Row 5b is the real check. Slice A's table lists the same command as "exit 0"; I did not
re-run slice A's tree, so I cannot say whether its binary was stale too. From here on the criterion should read
`--features desktop`.

### What exists

- **`core/lineage.rs` (pure; no tauri, store, net, clock or rng — asserted by test).**
  `build_extraction_prompt(bursts, ctx) -> Prompt`: a system text with `## Task`, `## Output format` (the eight
  `SPEC.md` keys, both closed vocabularies generated from `Classification::ALL` / `AiInvolvement::ALL` so prompt and
  parser cannot drift; a test also checks both against the `0001_init.sql` CHECK lists), `## Rules`, and — only when
  traits are muted — a last section headed `## Do not conclude any of the following`, each trait as
  `- Do not conclude that: <trait>`. Traits are collapsed to one line, stripped of leading `#`, and capped (64 traits ×
  200 chars), so a trait cannot forge a heading. The author's text goes in the user message as **JSON string
  literals** (a quote, newline, fence or fake heading in a paragraph cannot end the data block; tested with a hostile
  paragraph). Bounds: excerpt 2 000 chars, 1 500 per inserted/deleted text, 60 edits per burst, each with an explicit
  "omitted" count so the model is never shown silent truncation.
  `parse_lineage(reply, burst) -> Result<ParsedLineage, LineageError>`: finds the first JSON array of objects by trying
  each `[` (so a fence, leading/trailing prose, and a decoy `[see below]` are all fine; at most 64 candidates), then
  validates every element on its own. Refuses: unknown `classification`/`ai_involvement`, blank
  `before_state`/`after_state`/`inferred_intent`, `tx_range` that is not two integers inside the burst, foreign
  `node_id`, malformed or repeated `lineage_id` (first use wins). **Truncation is an error and nothing is salvaged.**
  An empty array, no array, or zero valid nodes is an `Err`. Extra keys on an element are ignored.
- **`store/lineage.rs`** — every SQL statement for `l3_jobs`/`l3_lineage`, one short transaction per state change:
  `has_unjobbed_bursts` (a read, so an idle pass is zero writes), `enqueue_missing_jobs`, `runnable_jobs`,
  `load_burst`, `load_edit_evidence`, `mark_running`, `finish_done`, `finish_failed`, `requeue_unattempted`,
  `recover_interrupted`, `doc_is_excluded`, `lineage_for_node`, and `GHOST_VIEW_SQL`.
- **`workers/l3.rs`** — `L3Env`, `run_pass(env, now_ms)`, `recover_interrupted(env)`, `L3Worker` (spawn / wake /
  wake_hook / shutdown, same shape as `L2Worker`), `L3Config { max_jobs_per_pass: 4, min_interval_ms: 15 000,
  timeout: 60 s, max_attempts: 3, gen: temp 0 / 4 096 tokens }`, `pass_is_due`. Plus `Vault::store_access()` (path +
  key copy + `WriteHandle`; names no network type, so `store/` still cannot reach `crate::net`).
- **`contract/fixtures/lineage/`** — `happy`, `fenced`, `bad_classification` (one valid node + one bad, to prove the
  valid one survives), `truncated`, `foreign_node`, `empty_array`, `prose_wrapped` (with a decoy bracket).

### How a job moves (the table's CHECK allows only four states; no migration was added)

```
 (enqueue) -> queued -> running -> done            rows + done in ONE transaction; last_error non-null = partial
                ^  ^        |-----> failed         retry-eligible while attempts < 3, then permanent
                |  |        '-----> queued         provider unreachable/refusing: NO attempt charged
                |  '-- recover_interrupted         a `running` row left by a crash: charged, queued (failed at the limit)
```

- **Order:** `queued` first (high-friction, then `tx_first`), then retry-eligible `failed`. `high_friction` comes from
  joining `l2_bursts` on `(doc_id, tx_first)`; there is no FK, by design (rebuild-safe).
- **No transaction across the model call:** `mark_running` commits, `complete` runs with nothing open, then the rows
  and `done` commit together. A test performs a write from *inside* `Transport::send` and requires it to commit, and
  reads the job as `running, attempts 0` during the call.
- **Malformed reply:** one retry in the same job, the validation error merged into the last user message (not a new
  turn; providers disagree about consecutive user turns). After the retry: valid nodes from the **second** reply are
  written and the job is `done` with `last_error = "partial: N node(s) kept, refused: …"`; no valid node → `failed` with
  `malformed reply after one retry: <the real parse error>`. A partly-valid *first* reply is also retried rather than
  silently trimmed. Two model calls, one attempt charged.
- **Whose fault:** charged and `failed`: timeout (also ends the pass), bad/blocked envelope, 400/413/422/500, transport
  I/O. **Not charged, requeued, pass stops:** connect/TLS failure, 401/403/404/429/502/503/504/529, an error object
  in a 200 (Ollama "model not found"), key/config errors. Without this, an Ollama that is simply not running burns
  every job's three attempts in three passes.
- **Gates, all tested:** `enabled = 0` → the pass reads one row, changes nothing, never calls the key closure, never
  calls the transport (row counts for six tables and `commit_seq` compared before/after; then the same env does the
  work once enabled, so it is not a broken harness). Provider needs a key and has none → same no-op.
  `taste_scope = 'excluded'` → no `l3_jobs` row at all, filtered again at selection and a third time per job just
  before the call. The column does not exist yet; every gate looks at `pragma_table_info('docs')` and is inert until
  it does. Tests simulate B2's `ALTER TABLE docs ADD COLUMN taste_scope …` on a side connection.
- **Keys:** the worker takes a `KeyFn` closure, never a `KeyStore`; the key is fetched once per pass and dropped
  (`Zeroizing`). A test sends a real key, has the provider echo it in a 401, and asserts it is in the request header and
  in no `last_error`, no `PassReport`, no row.
- **Zero-network proof:** the crate-wide scanner now lets `workers/l3.rs` and `workers/l3_tests.rs` name `crate::net`
  (it did not allow it before) and nothing else changed for other files. A narrower test,
  `l3_names_the_complete_door_and_never_the_wire`, requires that the only `crate::net` line in `l3.rs` is
  `use crate::net::{complete, Transport};`, that no `catalog`/`test_connection`/`HttpTransport`/client/`std::net`/socket/
  URL token appears, and that `core/lineage.rs` and `store/lineage.rs` name no network, no clock, and (core) no store.
  Existing L2 assertions are unweakened; the only edit to `l2_tests.rs` besides that allowance is `pub(crate)` on
  `MemKs` and `append_step` so L3's tests seed rows through the app's own path.

### Test-suite honesty

I mutation-checked the two gates that matter most. With `enabled` ignored AND the exclusion SQL made a no-op together,
4 tests failed (`a_disabled_provider_is_a_verified_no_op`, `an_excluded_document_gets_no_jobs…`,
`raw_queue_can_be_driven_without_a_vault`, `shutting_the_worker_down_with_a_disabled_model…`). With only the exclusion
SQL made a no-op, exactly 1 failed (`an_excluded_document_gets_no_jobs…`); `excluding_a_document_after_jobs_exist…`
still passed because the per-job `doc_is_excluded` check also catches it, so selection-level exclusion is covered only
through that second layer. I did not run the `enabled` mutation on its own, and did not mutate any other behaviour.
Both mutations were reverted; the final runs above are on the unmutated tree.

### Decisions I made that you may want to overrule

1. **`ExtractionContext` has a third field, `edits: &[EditEvidence]`.** The brief named `{ muted_traits, doc_excerpt }`,
   but a `Burst` is counts and ratios; without the Layer 1 `inserted`/`deleted` text a model cannot write a
   `before_state`, so it would invent one. `doc_excerpt` is wired through but the worker passes `None`: Rust has no
   Automerge materialiser, and the L1 deltas are what exists.
2. **`parse_lineage` returns `ParsedLineage { nodes, rejections }`, not `Vec<LineageNode>`.** The brief asks for "valid
   nodes plus the rejection reasons", which a bare `Vec` cannot carry.
3. **`lineage_id` is minted, not stored from the model.** `l3_lineage.lineage_id` is a *global* primary key and a model
   says `lin_1` in every reply. Stored id: `lin_<tx_first>_<tx_last>_<n>` of the job's range (stable across an `l2_bursts`
   rebuild). The model's id is validated for shape and uniqueness, then discarded.
4. **Retry-eligible is `failed AND attempts < 3`**, not a new state. A malformed-reply failure is therefore also retried
   on later passes (≤ 3 passes × 2 calls = 6 calls worst case per job).
5. **The runtime does not start `L3Worker`.** Two reasons. (a) Until B2 there is no way to set a document `excluded`, so
   a user who switched a cloud model on in B1 would have no way to keep a document out of it. (b) **Enabling the model
   backfills the author's entire history** — `has_unjobbed_bursts` is true for every burst ever closed, so the first pass
   after "enabled" starts walking all of it at 4 jobs per 15 s, sending old paragraphs to whatever endpoint was just
   configured. That is a privacy decision (watermark at enable time? an explicit "analyse past writing" action?) and it
   should be yours, not a default I slipped in. Wiring is ~8 lines in `open_runtime_vault`: `vault.store_access()` →
   `L3Env::new(access, http.clone(), key_closure_over_keychain, L3Config::default())` →
   `L3Worker::spawn(env, DEFAULT_TICK_INTERVAL, Arc::new(now_ms))`, declared before `vault` in `RuntimeVault`.
6. **Excluded gate is checked on the literal `'excluded'`.** NULL or any other scope string is *not* excluded.

### Known gaps / risks (not fixed here)

- **Shutdown can block for up to `timeout` (60 s)**: `L3Worker::shutdown`/`Drop` sets a stop flag checked between jobs
  and between the two attempts, but a call already in flight is waited for. Fine in tests; for a desktop quit, B2 should
  join with a deadline or detach before wiring the worker.
- **No index on `l3_jobs`.** `has_unjobbed_bursts` and `enqueue_missing_jobs` are correlated `NOT EXISTS` over
  `(doc_id, tx_first, tx_last)`. SQLite may build a transient index; I did **not** measure it on a large history. A
  `UNIQUE INDEX l3_jobs_range ON l3_jobs(doc_id, tx_first, tx_last)` in B2's migration would fix the scan and make the
  enqueue race-proof (today it is safe only because one writer thread serialises it).
- **Head-of-line risk:** a job that deterministically draws a provider-level error is re-selected first on every pass at
  no attempt cost. Bounded to one call per `min_interval_ms`, and its `last_error` says why; there is no per-job backoff
  without a column.
- **`ai_involvement` is the model's claim, unchecked against the burst** beyond the vocabulary. The prompt instructs
  `none` unless an `accept`/`modify`/`dismiss` op is present, but `parse_lineage` takes only the `Burst`, which does not
  carry the ops. A hallucinated `accepted_ai_suggestion` is stored.
- Excluding a document after its jobs exist leaves those jobs `queued` (never run, tested); nothing cancels them.
- `tauri build` row 5 above.

### What B2 must know

**Where lineage is read from.** `l3_lineage` (`0001_init.sql`), one row per validated node, `PRIMARY KEY lineage_id`,
index `l3_node(node_id, tx_last)`. Columns: `lineage_id, doc_id, node_id, tx_first, tx_last, classification,
before_state, after_state, inferred_intent, ai_involvement, model_id, created_ms`. `tx_first/tx_last` are the **node's**
range (inside its burst's), `model_id` is what the provider reported (falling back to the configured id),
`created_ms` is the pass's `now_ms`. Job state is `l3_jobs`; `done` with non-null `last_error` is a partial result.
Rust entry point: `store::lineage::lineage_for_node(conn, doc_id, node_id) -> Vec<StoredLineage>`.

**The Ghost View query** (`store::lineage::GHOST_VIEW_SQL`; `?1` = doc_id, `?2` = node_id; read it on an `open_reader`
connection). It returns the node's own history **and** that of every paragraph it descends from — up `parent_id` for a
split child, and down `merged_into` for paragraphs merged into it — oldest first:

```sql
WITH RECURSIVE ancestry(node_id) AS (
    SELECT ?2
  UNION
    SELECT n.parent_id FROM nodes n JOIN ancestry a ON n.node_id = a.node_id WHERE n.parent_id IS NOT NULL
  UNION
    SELECT n.node_id FROM nodes n JOIN ancestry a ON n.merged_into = a.node_id
)
SELECT l.lineage_id, l.node_id, l.tx_first, l.tx_last, l.classification, l.before_state, l.after_state,
       l.inferred_intent, l.ai_involvement, l.model_id, l.created_ms
FROM l3_lineage l
WHERE l.doc_id = ?1 AND l.node_id IN (SELECT node_id FROM ancestry)
ORDER BY l.tx_last ASC, l.tx_first ASC, l.lineage_id ASC
```

Tested: own rows, a split child inheriting its parent's, a merge pulling the merged node's rows into the survivor,
another document's rows never leaking, an unrelated paragraph seeing only its own. `UNION` (not `ALL`) so a cycle in
bad data terminates. Each row's `(doc_id, node_id, tx_first, tx_last)` is the evidence pointer into `l1_events` /
`l2_bursts`; nothing here deletes or rewrites L1–L3, which is what resets must preserve.

**Where B2 plugs in.**
- `workers/l3.rs::extract`, at the `// B2` marker: `muted_traits` (from `taste_traits WHERE state = 'muted'`) and
  `doc_excerpt`. Read them on the reader there, per job, so a mute takes effect on the next call.
- **`docs.taste_scope` must be named exactly that and use the literal `'excluded'`** — the gates in
  `store/lineage.rs` (`docs_have_taste_scope`, `not_excluded`, `doc_is_excluded`) switch on the moment a column of that
  name exists. If B2 names it differently, extraction silently stops honouring exclusion; there is a test that simulates
  the column, not one that ties it to B2's migration, so add one when the migration lands.
- For weighting (human edits to AI proposals highest), `ai_involvement = 'modified_ai_suggestion'` is the stored signal;
  remember it is unchecked (see gaps).
- Before wiring the worker: decide the backfill question (item 5), the shutdown deadline, and the `l3_jobs` index above.

## Slice B2 — the Author Taste Profile (schema, pure synthesis, resets, pins/mutes, rules, commands, panel)

Not Ghost View and not the margin UI. **Nothing in B2 writes an inferred trait**: no code turns `l3_lineage` into
`taste_traits` yet, so on a real vault the trait list is empty until a later slice adds that. Everything below is
proved with traits seeded by SQL. The L3 worker is still not started by the runtime (B1 item 5 stands, unchanged).

### Exit-criteria commands (final tree; run bare, exit codes are the commands' own)

| # | Command | Exit | Evidence |
|---|---|---|---|
| 1 | `cargo test --manifest-path src-tauri/Cargo.toml` | `0` | **153 unit** (123 prior + **30**: 14 `core::taste`, 9 `store::taste`, 7 `workers::l3`) + 1 integration (`tests/relaunch.rs`) + 1 `compile_fail` doctest; no warnings |
| 2 | `npm test` | `0` | Vitest: **24 files, 246 tests** (206 prior + **40**: 23 `compose.test.ts`, 13 `taste.test.ts`, 4 in `tauri.test.ts`) |
| 3 | `npm exec tsc -- --noEmit` | `0` | no output |
| 4 | `npm run build` | `0` | `tsc --noEmit` + Vite 8.4.1; the >500 kB chunk warning predates Phase 3 |
| 5 | `cargo check --manifest-path src-tauri/Cargo.toml --features desktop` | `0` | zero warnings |
| 6a | `npm run tauri build -- --debug` | `0` | **vacuous** (0.16 s, "target filter `bins` … no targets matched"), as B1 found; proves nothing about Rust |
| 6b | `npm run tauri build -- --debug --features desktop` | `0` | the real one: recompiled `stet` in 31.65 s, binary rewritten; `permissions/autogenerated/` now has 6 new ACL files (`taste_profile`, `taste_set_trait_state`, `taste_add_rule`, `taste_retire_rule`, `taste_reset`, `doc_set_taste_scope`) |

Row 6b ran before the last edit, which touched only `src/app/taste.test.ts`; no source file changed after it. I did not
re-run it.

**One red along the way, and what it was.** An interrupted run left `taste.test.ts > the profile DTO is a valid input to
composeTasteContext…` failing. Neither implementation was wrong. The test (mine) never imported `composeTasteContext`
(Vitest does not type-check, and I had not re-run `tsc`), and once imported it exposed that its fake profile was
internally inconsistent (a trait marked `set_aside` with no watermark in the settings) and that its comparison
(`.filter(() => true).slice(...)`) could not detect drift. It now feeds a hand-written, Rust-shaped profile whose
`effective` is written out from §3/§6, and asserts `positive`, `negative` and `omitted` strictly equal to what the
composer produces from the same arrays. The Rust/TS agreement itself is proved by the shared fixtures (below), which
passed throughout.

### Mutation checks (each reverted; the table above is the unmutated tree)

| Mutation | Result |
|---|---|
| `apply_reset` also runs `DELETE FROM l3_lineage` | 2 failed: `workers::l3::reset_is_a_watermark_not_a_delete`, `store::taste::this_module_never_deletes` |
| `muted_statements` returns `[]` | 2 failed: `store::taste::muted_statements_are_what_layer_3_is_told…`, `workers::l3::a_muted_trait_reaches_the_extractor…` |
| 0004 rebuilds `l3_lineage` (create-as-select, drop, rename) | `migration_0001_to_0004…` failed on `table l3_lineage was rebuilt (its rootpage moved)` |
| composer: drop the muted filter | 5 TS failures, including the fuzz and the `muted_excluded…` test |
| composer: `observedMs > w` → `>=` | 3 TS failures |

Not mutated: pin/unpin/mute/unmute transitions, the cap's drop order, the scope-view filter on the Rust side, the panel.

### The schema as built (`0004_taste.sql`)

§5 verbatim, **with one deviation**. §5's `taste_settings` declares `PRIMARY KEY (scope, doc_id)` with `doc_id` NULL for
the global row. In a STRICT table every PRIMARY KEY column is implicitly NOT NULL; I checked on the bundled SQLCipher:
inserting the global row fails with `NOT NULL constraint failed: taste_settings.doc_id`, so as written the global
watermark has nowhere to live. Same columns and CHECKs; the composite key is replaced by two partial UNIQUE indexes
(`taste_settings_global ON (scope) WHERE scope='global'`, `taste_settings_doc ON (doc_id) WHERE scope='document'`), which
still enforce "exactly one global row + one per document". `store::taste::the_taste_schema_constraints_bite…` inserts
the global row, a second global row (refused), and the document rows. **docs/taste-profile.md §5 should be corrected.**

Everything else is as specified: two `ALTER TABLE docs ADD COLUMN` (`taste_scope` with CHECK and `DEFAULT 'global'`,
`taste_reset_at`), `taste_traits` with every CHECK and `taste_active`, `author_rules`. No `evidence_json` change, no
extra column. I did **not** add the `UNIQUE INDEX l3_jobs_range` B1 suggested: it is outside §5 and you asked for §5 only.

`store::taste::migration_0001_to_0004_…` applies 0001–0003 to a populated plain database (a doc, an `am_changes` row, a
node, an `l1_events` row, an `l2_bursts` row, an `l3_lineage` row, an `l3_jobs` row; `model_configs` and `store_meta`
from the migrations), asserts each is non-empty, then runs the app's own `migrate::to_latest`: every prior row reads back
equal (docs compared on its old columns), every old table and index keeps its `rootpage` (a rebuild would move it),
the trigger set is identical and the append-only triggers still bite, and the three new tables start empty.

### What was built

- **`core/taste.rs` (pure; asserted by test: no rusqlite, clock, store, net or tauri).** `synthesize(settings, traits,
  rules, now_ms) -> EffectiveProfile { traits, rules, negative, omitted, omitted_ids }`; `reset_watermark(target, at_ms)
  -> ResetPlan` (two timestamps, no delete in its type); `pin`/`unpin`/`mute`/`unmute`/`set_state` returning a plan or
  `None` (idempotent: no plan, so no write), each recording `state_ms` (`None` for `active`, as the CHECK demands) and
  refusing a trait outside the document's view (`CrossScope`); `add_rule`, `retire_rule` (soft); `Evidence::parse`.
- **`store/taste.rs`:** all SQL. No `DELETE`/`DROP` and no history-table name in it (a test reads the source). Wire DTOs.
- **`Vault`:** `taste_profile`, `taste_set_trait_state`, `taste_add_rule`, `taste_retire_rule`, `taste_reset`,
  `doc_set_taste_scope`. Each write is decided on a reader first (so a no-op or a refusal costs no commit) and again inside
  the writer's transaction (so a race cannot slip a pin past the cap).
- **L3 extractor wiring** (B1's "where B2 plugs in"): `workers/l3.rs::extract` now passes
  `taste::muted_statements(reader, doc_id)` as `muted_traits`, read per job so a mute reaches the very next call.
  `doc_excerpt` is still `None`.
- **`src/core/taste/compose.ts`** (pure; test scans the source for `Date.now`, `new Date`, `Math.random`, imports).
- **Panel `src/app/Taste.tsx`**, mounted inside Settings (not behind a toggle, see below).

### The six commands

All typed; none touches the keychain or the network; none returns a key. Registered in `desktop.rs`, `build.rs`,
`capabilities/default.json`. Arguments are camelCase on the wire.

| Command | Args | Answers |
|---|---|---|
| `taste_profile` | `docId` | `{ traits, rules, settings, effective }` (read-only) |
| `taste_set_trait_state` | `docId, traitId, state` (`active`\|`pinned`\|`muted`; `active` undoes a pin or a mute) | `{ changed, commitSeq }` |
| `taste_add_rule` | `docId, scope, text, priority` | `{ changed, commitSeq }` |
| `taste_retire_rule` | `ruleId` | `{ changed, commitSeq }` |
| `taste_reset` | `scope` (`global`\|`document`), `docId?` | `{ changed, commitSeq }` |
| `doc_set_taste_scope` | `docId, scope` (`global`\|`document_only`\|`excluded`) | `{ changed, commitSeq }` |

`changed: false` means nothing was written and `commitSeq` is `null`; the TS adapter rejects an answer where the two
disagree. A refusal (cross-scope trait, empty rule, full cap) is an `invalid` `ApiError`, never `write_failed`, and
queues nothing (`taste_writes_are_idempotent_and_a_refusal_costs_no_commit` compares `commit_seq` before and after).
`doc_set_taste_scope` and `taste_reset` work on a document with no `docs` row yet (the default document's row appears only
with its first change): they `ensure_doc` first, and `ensure_doc` is `INSERT OR IGNORE`, so the first keystroke does not
revert the scope (tested).

### Decisions I made that you may want to overrule

1. **Your test list says "after a *global* reset … `docs.taste_reset_at` moved". I did not do that.** `docs.taste_reset_at`
   is the *document* watermark. If a global reset moved it, a global reset would deactivate document traits, which
   contradicts your own `doc_reset_is_scoped` ("a document reset does not deactivate global traits **and vice versa**")
   and §3's `reset_at(scope(trait))`. `reset_is_a_watermark_not_a_delete` asserts the column is untouched by the global
   reset and moved by a document reset. If you meant "everywhere", that is a design change, not a test edit.
2. **§3's rule predicate `retired_ms is null or retired_ms > reset_at` is replaced by `retired_ms > now`.** As written it
   keeps a rule *retired after the reset* in force, which contradicts `rule_retire_is_soft` ("a retired rule is not in the
   context"). A rule retired at or before `now_ms` is out; one dated in the future is still in. Rules are **not** subject
   to a reset watermark (author-written, never inferred).
3. **"Pin survives reset" means the pin *state* survives, not that a pinned trait is exempt.** Your iff ("active iff
   `observed_ms > reset_at` and `state != 'muted'`") has no pinned exemption, so a pinned trait observed before a reset is
   set aside like any other (state stays `pinned`, row and evidence stay). A pin made after the reset leads the context.
   The reset confirm says pinned traits are set aside too. If pins should outlive a reset, that is a one-line predicate
   change and a different product decision.
4. **`negative` ignores watermarks.** A reset forgets what was inferred, not what was refused; otherwise the extractor
   would re-derive a refused trait on the next pass, which is the thing muting exists to stop.
5. **Mute wins over pin on the same trait** (a trait has one state; the author's latest act is the state). Both
   `unpin` on a muted trait and `unmute` on a pinned one are no-ops.
6. **The order of `positive` is §6 literally: pinned, active by weight (ties: oldest, then lowest id), then rules by
   priority desc.** §2's prose says rules "outrank" traits; a flat list cannot express that, so §6 wins. Rules come last.
7. **Pinned traits and rules are never dropped by the cap, even past 40** (your "never a pinned, never a rule" beats §2's
   "pinned and rules last"). To keep the cap meaningful, `pin` and `add_rule` refuse (`CapReached`) when the set is full.
   The bound is per document view; a global rule added from one document can still push another document's view past
   40, so the guarantee is best-effort for rules.
8. **`taste_add_rule` takes an explicit `scope`.** Your signature was `(doc_id, text, priority)`; a rule that silently
   followed the document's scope would be a surprise write. Rule text is whitespace-collapsed to one line (so it cannot
   forge a heading in the prompt it is pasted into) and bounded to 280 characters; priority to ±1 000 000.
9. **View scoping on writes.** `taste_profile` lists only what the document sees (`global`: global + its own;
   `document_only`: its own; `excluded`: nothing), and acting on a trait outside that view is refused. So a global trait
   cannot be muted from a `document_only` document. Retiring a rule has no document argument and is not view-checked.
10. **`docs.taste_reset_at` is a mirror.** A document reset writes both it and the `taste_settings` row in one
    transaction, and reads use `taste_settings`. Two copies can drift if something outside the app writes one; nothing
    reconciles them. Watermarks only move forward (`max` against the existing value), so a clock that steps back cannot
    silently un-reset.
11. **Existing tests I had to touch (none deleted, no assertion weakened):**
    `store::docs_accepts_taste_columns_future_migration` ran its throwaway `ALTER` on `open_memory`, which now already has
    the columns; it now starts from a plain connection with 0001–0003 applied (same assertions, the schema it was always
    about). Three `workers::l3` exclusion tests simulated the column with a side-connection `ALTER`, and one asserted
    the gate was inert; they now use the real column (their assertions are unchanged except that "inert" became "live").
    `settings.test.ts`'s hand-written storage fake gained six delegating methods; `unavailableReasonText` moved to
    `app/unavailable.ts` (re-exported from `Settings.tsx`) to avoid a Settings↔Taste import cycle.
12. **The panel is mounted inside Settings, not behind an "Open" button.** An existing Settings test requires that in the
    browser build the only enabled button is Close; a toggle button would have broken it. Inline, the browser build shows
    the panel read-only with every control inside a disabled fieldset, which is what you asked for anyway.

### The invariant that is not literally true

§6 says raising a watermark "can only shrink `positive`". With the 40-trait cap it can add a statement: a reset that sets
an old *pinned* trait aside frees a slot, and a previously omitted newer `active` trait fills it (also possible across
the two scopes' watermarks). `compose.test.ts` states what *is* true, fuzzed over 3 000 seeded scenarios each:
(i) the set of traits **in force** only shrinks (strict); (ii) `negative` is unchanged by any watermark; (iii)
`positive.length + omitted` never grows; (iv) when nothing is capped on either side, `positive` shrinks as a set
(strict); (v) a muted statement is never in `positive` under any input; (vi) muting moves a statement from `positive`
to `negative` with the trait's evidence and every other field byte-for-byte equal, and un-muting restores the exact
prior context. The refill case has its own hand-built test. The spec sentence should say "modulo the cap".

### Rust/TypeScript agreement

`contract/fixtures/taste/compose_cases.json`: 8 cases, expected values written by hand from the spec (not generated by
either side), replayed by `core::taste::the_rust_synthesizer_agrees_with_the_shared_compose_fixtures` and by
`compose.test.ts`. The 45-trait cap case is asserted separately in each language (40 kept, `omitted == 5`, the five
oldest dropped, no pinned trait dropped).

### The panel

- **Desktop:** scope selector (3 options, with what each means and an "excluded" note); traits in context order, each with
  its state, its scope, **`Evidence: N records`** and a status sentence (in context / left out by the cap / set aside by
  a reset / muted: sent to the extractor as "do not conclude"); Pin/Unpin and Mute/Unmute; `In context: X traits, Y
  rules — omitted N by the cap`; Author Rules with add (text, priority, scope) and Retire, retired rules kept in a
  collapsed list; **Reset profile** (everywhere / this document) behind a confirm that says it only moves a date, that
  *"Your edit history and Ghost View evidence are untouched"*, that nothing is deleted, that set-aside traits stay listed
  with their evidence, that muted traits stay muted, that Author Rules stay, and that pinned traits from before are set
  aside too. Cancel writes nothing. Every write goes through the port and the panel re-reads; a write that changed
  nothing says "Nothing to change." An empty profile says nothing has been concluded yet (which is true: see the top).
- **No evidence id is rendered, and there is no link, anchor or `role=link` in the panel** (tested against the DOM).
  The ids are in the data (`traits[].evidence`) for slice C.
- **Browser dev build:** `settingsUnavailableReason()` is `desktop_only`, so the panel renders with
  `data-read-only="true"`, the Settings-style reason ("Desktop only…"), an empty profile, and every button, input and
  select inside a disabled `<fieldset>`; it does not call `tasteProfile`. The memory adapter's `tasteProfile` still
  answers an honest empty profile and every write rejects with `DESKTOP_ONLY`. If the vault failed to open the reason
  is `vault_unavailable`, same rendering.

### Known gaps / risks (not fixed here)

- **Nothing infers traits.** The extraction → `taste_traits` step does not exist; the panel is exercised only with seeded rows.
- **The L3 worker is still not started by the runtime**; the backfill-privacy decision, the shutdown deadline and the
  `l3_jobs` range index from B1 are all still open.
- **Real-window behaviour is unproven.** The panel is tested in jsdom with a fake port; no Tauri window was driven.
- Rust↔DB: `taste_profile` reads one snapshot but `Vault` opens a fresh reader per call (as every other read does).
- `muted_statements` reads settings and all in-view traits per job; fine at 40-ish traits, unmeasured at scale.
- The repo is still not `rustfmt`-clean (pre-existing).

### What slice C must know

**Read path for Ghost View from a trait** (every hop is an existing, tested table; none cascades, none is ever deleted):

```
taste_profile(docId).traits[i].evidence = { lineageIds: [...], txRanges: [[a,b], ...] }     (taste_traits.evidence_json)
  lineageIds[k]  ──►  l3_lineage.lineage_id            (PRIMARY KEY; minted as lin_<tx_first>_<tx_last>_<n>)
                        └─ (doc_id, node_id, tx_first, tx_last, classification, before_state, after_state,
                            inferred_intent, ai_involvement, model_id, created_ms)
  l3_lineage.node_id ──►  nodes.node_id                (birth/death/merge ancestry: parent_id, merged_into)
  (doc_id, tx_first..tx_last) ──►  l1_events           (doc_id, tx_id BETWEEN; index l1_doc_tx)
  (doc_id, tx_first)          ──►  l2_bursts           (UNIQUE (doc_id, tx_first); no FK, rebuild-safe)
  (doc_id, tx_first, tx_last) ──►  l3_jobs             (no FK; job state / partial-result note)
```

`txRanges` are the trait's own pointers into Layer 1 (`observed_from_tx` is where it was derived from); `observed_ms` is
the only field a watermark compares against, never `tx`. A trait that a reset set aside, or a muted one, **still carries
its evidence and still resolves**: `reset_is_a_watermark_not_a_delete` re-reads the cited lineage after a reset.
`evidence_json` is parsed tolerantly (unreadable JSON reads as zero evidence and is never rewritten).

**What does not exist yet for Ghost View:** *no Tauri command returns lineage rows.* `store::lineage::lineage_for_node`
and `GHOST_VIEW_SQL` (B1) are Rust-only. Slice C needs a command such as `lineage_for_node(docId, nodeId)` and a
by-ids read (`lineage_by_ids(docId, ids[])`) for the trait → evidence hop, both on a `query_only` reader, plus ACL and
capability entries like the six above.

**What the context preview must call:**

1. `storage.tasteProfile(docId)` (one read snapshot).
2. `composeTasteContext({ docId: s.docId, globalResetAt: s.globalResetAtMs, docResetAt: s.docResetAtMs }, p.traits,
   p.rules, s.docScope, nowMs)` where `s = p.settings`. The DTO arrays are directly valid inputs (tested), and the
   composer is idempotent over the already view-filtered lists. **`nowMs` is the caller's** (`Date.now()` at the call
   site); the composer has no clock.
3. Show `positive` as what the Main Agent will be told, and `omitted` as "N left out". **Never show `negative` as
   something the Main Agent receives**: it is for the Layer 3 extractor only (the extractor already gets it, via
   `taste::muted_statements`). Under `excluded` both lists are empty by design; say so rather than showing a blank.
4. `p.effective` is Rust's answer to the same question and the fixtures keep it identical to the composer; a preview can
   assert the two agree, which is also a cheap drift alarm.

Other things slice C should not trip over: `TraitStatus` (`in_context | omitted | set_aside | muted`) already says why a
trait is or is not in the context, so Ghost View need not recompute it; writes answer `{ changed, commitSeq }`, not a
`DurableAck`; and the only "doc scope" read is `settings.docScope` on that same response.

## Slice C — Ghost View and the L3 timeline (the reading surface)

Reads what B1/B2 wrote. **No migration, no new extraction, no model call, no margin UI, no proposals.** The L3 worker is
still not started by the desktop runtime (B1 item 5, unchanged), which matters a great deal for what a writer sees: see
"Phase 3 status" at the end.

### Exit-criteria commands (final tree; run bare, nothing piped)

| # | Command | Exit | Evidence |
|---|---|---|---|
| 1 | `cargo test --manifest-path src-tauri/Cargo.toml` | `0` | **171 unit** (153 prior + **18** `store::ghost`) + 1 integration + 1 `compile_fail` doctest; no warnings |
| 2 | `npm test` | `0` | Vitest: **28 files, 306 tests** (246 prior + **60**: 23 `core/lineage/ghost.test.ts`, 20 `app/ghost.test.ts`, 7 `editor/gutter.test.ts`, 10 `app/milestones.test.ts`) |
| 3 | `npm exec tsc -- --noEmit` | `0` | no output |
| 4 | `npm run build` | `0` | `tsc --noEmit` + Vite 8.4.1; the >500 kB chunk warning predates Phase 3 |
| 5 | `cargo check --manifest-path src-tauri/Cargo.toml --features desktop` | `0` | zero warnings |
| 6a | `npm run tauri build -- --debug` | `0` | **vacuous** (0.23 s, "target filter `bins` … no targets matched; this is a no-op"): proves nothing about Rust, as B1/B2 found |
| 6b | `npm run tauri build -- --debug --features desktop` | `0` | the real one: recompiled `stet` in 10.94 s, binary rewritten (mtime 20:28); `permissions/autogenerated/` gained `lineage_for_node.toml`, `lineage_index.toml`, `lineage_paragraph_map.toml` |

**Migration / schema: untouched.** `git diff` over `src-tauri/migrations` and `src-tauri/Cargo.lock` is empty; `0001`–`0004`
are not edited and there is no `0005`. `store::ghost::slice_c_needs_no_migration…` pins `latest_version() == 4` and runs all
three reads on a database migrated by the app's own migrator. The one `Cargo.toml` change is a *dev-dependency* feature
(`rusqlite = { features = ["hooks"] }`, for SQLite's authorizer in tests); it adds no crate, so the lock did not move.

**Not run:** nothing was driven in a real Tauri window. Every UI claim below is jsdom + a fake bridge. I did not look at
the new CSS (`.ghost-view`, the history ring in the gutter, the milestone chips) in a browser, so spacing and contrast are
unreviewed.

**An accident, disclosed.** Mid-slice I ran a stray `git stash -q` appended to a test command; it moved every tracked
edit into the stash and I noticed from the file-change notices. I ran `git stash pop` immediately (clean, no conflicts,
stash dropped). I then re-grepped the key edits, and every exit-criteria row above was run *after* it, on the restored
tree. Nothing was committed.

### Mutation checks (each reverted; the table above is the unmutated tree)

| Mutation | Caught by |
|---|---|
| walk: disable the forward `merged_into` edge | `a_deleted_and_merged_paragraph_returns_the_survivor_chain`, `merging_into_a_survivor_also_brings_in…` |
| walk: disable the `parent_id` edge | `the_tail_of_a_split_returns_the_parents_lineage_too`, `this_walk_is_a_superset_of_b1s…`, `a_cycle_in_bad_data_terminates` |
| paragraph map: pick the *earliest* row as "last" | `the_paragraph_map_counts_40_rows_over_10_paragraphs…` |
| paragraph map: select `before_state` | the same test (the authorizer sees the read) |
| Ghost View: show live text for a gone paragraph | `shows what it became, says plainly that its text is gone…`, `a paragraph that was simply deleted…` |
| Scrubber: always render the L3 button | `with NO milestones: only L1 and L2 exist…`, both integration tests |
| model: drop the `split_from` state | 3 tests: `a split child with no rows of its own…`, `the four states are four different values`, `'created by a split from ‹para›'…` |

(The three TS mutations were applied together and produced 8 failures: 2 + 3 + 3 for the rows above, in order.)

Not mutated: the poll, the gutter keyboard handler, paging bounds, `aiStateOf`'s key rule beyond its unit tests.
One real bug was found by a test I wrote for it: in a parent/merge cycle `buildGhostModel` listed a paragraph twice
(a duplicate React key); fixed in `successorsOf`.

### The three commands (read-only; ACL'd and registered in `build.rs`, `desktop.rs`, `capabilities/default.json`)

| Command | Args | Answers |
|---|---|---|
| `lineage_for_node` | `docId, nodeId` | `{ nodeId, lineage: [row…], nodes: [node…] }`; a row carries `lineageId, nodeId, txRange, classification, beforeState, afterState, inferredIntent, aiInvolvement, modelId, createdMs`; a node carries `witness` (`alive`/`merged_into`/`deleted`), `bornKind, bornTx, parentId, splitFrom, mergedInto, endTx, lineageCount` — **no text field** |
| `lineage_index` | `docId` | `[{ lineageId, nodeId, txFirst, classification, highFriction }]`, `tx_first` order |
| `lineage_paragraph_map` | `docId` | `[{ nodeId, lineageCount, lastClassification }]`, `node_id` order |

Each opens a `query_only` reader through the vault, takes no key, makes no model call, never touches the write queue.
`doc_id` and `node_id` are validated at the boundary (`validate_node_id`: `n_` + 12 of `[0-9a-z]`). An unknown paragraph or
document answers empty, not an error. `store/ghost.rs` is held to "no write" three ways: a test reads its source for
`INSERT/UPDATE/DELETE/…`, all three reads run on a connection with `query_only` on (a control proves that connection
really refuses a `DELETE`), and every function takes `&Connection`.

### Decisions I made that you may want to overrule

1. **The walk is not B1's `GHOST_VIEW_SQL`; it has one more edge.** Your contract says a deleted-and-merged paragraph
   returns the survivor chain, i.e. `merged_into` *forward*. B1's SQL only goes `parent_id` up and `merged_into`
   *backwards* (what was merged into me), and B1's own test asserts the merged-away node "still shows only its own", which
   I may not weaken. So `store::ghost` has its own CTE (`parent_id` up, `merged_into` forward, `merged_into` back) and B1's
   function is untouched. A test proves mine is a superset of B1's for six paragraphs of mixed shape.
2. **Merging pulls in siblings.** Because the walk goes forward to the survivor and then back down `merged_into`, opening
   C (merged into B) also shows E, which was merged into B too. I think that is "what became what" (C and E became B), and
   the model labels those entries `absorbed`, but it does mean one paragraph's view carries another's history.
3. **Every gutter dot opens Ghost View, not just the history ones.** You said the lineage mark "opens Ghost View"; but the
   split-from and no-history empty states are reachable *only* from a paragraph with no rows of its own, so a gutter that
   opened only history dots would make two of your three required empty states unreachable. History dots are a bigger
   ring with the latest classification's glyph, a count in their label, and a keyboard stop; plain dots are a small dot,
   pointer-only. If you want plain dots inert, it is one line in `gutter.ts`.
4. **A milestone scrubs to its `tx_first`**, as written ("scrubs the editor to that `tx_id`"). The index has no `tx_last`,
   so L3 cannot do what an L2 burst chip does (scrub to the *end*). At `tx_first` the replay shows the paragraph just after
   its first edit in the range, not the "after" state Ghost View shows. Adding `txLast` to the milestone is cheap if you
   want the end state.
5. **Markers are in `tx_first` order, not at proportional positions.** "Placed by `tx_first`" is implemented as the
   sort order of chips on the existing chip rail (same shape as L1/L2), with `data-tx-first` on each. Two milestones 3 and
   3 000 transactions apart look the same distance apart.
6. **The `Milestones (L3)` control does not exist with zero milestones** (not disabled, absent), per "only L1/L2 when
   milestones are empty". A writer with AI off never sees L3 and may not know it exists; Ghost View's "No AI configured"
   copy is where that is explained, but only if they click a dot.
7. **"No AI configured" = the *Background* slot is off, names no model, or is a cloud provider with no key.** The Main
   Agent slot is irrelevant (it does not run the lineage layer). Settings that cannot be *read* are `unknown` and show
   "no history yet", not "no AI": we do not claim what we could not check.
8. **"What it says now" is the live frontier text of the paragraph, supplied by `EditorPane`, never derived from lineage.**
   For a deleted or merged paragraph there is no "now" section at all; the survivor's text is never shown as its own
   (tested with a sentinel string that must appear nowhere). The only text a gone paragraph shows is what the extractor
   *recorded*, labelled as a record. Names in the chain (`“…”`) are snippets of the latest recorded text.
9. **The pane polls the two L3 reads every 10 s** on a desktop vault (and on opening L3), because the worker writes out
   of band. It skips the render when nothing changed. A lineage read failure is swallowed (the write log is never
   involved); the gutter and timeline keep what they had.
10. **Existing tests touched, none weakened:** `settings.test.ts`, `taste.test.ts` and `persist.test.ts` got three
    delegating lines for the new port methods (they build `Storage` by hand); no assertion changed. `theme.ts`: the node
    gutter is `1.4rem` wide (was `1rem`) to fit the ring.

### Known gaps / risks (not fixed here)

- **No `doc_id` index on `l3_lineage`, and no migration allowed.** `EXPLAIN QUERY PLAN` (printed by
  `the_query_plans_are_recorded…`): the paragraph map is `SCAN l3_lineage USING INDEX l3_node` (one index-ordered pass,
  no temp b-tree for the grouping, but it visits *every document's* rows and filters `doc_id` per row);
  `lineage_index` is a plain `SCAN l` plus an indexed probe of `l2_bursts` per row; the per-node walk does `SEARCH l USING
  INDEX l3_node` but SQLite builds an automatic index on `nodes(merged_into)` per call (no index on `parent_id` or
  `merged_into`). All three are linear in the lineage/nodes tables. Fine for thousands of rows; **I measured nothing at
  scale.** The fix is a `l3_lineage(doc_id, tx_first)` index in a future migration (B1 also asked for `l3_jobs`).
- `lineage_for_node` is **unbounded**: a paragraph with hundreds of rows returns all of them. No truncation flag exists.
- The Rust↔TS wire shape is proved by a Rust JSON-shape test and by TS tests over hand-written fixtures; there is **no
  shared fixture** (as there is for the taste composer), so the two can drift.
- Ghost View's page position is per-open; reopening starts again at the latest entry.
- Gutter marks apply to the *live* paragraph map: while replaying an old state, a dot for a paragraph that did not exist
  yet is simply absent, and one that has since been merged away is shown only if the replayed state still has it.
- `ai_involvement` is still the model's unchecked claim (B1 gap); Ghost View states it as "you accepted/edited/rejected
  an AI suggestion" with the provenance line "a model’s reading of your edits, not a record of what you meant".

### Phase 3 status

A writer can now open the history of any paragraph. They click the small dot beside it in the margin and a read-only Ghost
View opens beside the editor showing what the paragraph said before, what it says now, the intent a model inferred, how
that edit was classified, and a one-line "what became what" chain (split from this, merged into that, deleted at tx N).
A paragraph that has been merged away or deleted says plainly that its text is gone and shows what it became; it is never
resurrected, and a neighbour's text is never offered as its own. A split-off paragraph with no history of its own shows
its parent's. The timeline gained a Milestones (L3) level, where each marker carries a glyph *and* a word for its
classification, and clicking one replays the editor to that point (read-only, exactly as L1/L2 do) while opening Ghost
View; returning to the frontier restores editing and nothing is written along the way. All of it is read-only by
construction and by test. Settings lets the writer choose a local or cloud model for the background layer (off until
they say so), keys live only in the keychain, the extractor parses model output strictly, and the Author Taste Profile can
be inspected, pinned, muted, scoped per document and reset without ever deleting history.

**What a writer will actually see today is mostly the empty states.** Nothing runs the extractor: the L3 worker is built
and tested but the desktop runtime does not start it (B1 item 5, still open: it needs your call on whether switching a
model on backfills the whole history), and nothing yet turns lineage rows into taste traits (B2). So on a real vault there
are no `l3_lineage` rows, the `Milestones (L3)` control never appears, every gutter dot is the plain kind, and Ghost View
answers "No AI configured" or "No history yet". The reading surface is proved against seeded rows and a fake bridge, not
against a real extraction run end to end.

**Still missing, and Phase 4's:** wiring the worker (and the shutdown deadline and `l3_jobs` index B1 flagged), the
trait-inference step, the margin sidebar with threaded comments and Accept / Modify / Dismiss proposal cards, staleness
and recompute, the Main Agent with `replay_node_lineage` / `get_recent_friction_events`, the Summoned / Active mode
toggle with its cooldowns, and any real-window verification of Settings, the taste panel or Ghost View.
