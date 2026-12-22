# STATUS — Stet Protocol (`stet/v1`) & DSH/Desktop Handoff

## Protocol v1 — Full Buildout (`feat/protocol-v1`, 2026-12-22)

The full three-audience `stet/v1` protocol architecture specified in [`docs/PROTOCOL.md`](./PROTOCOL.md) is implemented and verified across the workspace:

1. **Core Wire & Provenance (`crates/stet-vault/src/v8/protocol/` + `signing.rs`)**:
   - **RFC 8785 (JCS)** canonical JSON serializer (`protocol/jcs.rs`) with UTF-16 code-unit key ordering, ES6 number formatting, and domain-separated SHA-256 digests (`stet.node.v1`, `stet.arrow.v1`, `stet.delegation.v1`, `stet.attestation.v1`).
   - **Immutable vs. local UI metadata split**: `signing.rs` strips mutable UI keys (`ui_state`, `local_*`) before JCS signing so visibility changes (`Vault::set_node_visibility`) and UI state transitions (`Vault::set_ui_state`) never invalidate BIP-340 `author_sig`.
   - **Verifiable Delegation & Standing Attestation (`protocol/wire.rs`)**: `ensure_derived_actor` automatically mints and persists root-signed `DelegationRecord` (`stet.delegation.v1`) envelopes; `Vault::attest_standing` emits root-signed `AttestationRecord` (`stet.attestation.v1`) envelopes and atomically materializes arrow `canon`/`pruned` standing and `supersedes` retirement.
   - **Authorship Trace Provenance (`stet-trace/v1` in `protocol/trace.rs`)**: first-class `signed` vs. `traced` tiers, `TraceCommitment` (`edit_span_ms`, `burst_count`, `revision_count`, `paste_ratio`, `trace_root_hash`), binary SHA-256 Merkle tree (`stet.trace.leaf.v1` / `stet.trace.branch.v1`) with selective-disclosure `TraceInclusionProof` generation/verification, and `SettleRequest.trace` integration.
   - **Cross-Language Conformance Suite (`contract/`)**: deterministic Rust-generated fixture vectors (`contract/stet-core-v1-vectors.json`) independently verified by a zero-dependency Node test (`contract/verify-stet-core-v1.test.mjs`) implementing RFC 8785 JCS, Merkle trace proofs, NIP-01 digests, and pure-BigInt BIP-340 Schnorr `secp256k1` verification.

2. **Transport Ladder & Enzymatic Cold-Start (`protocol/jsonl.rs`, `protocol/nostr.rs`, `protocol/census.rs`)**:
   - **`.stet.jsonl` export/import**: `Vault::export_jsonl` enforces `effective_visibility` (never exporting `vault_only` or arrows touching `vault_only`); `Vault::import_peer_jsonl` verifies JCS digests, BIP-340 signatures, and `Delegation` chains before importing into isolated `<slice_context trust="untrusted_peer">` peer slices.
   - **Nostr NIP-01 projection**: lossless bidirectional `wire_to_nostr` / `nostr_to_wire` event projection and relay frame codecs (`EVENT`, `REQ`, `CLOSE`, `OK`, `EOSE`, `NOTICE`) reusing Stet's `secp256k1` + BIP-340 keys.
   - **30-Prompt *Genesis Census v1***: deterministic content-addressed manifest, 30 prompts across 3 tiers (Tier 1 Calibration & Taste [`staged`], Tier 2 Foundations & Tensions [`staged`], Tier 3 Inner Chamber [`vault_only`]), 90 starter option nodes, 3 response speeds (**Vote**, **State**, **Fork**) + bitemporal `supersedes`, `render_living_credo` (Markdown/HTML/JSONL), and `diff_census_jsonl` cross-mind comparison.

3. **Three-Audience Distribution Surfaces**:
   - **Tier 3 — Unified `stet` Protocol Engine (`crates/stet-cli` → `stet` binary)**: zero-config `0700`/`0600` vault bootstrap with `stet daemon` (including `--idle-timeout-ms`), `stet mcp`, `stet ingest` (turns, Markdown, text), `stet census` (`seed`, `status`, `list`, `vote`, `state`, `fork`, `credo`, `diff`), `stet export` / `stet import` (`.stet.jsonl` & Nostr), `stet setup` (DSH, Claude Code, Cursor, Antigravity, Codex), and `stet serve` (pure-Rust localhost HTTP studio).
   - **Tier 2 — Distributable DSH Plugin (`packages/dsh-plugin-stet/` + `packages/stet-bin/`)**: 5-tier binary resolver (`host/binary-resolver.js`), 5 `@stet/bin-<platform>-<arch>` `optionalDependencies` packages + `stage-binaries.mjs`, auto-wired MCP in `cordis.patch.yml`, expanded 19-method `/api/stet-v8` allowlist, and rebuilt `client.js` featuring the 3-tab `Field` / `Genesis Census` / `Credo & Sync` workspace (`traced` provenance badges, visibility switcher, standing controls, Vote/State/Fork cards, and peer Credo diffing).
   - **Tier 1 — `Stet.app` Full Desktop Client (`apps/desktop/`)**: pure-Node `DesktopSupervisor` (dual-mode embedded DSH or built-in localhost `/api/stet-v8` host with constant-time session token auth), atomic Essay/Credo `NativeBridge`, first-launch Genesis Census desktop web shell, and Tauri v2 staging bundler (`scripts/bundle-desktop.mjs`) with SHA-256 manifest and DSH redistribution license gate.

### Protocol v1 verification gate (measured 2026-12-22)

| command | result |
|---|---|
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 — 0 warnings across `stet-vault`, `stet-mcp`, `stet-cli` |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo test -p stet-vault` | exit 0 — all unit, doc, v7, and v8 suites (`v8_protocol` 8, `v8_retrieval` 12, `v8_schema_identity` 9, `v8_settle` 7, `v8_mcp_tools` 6) passed |
| `cargo test -p stet-cli --test cli_e2e` | exit 0 — 5/5 passed (zero-config bootstrap, Tier 3 privacy gate, 2-vault Census diff + `.stet.jsonl` + Nostr round-trip, ingest + `stet setup`, `stet daemon` + `stet mcp`, `stet serve`) |
| `node --test contract/verify-stet-core-v1.test.mjs` | exit 0 — 6/6 cross-language RFC 8785 JCS, BIP-340 Schnorr, Merkle trace, NIP-01, and Genesis Census ID vectors passed |
| `pnpm -r --if-present test` | exit 0 — `@stet/desktop` 7/7 + `@stet/dsh-plugin-stet` 145 passed (0 failures) + `@stet/pulse` passed |
| `pnpm exec vitest run` | exit 0 — 43/43 files, 494/494 tests passed (including 9/9 `v8-field.test.mjs`) |
| `pnpm exec tsc --noEmit` | exit 0 |
| `node packages/stet-bin/stage-binaries.mjs` & `bundle-desktop.mjs` | exit 0 — platform package & `Stet.app` bundle manifest verified |

---

## Stage 1 — v8 graph core, MCP and Field foundation (2026-12-22)

The Stage 1 v8 implementation is now in the workspace. It is **additive** over the v7 store:
`crates/stet-vault/src/v8/` is the v8 engine (`v8::Vault`), while the old `store::Vault` remains
compiled as the legacy v7 test surface. This preserves every v7 test and lets a real v7 SQLCipher
file prove the migration without rewriting 20k lines of old WP4 code in the same cut. New code
must use `v8::Vault`, `stet-vaultd`, or `stet-mcp`; the v7 module is not the v8 primary path.

### Landed

- `crates/stet-vault/src/v8/`: v8 `SCHEMA_VERSION_V8 = 8`, the unified `actors`,
  `live_projections`, `nodes`, `arrows`, `arrow_witnesses`, `post_tool_events`, `dpo_pairs`,
  `nodes_fts` and sqlite-vec `nodes_vec` schema; an internal root identity/seed table and the
  inherited-visibility view. The `v7 → v8` migration is one transaction (v7 graph archived under
  `v7_*`, actors rekeyed to hex, nodes/projections/arrows mapped, pruned arrows, witnesses, FTS
  built, canonical sorted-head SHA-256 kept in `meta_json`, actual heads preserved).
- Silent BIP-39 24-word / secp256k1 root identity, deterministic HMAC child actors for `bot` /
  `proxy_sim` / `human_accepted_ai`, explicit recovery-phrase export, BIP-340 helpers; tests use
  injected entropy and never touch a keychain.
- `crates/stet-vault/src/field/`: pure weighted RRF (K=60, BM25 / vector / meme weights
  1.0/1.0/0.75, explicit floor), weighted undirected PPR (α=0.85, deterministic convergence and
  lexical tie break), context escaping and `<self_context>` / `<slice_context
  trust="untrusted_peer">` assembly.
- `v8::Vault::search_field`, `walk_arrows`, `get_node_subgraph`, `upsert_embedding`; bitemporal
  active filtering, causal/structural/compilation DAG checks including arrow→arrow pointers,
  grant checks and the `vault_only`/prune admission gate. `nodes_vec` is populated on demand by
  `upsert_embedding`; the 384-d default embedder is a deterministic local hashing embedder (no
  network; a semantic model can replace it through the same boundary).
- Review hardening: new v8 nodes and arrows carry a BIP-340 `author_sig` over their immutable
  assertion fields (root and derived authors sign; legacy v7 rows stay `NULL`), and
  `v8::signing::verify_*_signature` checks them. Witnesses from vault-only nodes are filtered out
  of `walk_arrows`/`get_node_subgraph`, and Arrow→Arrow visibility is resolved transitively. A
  canonized `supersedes` arrow now stamps `valid_until` on the target node's outgoing arrows at
  its `valid_from`; proposed supersedes do not retire anything.
- `crates/stet-mcp/`: new stdio MCP server (`2025-11-25` protocol, newline JSON) and the new
  `stet-vaultd` Unix-socket daemon in stet-vault. The MCP server exposes the four Stage 1 tools
  `search_field`, `walk_arrows`, `get_node_subgraph`, `propose_arrow`; it never opens SQLCipher,
  reads a key, or exposes a human-decision method. `propose_arrow` always writes `proposed` with
  the derived bot key. The remaining five SPEC tools stay unregistered until their owning stages.
- `packages/dsh-plugin-stet/host/v8-route.js` `/api/stet-v8` authenticated route (via the shared
  vault daemon), `src/v8-field.js` pure v8 tree model (branches, merge parents, pruned stubs,
  associative backlinks, live-draft overlay, cycle-safe roots), and a read-only `Stet Field`
  sidebar/main panel (`src/v8-panel.js`, bundled into `client.js`). `cordis.patch.yml` sets
  `v8Field: true`, so a fresh install registers both `/api/stet` (legacy v7) and `/api/stet-v8`.
  Existing v7 tests keep using the legacy route; the new Field panel is additive.

### Stage 1 gate (measured 2026-12-22)

| command | result |
|---|---|
| `cargo test --workspace` | exit 0 — 214 tests passed (includes v8 schema/identity 7, v8 retrieval 9, MCP stdio 1, plus all legacy suites and 2 doctests) |
| `cargo test --test v8_schema_identity` | 7 passed |
| `cargo test --test v8_retrieval` | 9 passed |
| `cargo test -p stet-mcp --test stdio` | 1 passed (real daemon + real stdio subprocess) |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 |
| `pnpm -r test` | exit 0 — pulse 84 + dsh-plugin-stet 142 (includes the 4 new v8 route tests) |
| `pnpm exec vitest run` | exit 0 — 43 files / 490 tests passed (includes the 5 v8 field-view tests) |
| `pnpm exec tsc --noEmit` | exit 0 |

`STAGE1_PROPOSAL.md` is the approved design. `stet-mcp` is wired by a config-only
`@deepseek-ai/dsh-mcp-client` row (`serverName: stet`, stdio command `stet-mcp`, env
`STET_IPC_SOCKET` / `STET_VAULT_DB` / `STET_VAULT_KEY_FILE`) rather than duplicate `ctx.tools`
registrations. The v8 daemon may be started by either the plugin Host or `stet-mcp`; it is shared
through the owner-only socket and the existing key never enters a protocol frame or argv.

### Stage 1 remaining gaps (do not start Stage 2 until these are resolved or accepted)

- The **existing `Stet` panel and `/api/stet` route still run the v7 store**. The new `Stet Field`
  panel is the v8 thread view; it is read-only. The v7 panel's active composer has not yet been
  re-pointed to `live_projections`/`v8::Vault` settlement and the v8 visibility/publish controls;
  that is the last primary-head cutover, not a Stage 2 feature.
- **Both routes currently resolve to the same `vaultPath`.** The v8 daemon migrates a v7 file to
  `user_version=8` in place, after which the v7 store refuses it (`SchemaVersion`). Until the
  composer cutover above is done, using the v8 panel or `stet-mcp` disrupts the legacy panel.
- Five tools from the SPEC surface (`replay_node_lineage`, `get_recent_friction_events`,
  `get_taste_profile`, `get_cognitive_profile`, `propose_margin_card`) are deliberately not
  registered until Stage 2/3 back them with tests. `post_tool_events` / `dpo_pairs` CRUD APIs are
  schema-only in this slice.
- The default 384-d vector route is a deterministic local hashing embedder, not a semantic
  transformer model. A local model can replace it via `Vault::upsert_embedding` without schema
  changes; no model download or network call is in the write chain.
- v1–v6 vault files must first be opened once through the v7 `store::Vault` (reaching v7) before
  `v8::Vault::open` migrates them; v8 does not duplicate the v1→v7 migration chain.
- The shared daemon does not yet have an idle shutdown or cross-platform socket path; Stage 1 is
  the Unix-socket target used by macOS. `stet-vaultd` exits only with its process/OS session.
- A real UI render/click pass against the installed DSH bundle was not run (the bundle was rebuilt
  and headless registration tests pass). The installed profile must be reinstalled/reloaded to
  pick up the updated bundle and `v8Field: true`.

The legacy v7 notes below remain the implementation record for WP2–WP4 and for the still-green
v7 store tests; they are not a description of the v8 primary path.

**Revised 2026-12-20. Read this before any other doc for what is actually on disk.**
Working branch: `main`. **WP0, WP1, WP2, and WP3 are complete. WP4's deterministic/headless test
floor is green: taste, semantic lineage, the Active Mode recipe/guardrail runner, manual sweep,
persistent margin cards, the runner↔card bridge, the scripted end-to-end gate, and the deterministic
reanalysis due policy, the host startup/interval timer, the manual reanalysis button, and the host
DSH-llm Active Mode orchestrator, and the semantic-lineage classifier are implemented. A
live-provider smoke test, L1 burst facts, and manual-summon UI wiring remain.**

The active plan is the DSH-first core rebuild: `@stet/pulse` → `stet-vault` → `dsh-plugin-stet`.
Hermes and `stet-mcp` are deferred and have no active workspace package. The old implementation under
`src/` and `src-tauri/` is migration material, not an implementation of the new contracts.

## WP4 progress — current (partial WP4)

The deterministic positive-voice half of the Author Taste Profile, the semantic-lineage
classification record/parser/storage, the in-memory recipe/guardrail runner, persistent margin
cards, and the scripted end-to-end gate are implemented. The **headless ACTIVE_MODE §6 test floor is
green**. The host card API and DSH Accept/Modify/Dismiss UI are implemented. Reanalysis now runs at
host startup and every five minutes, with a manual **Reanalyze my voice** control. The host now wires
the DSH `llm` route through the sidecar active phase RPCs after `ingestPulse` and classifies
high-friction bursts through the lineage RPCs. A live-provider smoke test, L1 burst facts, and
manual-summon UI wiring remain product integration work.

### Added

- `crates/stet-vault/src/lineage/taste.rs` — pure deterministic full-corpus analyzer
  (`analyze_taste`, `corpus_watermark`): raw non-stopword diction + repeated bigrams with cited
  examples, sentence/rhythm and punctuation style measurements, lexical diversity, evidence summary,
  active explicit rules verbatim, and a stable `sha256:` corpus watermark. No model/network/clock/
  randomness.
- `crates/stet-vault/src/lineage/mod.rs` — exposes the `taste`, `node`, `recipe`, `active`, `runner`, and
  `manual_sweep` modules.
- `crates/stet-vault/src/store/schema.rs` — schema v4 (`SCHEMA_VERSION = 4`) adds v2 `taste_rules`,
  `taste_evidence`, `taste_snapshots`, v3 `lineage_nodes`, and v4 `margin_cards`, their indexes and
  content-immutability triggers. `setup_schema` runs the ordered additive migrations in one
  transaction, then verifies the full schema.
- `crates/stet-vault/src/store/vault.rs` — taste APIs: `add_taste_rule`, `list_taste_rules`,
  `set_taste_rule_active`, `add_taste_evidence`, `list_taste_evidence`, `save_taste_snapshot`,
  `latest_taste_snapshot`, `list_taste_snapshots`, `load_taste_corpus`, and
  `analyze_taste_corpus`. Evidence requires post/node/tx together, validates ownership and the
  recursive vault-only gate; snapshots must agree with parsed `profile_json`; corpus loading excludes
  pruned posts and every `vault_only` descendant, and supports global/project/document scopes.
- `crates/stet-vault/tests/taste_store.rs` — 5 integration tests: v1→v4 data-preserving migration,
  explicit rule/human/scoping/active behavior, append-only evidence checks, snapshot coherence and
  latest selection, and full-corpus privacy/scope filtering + scoped rule inheritance.
- `docs/TASTE.md` — binding positive-voice contract: explicit rules, raw diction, style choices,
  provenance/scope, routine whole-corpus reanalysis and versioned snapshots.
- `docs/CORE_SCHEMA.md` §4.1 — exact v2 taste DDL and migration note.
- `SPEC.md` §4 L3 and `docs/ACTIVE_MODE.md` invariant 4 — positive voice and full-corpus reanalysis are
  now first-class binding requirements.
- `crates/stet-vault/src/lineage/node.rs` — `LineageKind` (five closed kinds), immutable `LineageNode`,
  scripted `LineageModel` trait, bounded `LineageRequest`, fail-closed `parse_lineage_reply`, and
  `lineage_node_from_reply`. Accepted wire shapes: `{"action":"lineage","kind":...,"summary":...,
  "detail":...}` and `{"action":"NO_OP","reason":"..."}`.
- `crates/stet-vault/src/store/vault.rs` — `add_lineage_node` / `list_lineage_nodes`: verifies post,
  burst, and transaction ownership, refuses the recursive `vault_only` closure, and never touches a
  body or node projection.
- `crates/stet-vault/tests/store_floor.rs` — lineage ownership/privacy/lifecycle and a migration +
  raw-SQL immutability check (store_floor now 17 tests).
- `docs/LINEAGE.md` — semantic-lineage request/reply contract and v3 storage rules.
- `docs/CORE_SCHEMA.md` §4.2 — exact v3 `lineage_nodes` DDL.
- `crates/stet-vault/src/lineage/recipe.rs` — profile table (Summoned/Drafting/Revising), exact
  five-recipe precedence, `select_recipe`, and `RecipeContext` predicates for all five recipes.
- `crates/stet-vault/src/lineage/active.rs` — strict Active Mode reply parser + context validation:
  `NO_OP`/one `CARD`, two-sentence limit, exact target/text checks, blank-line rejection, and
  evidence-id attachment validation.
- `crates/stet-vault/src/lineage/runner.rs` — `ActiveModeRunner` / `ActiveModelTransport` with
  in-memory claims, one in-flight arbitration per post, consumed-burst suppression, G1 gate/no-draft
  behavior, G3 tx/text stale drops, G4 3-card budget/90 s cooldown/post mute, and an outcome history.
  The persistence bridge adds `observe_persistent_card`, `link_persistent_card`, `card_draft`, and
  `mark_persistent_card_resolved` for seeding guardrail state and syncing Accept/Modify/Dismiss.
  The async phase API adds `prepare_automatic`/`prepare_manual`/`prepare_claim`, `complete_gate`,
  `complete_draft`, `abort_claim`, `profile`, and `set_profile`; `execute_claim` now delegates to
  those phases so host-mediated gate/draft calls share the same G1–G4 implementation.
- `packages/dsh-plugin-stet/host/active-llm.js` — Gemini-written DSH `llm` single-call helper:
  resolves a per-stage or `agentDefaultModel.currentSelection()` route, calls `prepareCall` then
  `llm.stream` once, accumulates text-delta only, and maps timeouts/aborts/finish errors to
  fail-closed results.
- `packages/dsh-plugin-stet/host/active-orchestrator.js` — Gemini-written single-flight pipeline:
  `activePrepare` → gate model → `activeAdvanceGate` → draft model → `activeCommitDraft`, with
  idempotent `activeAbort` cleanup, AbortSignal cancellation, no retries, and deterministic prompt
  builders for strict §5 JSON. `index.js` now creates it from optional `llm` /
  `agentDefaultModel`, enqueues returned bursts after `ingestPulse`, and cancels on `updatePost`;
  `route.hostCall` bypasses the browser allowlist for host-only phase methods and `onAfterCall` is
  the non-blocking success hook.
- `packages/dsh-plugin-stet/host/lineage-orchestrator.js` + sidecar `lineagePrepare` /
  `lineageCommit` / `lineageAbort` — host-only semantic-lineage pipeline over the same DSH `llm`
  service. It accepts only high-friction bursts, takes before/after text from new
  `change_bytes.lineage_edits` metadata written by `updatePost` / accepted inline cards, uses the
  strict `parse_lineage_reply` boundary, and stores one immutable `lineage_nodes` row. Ineligible
  bursts and transport/parse failures fail closed with no retry. `index.js` enqueues the same
  post-ingest burst ids for lineage and cancels on `updatePost`.
- Stall trigger path: `active_recipe_context` now adds host-wall elapsed time since the burst's
  persisted `created_at` to its `t_end_hw_us` (conservative because storage is not earlier than the
  true end). The orchestrator does one unref'd recheck after `STALL_RECHECK_MS = 20_000` following an
  ingest; that recheck never arms another timer. A two-node Revising post now has a reachable
  `stall_bridge` candidate after the silence interval when the target is not the final node.
- `crates/stet-vault/src/bin/stet-vault-host.rs` — sidecar active-mode state: hydration from stored
  cards, `activePrepare` / `activeAdvanceGate` / `activeCommitDraft` / `activeAbort` host-only phase
  RPCs, `setActiveProfile`, and `state.active_profile`. `activeCommitDraft` persists the validated
  `CardDraft` through `add_margin_card` and links the runner card. Context hydration reads only after
  the export gate; not-yet-live facts stay conservative.
- `docs/RUNNER.md` — runner contract, implemented guardrails, scripted test coverage, and gaps.
- `crates/stet-vault/src/lineage/manual_sweep.rs` — resumable `whole_work_upgrade` sweep: ordered
  node contexts, profile-bypassing manual claims, one card per node, `WHOLE_WORK_CAP = 5`,
  `BudgetPaused`/resume, and `Cancelled` with created cards left in place.
- `crates/stet-vault/tests/margin_card_store.rs` — 5 integration tests: bot-only proposal,
  budget/vault-only refusal, human accepted/dismissed resolution with tx ownership, raw immutability,
  and v3→v4 data-preserving migration.
- `crates/stet-vault/src/store/model.rs` + `store/vault.rs` — `MarginCardStatus`, `NewMarginCard`,
  `MarginCard`; `add_margin_card`, `list_margin_cards`, `count_unresolved_margin_cards`, and
  `resolve_margin_card`. The store rejects >3 unresolved proposals, requires a bot author and human
  resolver, and requires a post-owned `resolution_tx_id` for accepted/modified cards.
- `ApplyMarginCard` + `Vault::apply_margin_card` — single-transaction human Accept/Modify:
  re-validates the human actor, proposed inline-edit card, target text, and vault-only gate; appends
  the human-authored change, replaces the node projection preserving all other nodes, and sets the
  card's `resolution_tx_id` to that change before commit. Any failure rolls back both the change and
  the resolution. `append_change` and card application share `append_change_in_tx`.
- `crates/stet-vault/src/bin/stet-vault-host.rs` + `packages/dsh-plugin-stet/host/route.js` — `state`
  now carries gate-filtered `cards`; new methods `acceptMarginCard` (`{card_id,text?}`: Accept an
  inline diff or human Modify text) and `dismissMarginCard`. Accept validates current `diff.from`,
  appends a human-authored change while preserving all nodes, resolves the card, and records
  positive taste evidence; dismiss records negative evidence. Both are in the browser method allowlist.
- `packages/dsh-plugin-stet/src/plugin.js` — proposed margin cards render under their target post. Inline
  cards show their from→to diff plus Accept, Modify (editable replacement text) and Dismiss; comment
  cards offer Dismiss only. Actions call the host, reload `state`, and Reader Mode hides the cards.
  The rebuilt client bundle includes this UI, covered by the new jsdom action test.
- `packages/dsh-plugin-stet/src/plugin.js` — the header now has an **Active Mode** selector
  (`summoned` default, `drafting`, `revising`) wired to `setActiveProfile`, with `state.active_profile`
  carried through `normalizeState`, pending disable state, and a confirmation notice. This is the
  browser control that can enable automatic Active Mode dispatch.
- `docs/CORE_SCHEMA.md` §4.3 — exact v4 `margin_cards` DDL; `docs/RUNNER.md` notes the persistence
  bridge and host/UI review path, with automatic proposal persistence still unbuilt.
- `crates/stet-vault/tests/wp4_gate.rs` — scripted end-to-end gate: a real synthetic L2 big-delete
  burst is stored, a parsed `abandoned_branch` lineage row is stored, `undo_fork` wins, gate→draft
  produces one card, a gate-in-flight tx change is dropped with zero draft calls, the card is
  persisted, the human accepts it with a real post change, acceptance taste evidence + a taste
  snapshot are recorded, and all body-change rows are proven human-authored.
- `crates/stet-vault/src/lineage/reanalysis.rs` — deterministic due policy (5-minute
  changed-watermark debounce, 24-hour unchanged-corpus re-check, schema/algorithm invalidation,
  manual reason). `Vault::reanalyze_taste_if_due` runs `analyze_taste_corpus` only when due, saves a
  new snapshot, and returns the existing immutable snapshot on unchanged content.
- `crates/stet-vault/tests/reanalysis_schedule.rs` — first pass, changed-corpus debounce, new
  watermark snapshot, daily re-check, and manual no-duplicate behavior.
- `crates/stet-vault/src/bin/stet-vault-host.rs` — `reanalyzeTaste` runs the policy-gated reanalysis
  for global/project/document scopes, or a requested single scope; `manual` re-checks immediately.
- `packages/dsh-plugin-stet/index.js` — startup reanalysis after 1s and a five-minute interval with
  overlap suppression and cleanup through `ctx.effect`; `packages/dsh-plugin-stet/src/plugin.js` adds
  the **Reanalyze my voice** header action and post-action notice.

### Measured gates

| command | result |
|---|---|
| `cargo test -p stet-vault --lib lineage::taste` | 6 passed |
| `cargo test -p stet-vault --lib lineage::node` | 4 passed |
| `cargo test -p stet-vault --lib lineage::recipe` | 3 passed |
| `cargo test -p stet-vault --lib lineage::active` | 4 passed |
| `cargo test -p stet-vault --lib lineage::runner` | 16 passed (includes phase API, manual sweep, Vault-backed card bridge, Drafting routing) |
| `cargo test -p stet-vault --lib lineage::reanalysis` | 4 passed |
| `cargo test -p stet-vault --test wp4_gate` | 1 passed |
| `cargo test -p stet-vault --test reanalysis_schedule` | 1 passed |
| `cargo test -p stet-vault --test sidecar_protocol` | 13 passed |
| `cargo test -p stet-vault --test taste_store` | 5 passed |
| `cargo test -p stet-vault --test margin_card_store` | 5 passed |
| `cargo test -p stet-vault --test store_floor` | 17 passed |
| `cargo test --workspace` | exit 0 — 37 lib tests + 26 burst + 13 sidecar + 17 store + 5 taste + 5 margin-card + 1 WP4 gate + 1 reanalysis + 1 WP2 gate + 2 doctests |
| `node --test packages/dsh-plugin-stet/tests/*.test.mjs` | 70 passed |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo clippy -p stet-vault --all-targets -- -D warnings` | exit 0 |

The 13 sidecar tests include the committed `stet_link`/`proposeEdge` slice (`0275fb6`), not the WP4
taste or lineage rows.

### Still required for the live/product WP4 integration

1. run a real-provider smoke test of the wired gate/draft orchestrator; no non-scripted DSH `llm`
   call has been exercised yet;
2. supply the remaining L1 burst facts: host burst derivation is L0-only, so `cut_check` and
   `loop_breaker` cannot yet arise from composer pulses. Live lineage classification is wired for
   high-friction bursts that carry the new before/after metadata; `stall_bridge` has a real
   post-ingest recheck path (non-final node, Revising profile, 20 s after storage);
3. wire the manual sweep engine to an explicit manual-summon UI action and node-context builder.

## 1. WP3 result (historical)

`@stet/dsh-plugin-stet` is installed in the `web` profile and its `stet` main panel + sidebar launcher
are active. The Host route is registered. The exact host-port contract is in `docs/WP3_HOST_PORT.md`.
The active composer is a real CodeMirror 6 editor bound to an Automerge post document and
`@stet/pulse`; settled posts remain lightweight Markdown. Existing posts can be opened as document
tabs, edited and saved (with stale-base detection), and other posts can be injected into the active
post as a one-transaction text paste.

**Arrows lens (committed 02a3a88).** The Stet panel now has an **Arrows** toggle
over `post_edges`: an `ArrowsLens` lists typed edges by direction, status and rationale and offers a
small `createEdge` form for `tag`, `next` and `starts`. `stet-vault-host` has a `createEdge` method
that mints the edge id, uses the authenticated human actor, and enforces one outgoing `next` and
`starts` per source plus `next`-chain acyclicity. Tests: 33 plugin tests (two new UI tests), 7
sidecar tests (one new end-to-end `createEdge` case), full `cargo test -p stet-vault` green.

**Standing slice (2026-12-20).** `proposeEdge` creates an Arrow as a local bot actor
(child of the local human), so the store records it `proposed`; `setEdgeStatus` is the human's
`canon` / `pruned` decision (it re-checks `next` / `starts` shape when canonizing). The Arrows lens
shows **Canonize** and **Prune** on proposed arrows and **Prune** on canon ones. The Host plugin
registers the agent-facing `stet_link` DSH tool through `ctx.tools`; it calls `proposeEdge` only.
There is deliberately no agent-facing canonize/prune tool. The plugin also tolerates a missing
`tools` service (the route still loads).

**Votes, walks and read tools (2026-12-21).** Schema **v5** appends `edge_votes` and append-only
`edge_walks`; `state` edges now carry `votes: {up, down, score, mine}` and
`walks: {out, in, total}`. `voteEdge` records a human's -1/0/1 vote (0 clears); `recordEdgeWalk`
records an out/in clickthrough. The Arrows lens has Upvote/Downvote, shows score and walks, and its
source/target endpoints record a walk then reveal that post in Thread view. DSH gains the read-only
`stet_posts` and `stet_arrows` tools (query/filter/limit); `stet_link` remains the only agent writer.
The **Threads** view follows canonical `starts` → `next` chains and offers a starts/next builder.
Current tests: 74 plugin tests (including read-tool and UI vote/walk/thread cases) and the full
`cargo test -p stet-vault` suite are green.

### Files added / changed

- `crates/stet-vault/src/bin/stet-vault-host.rs` — JSON-lines vault sidecar: ping, state, createPost,
  updatePost, cueTurn, prunePost, ingestPulse, shutdown. Env `STET_VAULT_DB`/`STET_VAULT_KEY_HEX`;
  stdout protocol only, stderr diagnostics. `updatePost` appends a human change with the caller's
  `base_tx_id` and explicit node projection; stale bases fail with `stale_base`.
- `crates/stet-vault/src/store/{vault,error}.rs` — added `Vault::set_post_visibility` (human-checked)
  for the Prune action; WP2 tests preserved.
- `crates/stet-vault/tests/sidecar_protocol.rs` — 5 real-sidecar protocol/visibility/burst tests.
- `packages/dsh-plugin-stet/{index.js, cordis.patch.yml, package.json, locale/*.json, icon.svg}` — the
  Host plugin + installable DSH bundle metadata.
- `packages/dsh-plugin-stet/host/{route,sidecar,vault}.js` — authenticated `POST /api/stet` route,
  one lazy sidecar per Host, vault/key resolution with 0600 generated key file, disposal.
- `packages/dsh-plugin-stet/client.js` — generated ModuleLoader bundle (5.46 MB, Automerge WASM inlined
  offline); main `stet` panel and `sidebar.panellist` entry; nested thread, Markdown settling, pruned
  stubs, edge flairs, Reply / Prune / Cue Turn, Reader Mode, live status.
- `packages/dsh-plugin-stet/src/{client,plugin,composer}.js`, `vite.client.config.mjs`,
  `build-client.mjs` — editable client source and reproducible build; the composer mounts CM6 +
  Automerge 3.5.0 + `@stet/pulse` only while active, reading live anchors (`doc_id` + node ids) and
  attaching the pulse outbox with ordered retry. Unmount tears down the view, session, timers and DOM.
  Existing-post document tabs, edit-mode Save, and the Inject document picker live here.
- `packages/dsh-plugin-stet/tests/{client-contract,client-behavior,host-route,sidecar-host}.test.mjs` —
  31 tests: module-loader registrations, Markdown escape, tree cycle safety, jsdom CM6 interaction
  flow, real pulse batches, document tabs/edit/save/stale-base recovery, one-transaction injection,
  teardown/failed-draft retention/retry, route envelope, real sidecar round-trip, live burst,
  key-file mode, auth/disposal.
- `docs/WP3_HOST_PORT.md` — shared host-port method and wire contract.

### Installed-state evidence (2026-12-20)

- `plugin_manager install_bundle` → `application: applied`, bundle `@stet/dsh-plugin-stet@0.1.0`.
- `cordis_inspect` `Slots.listSubTree` `main` → occupant key `stet`, active again after the real-CM6
  client rebuild and `set_plugin` recomposition.
- `cordis_inspect` `Slots.listSubTree` `sidebar.panellist` → occupant id `stet`, order 60, active.
- `POST http://127.0.0.1:3080/api/stet` without a session → `401 Unauthorized` (route registered with
  `auth:'required'`; not a 404).
- Profile vault directory exists at `$DSH_PROFILE_DIR/stet` with `vault.key` mode 0600. The DB is
  opened lazily on the first authenticated call.

### Measured tests

| command | result |
|---|---|
| `pnpm --filter @stet/dsh-plugin-stet build:client` | exit 0 — `client.js` rebuilt; repeat build hash-stable |
| `node --test packages/dsh-plugin-stet/tests/*.test.mjs` | exit 0 — **31 passed** |
| `pnpm --filter @stet/dsh-plugin-stet test` | exit 0 — 31 passed |
| `pnpm -r test` | exit 0 — pulse 84 + dsh-plugin-stet 31 |
| `cargo test --workspace` | exit 0 — 26 burst + 6 sidecar + 15 store + 1 WP2 gate + 2 doctests |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo clippy -p stet-vault --all-targets -- -D warnings` | exit 0 |
| `pnpm test` (legacy + WP1) | exit 0 — 42 files, 485 tests |
| `pnpm exec tsc --noEmit` | exit 0 |

### What currently works

- The DSH page can read the encrypted vault through the Host route; it builds the tree from
  `parent_post_id`, renders sorted node text as React-element Markdown, shows pruned stubs with
  children, shows edge flair pills, and exposes Reply / Prune / Cue Turn / Reader Mode.
- Cue Turn calls `cueTurn` and creates an empty child; Prune changes only visibility; replies and
  roots are human-authored changes with nodes; state reflects them.
- The single mounted composer is a real CM6 view bound to an Automerge post doc: edits update
  `doc.body`, paragraph anchors persist, and `@stet/pulse` reads the live `node_id`/UTF-16 range.
  Batches carry the canonical envelope (typing timing, composition, selection, explicit undo/redo
  from CM transactions), flush on interval/blur/manual/detach, and retry in order. Reply pulses bind
  to the parent's live node range; a new root buffers until `createPost` supplies the new post id and
  its first node. `ingestPulse` validates/stores the batch and persists deterministic closed bursts.
- Real-sidecar host tests and jsdom tests cover the flow from CM6 edits → pulse batch → route →
  vault → burst state, plus one-active-composer lifecycle and failed-createPost draft retention.
  Host path/key overrides and wrong-key failure are tested.
- Document tabs in the composer dock open existing non-pruned Stet posts; switching tabs preserves
  per-document drafts. Edit mode loads the post with its existing anchors and saves through
  `updatePost` using a frozen base tx and the current paragraph node projection. A stale base shows a
  recovery message and leaves the editor/draft intact; closing and reopening loads the newer text.
- **Inject document** lists other non-empty Stet posts; selected snapshots are inserted in order at
  the CM cursor in a single `input.paste` transaction, so one undo removes the whole paste. It does
  not create a post or a graph edge.

### WP3 gate result and remaining limits

- **Gate evidence:** plugin loads (active `stet` main + sidebar entry), 31 host/client tests green,
  real-sidecar host route persists a live pulse batch as W3 burst rows, jsdom tests render nested
  posts/pruned stubs and cover Reply, Cue Turn creating a child, Prune, flairs and Reader Mode.
  The exact authenticated browser route and rendered DSH visuals remain unverified (no screen
  capture access); the bundle is active, and route tests use the Host handler + real sidecar.
- Burst derivation from the Host uses L0 pulse events only, attaches every event to the post's latest
  change tx, and has no L1 text-diff stream. `chars_inserted`/`chars_deleted` remain 0 and repeated
  same-node/same-tx/same-close-reason bursts can hit the locked UNIQUE constraint and are skipped.
- Local human actor is a persisted domain-separated sha256 stub, not secp256k1 identity. The vault key
  is a 0600 local key file, not an OS-keychain record. A single Host owns one Vault; a second Host
  opening the same file would bypass the queue.
- Prune is immediate, edge flairs are display-only, all UI copy is English, and Reply pulse events
  are anchored to the parent's existing node range (not the newly created child). Reader Mode
  unmounts the composer and keeps only the text draft; re-opening starts a fresh Automerge doc/session.
- Document-tab open captures the post's current `tx_id`; Refresh alone does not rebase a stale tab,
  so the recovery is close-and-reopen (the error says so). Edit Cancel hides the tab's composer while
  keeping its draft; the tab close button discards it.
- The client bundle contains Automerge WASM base64 (~3.6 MB), making `client.js` 5.46 MB. The Vite
  build prints an `import.meta` warning from an unused Automerge browser-WASM branch; runtime uses
  the inlined base64 initializer.

WP3's code/test gate is complete; WP4 is now unlocked.

## 2. WP2 result (historical)

`crates/stet-vault` now implements the encrypted store and deterministic Layer 2 analyzer. The WP2
headless `cargo test` gate is green.

### Files added

- `crates/stet-vault/src/store/{mod,error,key,model,schema,queries,validate,vault,writer}.rs` — the
  SQLCipher store: injected `Key`, locked `docs/CORE_SCHEMA.md` STRICT schema and triggers, one writer
  thread, `DurableAck`, actors, causal posts/reparenting, associative edges, recursive `vault_only`,
  Automerge changes/snapshots/node projections, validated pulse-batch ingestion and immutable bursts.
- `crates/stet-vault/src/burst/{mod,types,analyzer}.rs` — pure deterministic L2 analyzer with thresholds,
  ordered `BurstEvent` input, incremental `BurstAnalyzer`, full `analyze`, exact `stet.burst.v1`
  DiffSnapshot shape, summary statistics and friction rules.
- `crates/stet-vault/tests/store_floor.rs` — 15 encrypted-store tests.
- `crates/stet-vault/tests/burst_analyzer.rs` — 26 analyzer tests.
- `crates/stet-vault/tests/wp2_gate.rs` — analyzer draft → `Vault::insert_burst` → reload integration.
- `crates/stet-vault/Cargo.toml` — pinned `rusqlite` with `bundled-sqlcipher-vendored-openssl`,
  `serde`, `serde_json`, `thiserror`, `sha2`, `hex`, `tokio` sync and dev `tempfile`.

### Test gate (measured)

| command | result |
|---|---|
| `cargo test -p stet-vault` | exit 0 — **26 burst + 15 store + 1 integration + 2 doctests**; 0 failures |
| `cargo test --workspace` | exit 0 — same stet-vault gate (only workspace member) |
| `cargo check -p stet-vault` | exit 0 |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo clippy -p stet-vault --all-targets -- -D warnings` | exit 0 |
| `pnpm test` | exit 0 — 42 files, 485 tests (unchanged legacy 401 + WP1 84) |
| `pnpm exec tsc --noEmit` | exit 0 |
| `cargo test --manifest-path src-tauri/Cargo.toml` | exit 0 — preserved legacy suite |

### What the WP2 gate proves

- SQLCipher fails to open with no/wrong key; reopen after close reloads rows and bytes identically.
- `journal_mode=WAL`, `synchronous=FULL`, `foreign_keys=ON`, schema `user_version`, and required
  tables/indexes/triggers are checked. In-memory vaults honestly report `journal_mode=memory`.
- The writer is a single FIFO thread; the `DurableAck` only exists after the SQL transaction commits.
  A test holds a conflicting write transaction to prove no ack or visible row arrives early.
- Self-parent and three-node cycles abort on insert and reparent; associative edge cycles are accepted;
  reparenting leaves edges intact; invalid visibility/status values are rejected by the schema.
- Bot-created edges can only be `proposed`; bots cannot change edge status, reparent, or author body
  changes. Humans can canonize/prune proposed bot edges. Actor kind is looked up by pubkey.
- A `vault_only` ancestor gates every descendant through the recursive CTE; reads fail with `VaultOnly`.
- `append_change` assigns AUTOINCREMENT `tx_id` inside the committed transaction, detects a stale
  `base_tx_id`, rejects duplicate hashes, and keeps `post_changes` append-only at the SQL layer.
- Pulse ingestion validates schema, `doc_id`/post, batch sequence continuity, event sequence ordering
  and payload enum shapes. Burst rows are immutable; the store validates redundant columns against
  the snapshot JSON, injects the store-assigned `burst_id`, and serializes that committed snapshot.
- The analyzer covers every closing trigger and precedence order, strict thresholds, cross-burst
  pair exclusion, nearest-rank percentiles, zero-input nulls, rewrite/oscillation windows, rhythm
  and stall friction, incremental-vs-rebuild equality, and no model/network/clock/random references in
  the deterministic path. The integration test persists an actual draft and reloads it from disk.

### Contract notes / known limits

- **Threshold range:** `BurstThresholds::validate()` enforces the `pause_us` 3–5 s range at the settings
  boundary; the pure analyzer accepts any thresholds it is given so stored historical thresholds can
  be replayed. The store validates snapshot columns but does not re-check the `pause_us` range.
- **Draft fields:** `DiffSnapshot.node_id`, `tx_first`, and `tx_last` are optional because L0 anchors
  can be null and pulse events carry no transaction. The host must attach a non-null node and
  enclosing post-change tx ids to each event before persisting; unanchored/tx-less drafts stay drafts.
- **Single writer scope:** the guarantee is per opened `Vault`. Opening the same SQLCipher file through
  two `Vault`s (or raw SQLite) bypasses the queue; the future host must own exactly one writer.
- **Authentication scope:** store authorization uses the supplied pubkey's stored `actors.kind`.
  Cryptographic identity/signature verification and the OS-keychain-backed key lifecycle are host
  responsibilities (WP3+); this crate never calls a keychain. Key bytes are best-effort wiped on drop;
  transient `PRAGMA`/SQLCipher copies are not explicitly zeroized.
- `bursts` rows are immutable through the added `bursts_no_update/delete` triggers. `snapshot_json`
  is re-serialized when the store injects `burst_id`; field values are preserved, formatting/key order
  may differ from the analyzer's draft string.
- `createStetEditor` from WP1 remains separate; the DSH UI head that wires live sensors to this store is
  WP3 and is still locked.

## 3. WP1 result (historical)

`@stet/pulse` is implemented under `packages/pulse/` and its Vitest gate is green. The WP0 scaffold
READMEs are replaced by working code and tests.

### Files added

- `packages/pulse/src/types.ts` — exact L0 envelope, payloads, selection anchors, batch and sink types.
- `packages/pulse/src/pulse.ts` — `PulseSession` / `attachPulse`: event-timestamp µs clock plus explicit
  performance fallback; dwell, positive flight and deferred rollover flight; repeat and Shift handling;
  composition and focus breaks; beforeinput, selection, paste/cut privacy, explicit undo/redo; ring
  threshold, interval, blur, manual and detach flush; explicit contiguous drop ranges under backpressure.
- `packages/pulse/src/automerge/{doc,init,cmBinding,testkit}.ts` — StetDoc schema, slim-WASM `ensureReady`,
  vendored CM6 ↔ Automerge 3.5.0 sync, and test material.
- `packages/pulse/src/anchors/{split,resolve,classify,plan,lastCut,lineage,write,paraField,session,index}.ts`
  — ported pure paragraph/ATX-heading anchor planner, in-change anchor writer and CM state field.
- `packages/pulse/src/codemirror.ts` — CM6 boundary: `createStetEditor`, `attachStetEditor`,
  `stetExtensions`, `anchorPointAt`, `selectionRangeFor`, `ensureReady`, `initDoc`, `loadDoc` and exports.
- `packages/pulse/src/codemirror-pulse.ts` — L0 adapter on CM6 contentDOM plus transaction-annotation
  undo/redo (one record per action; history-kind beforeinput is ignored there).
- `packages/pulse/src/stet-codemirror-pulse.ts` — combined `attachPulseToStetEditor`; reads live anchors
  through `editor.selectionAnchors()` at capture time.
- `packages/pulse/src/index.ts` — package exports; `packages/pulse/package.json` — exports and test script.
- `packages/pulse/tests/*.test.ts` — 8 files / 84 tests covering the WP1 gate.

Root config now includes `packages/pulse` in `tsconfig.json` and its tests in `vite.config.ts`.

### Test gate (measured)

| command | result |
|---|---|
| `pnpm test` | exit 0 — **42 files, 485 tests passed** (401 preserved legacy tests + 84 new WP1 tests) |
| `pnpm exec tsc --noEmit` | exit 0 |
| `cargo test --workspace` | exit 0 at the WP1 gate — scaffold compiled, 0 new tests (WP2 tests are in §1) |
| `cargo test --manifest-path src-tauri/Cargo.toml` | exit 0 — preserved legacy suite still passes |

WP1 new-test breakdown: sensor `pulse.test.ts` 17, CM6 pulse adapter 3, Stet editor+pulse integration 1,
and 62 anchor/Automerge tests across `anchor-plan`, `automerge-doc`, `automerge-init`,
`automerge-binding`, and `codemirror`. The suite uses synthetic DOM-event timestamps for timing and
real Automerge slim WASM for anchor and merge persistence.

### Contract notes / known limits

- **`Anchor.id` addition:** anchor records now carry an explicit `id: A.ImmutableString` in addition to
  the `anchors` map key. This satisfies the new SPEC requirement that a stored `node_id` itself is an
  LWW ImmutableString through merge. `parent`, `end.into`, `born`, `end.kind`, `at`, `schema`, and
  `doc_id` remain ImmutableString values. No other shape departed from the approved plan.
- **Selection nulls:** selection endpoints in a blank-line gap have no live anchor and return `null`
  instead of a fabricated node id. The CM editor's paragraph field settles synchronously; the sensor
  re-reads the range on every capture (never caches it).
- **History policy:** explicit undo/redo is recorded from CM6 transaction annotations in the CM adapter.
  Generic DOM `historyUndo`/`historyRedo` beforeinput maps to history for non-CM surfaces; the CM adapter
  disables that fallback so one human action is one record. Cause is `command` for CM transactions.
- **Rollover timing:** a rollover keydown initially has `flight_us: null, rollover: true`; if the
  previous key's keyup arrives before that batch is accepted, the flight is resolved (negative) in the
  buffered record. Accepted records are never rewritten.
- **Scope:** the sensor supports all four adapter labels and attaches to any opted-in EventTarget. Only
  CodeMirror 6 has a dedicated transaction/history adapter in WP1; textarea/DSH-slot/tauri-webview
  surfaces can use generic `attachPulse` plus their own live anchor range provider. No OS-wide hook,
  network, storage, or OS keychain is used by `@stet/pulse`.
- `createStetEditor` does not install CodeMirror history; pass `extensions: history()` so explicit undo is
  an observable user event. The browser `?url` WASM branch is retained but only Node was exercised.
- The preserved legacy suite (401 tests) is not evidence for WP2–WP4; its old schema and recipe order
  remain migration material. At the WP1 gate WP2 was the next locked package; it is now complete — see §1.

## 4. What is actually on disk and what is not

| area | status |
|---|---|
| WP0 docs | complete: `SPEC.md`, `docs/PULSE_SCHEMA.md`, `docs/CORE_SCHEMA.md`, `docs/ACTIVE_MODE.md`, this file |
| `packages/pulse` | **WP1 complete** — L0 sensor, CM6/Automerge boundary, 84 tests |
| `crates/stet-vault` | **WP2 complete + WP4 taste/lineage/runner/card foundation** — SQLCipher store, burst analyzer, schema v4 ledgers, deterministic full-corpus analyzer, lineage parser/storage, guardrail runner with manual sweep and persisted-card bridge, persistent margin cards; 26 lib + 26 burst + 8 sidecar + 17 store + 5 taste + 3 margin-card + 1 WP2 gate + 2 doctests |
| `packages/dsh-plugin-stet` | **WP3 complete** — installed DSH head, real CM6+Automerge+pulse composer, document tabs + one-step doc injection, host route/sidecar, 31 tests |
| legacy `src/` + `src-tauri/` | preserved old phase implementation; migration source only, not WP1–WP4 acceptance |
| Hermes / `stet-mcp` | **deferred, not active**; old code in `src-tauri/src/{bridge,mcp}.rs` is legacy and excluded from the new workspace |
| `apps/desktop` | deferred placeholder only |

The old `integrations/dsh` directory is the prior trace-only DSH integration; it is not the new
`packages/dsh-plugin-stet` and is not part of the active core-first path.

## 5. Next step — continue WP4

The deterministic taste foundation (schema v2, rules, evidence, snapshots, full-corpus scanner) is
implemented and tested. **WP4 (semantic lineage, guardrails, Ghost View / margin cards) is in
progress.** Its remaining gate:

1. Implement semantic lineage classification and all four Active Mode guardrails from
   `docs/ACTIVE_MODE.md`, using the now-existing taste evidence/rules.
2. Add the E2E typing → L2 → L3 → taste → gated Active Mode card plus staleness-drop test.
3. Add routine reanalysis scheduling around the `taste_snapshots` watermark; expose Summon/margin UI.
4. Close the remaining WP3 observations (authenticated browser flow, Host L1 diff stream) alongside
   or before WP4; do not treat tests as visual proof.
5. Record exact commands/results here and commit the green WP4 gate.

Canonical WP details live in `SPEC.md` §7. The delegation fallback chain and disk-handoff rules remain
in force; a future worker must leave commands/results here, not only in its message.
