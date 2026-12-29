# STATUS — DSH-first disk handoff

## Single-Repo Clone-and-Run Daily Driver & 6-Plugin Modular DSH Architecture (2026-12-29)

- **6 Independently Usable DSH Plugins (`plugins/`):** Replaced the monolithic `packages/dsh-plugin-stet` and retired pre-v7 `integrations/dsh` with 6 clean, `engines.dsh: "^0.3.0-rc.4"` lockstep plugins:
  - `plugins/dsh-core` (`@stet/dsh-core`, **0 KB browser JS**): Host-only `stet-vaultd` + `/api/stet-v8`, DSH turn capture, `<stet_collisions>`, `stet_field`, embedder backfill, Active Mode, and Cordis `stetHost` service provider.
  - `plugins/dsh-draft` (`@stet/dsh-draft`, `5.3 MB` CM6 + Automerge WASM): native right-panel `sidebarRight` `Draft` tab, `/api/stet-essay` `.md` file bridge, `stet_composition` tools, and cross-plugin `draft-bridge`.
  - `plugins/dsh-console` (`@stet/dsh-console`, **`146 KB`** pure React + SVG, zero CM6/WASM): 4-tab `Stet` Console (Memome Radial Hasse, Field & Arrows, Genesis Census v1, Credo & Wire).
  - `plugins/dsh-focus-monitor` (`@stet/dsh-focus-monitor`): highlight-to-memome attention sensor preferring `stetHost.getSocketPath()` with standalone `vault.sock` fallback.
  - `plugins/dsh-cjk` (`@stet/dsh-cjk`, **`33 KB`**, 100% Stet-independent): offline CJK phrase/pinyin/gloss annotator (`/api/stet-cjk`, `cjk-lexicon.json.gz`, DOM observer, `window.__STET_CJK_BRIDGE__`); `crates/stet-cli/src/cjk.rs` checks `plugins/dsh-cjk/data/cjk-lexicon.json.gz` first.
  - `plugins/dsh-brand` (`@stet/dsh-brand`, 100% Stet-independent): Stet mark, favicons, obsidian/alabaster & gold palette — including burnished gold overrides for `--dsw-alias-label-deep-diving` (`#D4AF37` / `#8E6D18`), `--dsw-alias-label-deep-diving-shimmer` (`#F3DC86` / `#CFA93B`), `--dsw-alias-link`, `--dsw-alias-bg-document-selection`, and `--dsw-alias-trajectory-accent`.
- **Shared Zero-WASM Helpers & Clone-and-Run Tooling (`packages/ui-shared/`, `profiles/`, `scripts/`, `LICENSE`):**
  - Added `@stet/ui-shared` (`v8-field`, `v8-burst-map`, `head-mode`, `cjk-bridge`, `draft-bridge`), `profiles/stet` + `profiles/stet-minimal`, `scripts/{setup,start,check-dsh-compat}.mjs`, root `LICENSE` (MIT), README Quickstart, and generic-first vault discovery in `tools/sync_all.py`.
- **Verification Gates (measured 2026-12-29):**
  - `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings`: **exit 0 (0 warnings)**.
  - `python3 .agents/skills/verify-stet/scripts/verify_stet.py`: **ALL 4 GATES PASSED** (`Gate 1` 7/7, `Gate 2` 4/4 + 7/7, `Gate 3a` `pnpm build` exit 0, `Gate 3b` Vitest 12/12 files, `Gate 3c` **165/165** modular plugin & script tests, `Gate 4a` 0 secret-log matches, `Gate 4b` full `cargo test --workspace` + doctests).
  - `pnpm run check:dsh-compat`: **6/6 plugins in lockstep (`^0.3.0-rc.4`)**, compatible with local `dsh 0.3.0-rc.4`; `dsh --profile stet --dump-config` and `dsh --profile stet-minimal --dump-config` both compose cleanly.

## Stet v8.2 — 3-Plane Architecture (Plane 2 Project Memory, Plane 3 `stet-code`, Code Embeddings/SCIP & Remote Split-Engine MCP) (2026-12-29)

- **Plane 2 — Isolated Project Memory (`crates/stet-vault/src/v8/project.rs`, `v8/{mod,autowire,brief,retrieval,active,mcp_tools,daemon}.rs`, `stet-cli/src/project.rs`, `stet-mcp`):**
  - Added lazy additive tables `v8_project_nodes` and `v8_project_code_refs` inside encrypted `vault.db` (zero `V8_DDL` / `SCHEMA_VERSION_V8` bump; fresh vaults stay clean until first project write), supporting typed engineering notes (`decision`, `architecture`, `invariant`, `postmortem`, `runbook`, `open_question`, `code_note`) with `(project, source_ref)` idempotency, JCS+BIP-340 signing, soft `(file_path, symbol_name, git_sha)` code references, and `supersedes`/`contradicts`/`supports` arrows.
  - Enforced **Plane 1 / Plane 2 separation** via `SliceScope` (`"solo"` default excludes `thought_field_visible = 0` project notes from `search_field`, `query_timeline`, `walk_arrows`, `get_topic_brief`, Author Taste Profile, and Cognitive Profile; `"project:<slug>"` scopes to one project with optional `include_human_prompts`; `"all"` merges both; `stet project promote|demote` toggles individual note visibility).
  - Added CLI (`stet project init|record|brief|list|export-md|promote|demote`, `stet ingest --source gstack`), watermarked Markdown export (`render_project_markdown`), and fail-closed MCP `record_project_note` (hard-enforcing `as_human = false`, `thought_field_visible = false`).
- **Plane 3 — Disposable Per-Worktree Code Engine (`crates/stet-code/`, `stet-cli/src/code.rs`, `stet-mcp`):**
  - Built zero-JVM `crates/stet-code` strictly outside `stet-vault` (no `tree-sitter` in `stet-vault`; `stet-mcp` runtime deps stay strictly `serde` + `serde_json`), with native `tree-sitter` C grammars (Rust, Python, TypeScript/TSX, JavaScript/JSX, Go, C, C++, Java) plus pure-Rust S-expression extraction (`extract/lisp.rs`) for Clojure (`.clj`/`.cljs`/`.cljc`/`.bb`), Common Lisp, Scheme/Racket, and Elisp including Clojure–Java interop calls.
  - Stored disposable unencrypted WAL SQLite DBs in `~/.stet/code/<worktree_hash>.db` tracked by `~/.stet/code/registry.db` with automated opportunistic pruning (`dead worktree`, 30-day TTL via `STET_CODE_PRUNE_TTL_DAYS`, 512 MiB LRU cap via `STET_CODE_MAX_BYTES`, orphan `.db` sweep) on daemon startup and throttled `code_sync`.
  - Exposed dedicated `code.sock` daemon (`stet code daemon|sync|status|prune|search|def|refs|callers|callees|blast|context|embed|import-scip`), `--surface thought|code|all` in `stet-mcp`, and 4 compact Plane 3 MCP tools (`code_search`, `code_symbol`, cross-plane 2-RPC `code_context`, `code_sync`; total **26 MCP tools**).
- **Phase 3 — Semantic Code Embeddings & SCIP Compiler-Exact Upgrade (`crates/stet-code/src/{embed,scip}.rs`, `v8/routing.rs`):**
  - Added `ModelRole::CodeEmbed` (disjoint from prose `ModelRole::Embed`), lazy `sqlite-vec` `code_vec` hybrid RRF search with zero-raw-secret `api_key_env` and zero-argv `curl --config -` HTTPS transport, and pure-Rust protobuf SCIP importer (`stet code import-scip`) upgrading covered files to `source_backend = 'scip'`, `confidence = 'compiler_exact'`.
- **Phase 4 — Remote Split-Engine MCP (`crates/stet-cli/src/serve.rs`, `crates/stet-mcp/src/lib.rs`):**
  - Added fail-closed `POST /mcp` on `stet serve` restricted to `MCP_REMOTE_METHODS` (blocking human-only UI/export routes, enforcing Bearer auth with `--allow-remote`, pinning `as_human = false, thought_field_visible = false` on `record_project_note`), and `stet mcp --remote <url> [--token-env <VAR>]` (eagerly rejecting non-loopback `http://`, keeping `code_*` local on `code.sock`).
- **Verification Gates (measured 2026-12-29):**
  - `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings`: **exit 0 (0 warnings)**; `cargo tree -p stet-vault` has **0** `tree-sitter`/`stet-code` deps; `cargo tree -p stet-mcp --edges normal` has strictly `serde` + `serde_json`.
  - **Gate 1 (`stet-core/v1`):** **7/7** passed (`2.71s`); **Gate 2 (Adversarial JCS):** **4/4** invariants + **7/7** vectors (`2.48s`); **Gate 3a (`pnpm build`):** exit 0 (`1.57s`); **Gate 3b (`pnpm test` Vitest):** **110/110** (`6.50s`); **Gate 4a (secret-log scan):** **0 matches**; **Gate 4b (`cargo test --workspace`):** **467/467 passed across 48 suites** (including `v8_project_memory` **3/3**, `stet-code` **4/4**, `stet-mcp` **5/5**, `three_plane_e2e` **1/1**).
  - **Gate 3c (DSH Plugin Node Tests):** **230/232** passed (`15.17s`); 2 pre-existing failures outside v8.2 changes (`sidecar-host.test.mjs:227` from unstaged `DEFAULT_PAUSE_US` 4s→8s in `burst/types.rs`, and `v8-cutover.test.mjs:302` where `nodes_fts` Porter stemming matches `"drafting"` on the parent doc alongside `"drafted"` on the settled block).

## Memome Subconscious Layer, Lossless Capture, DSH Scoped Sync & Eng Review T1–T9 Closure (2026-12-25)

- **Epigenetic Memome, Markov Crawlers & `stet doctor` (`v8/{memome,crawler,doctor,schema}.rs`, `tools/crawlers/`, `stet-mcp` 18 tools):**
  - Added mutable arrows with `vault_only` ratchet, 5 chromatin mark kinds (`accessibility`, `affinity`, `insulator`, `poised`, `refractory`, with `promote`/`inhibit` polarity) and **Human Epistasis**, Hasse-diagram `memosomes`, 5-species Markov crawlers (`pioneer`, `logician`, `chiasma`, `repair`, `eraser` + `archaeologist => pioneer` alias), unread `subconscious_inbox` (`v8_inbox_markers` + `emit_crawler_finding` supporting custom kinds such as `chinese_gloss`), deterministic `stet doctor [--fix]`, and 4 new fail-closed MCP tools (`get_subconscious_inbox`, `get_memome_strands`, `list_memome_flags`, `set_memome_flag`; total **18 MCP tools**).
  - Added declarative Ribosome crawler harness + `wen` Chinese-thought crawler (`tools/crawlers/{harness,wen}.py`), transactional live-vault schema upgrades for `v8_memome_flags` and `v8_inbox_markers`, and `crates/stet-vault/build.rs` (`STET_BUILD_GIT_SHA` in `health`).
- **Lossless Prompt Capture (`10char`), Native Voice Ingestion (`Stet Voice`), & Materialized Visibility (`review` Passes #1–#4):**
  - Removed lossy 10-char drop threshold (`MIN_USER_CHARS = 1`) with `prompt_signal` read/embed/taste gating, SQL-pushed quote recall, and burst-throttled 1-char sensor/wrap checkpointing (`stet-cli/src/{ingest,sensor,wrap}.rs`).
  - Added native Antigravity `voice_chats/*.json`, strict `<voice_call_context>`, and Codex `<realtime_delegation>` voice ingestion (`modality: "voice"`).
  - Materialized $O(N)$ `v8_node_effective_visibility`, inline `superseded_lineage` in `get_topic_brief`, and exact distinct-arrow vault-wide `canon_hits`/`ghost_hits` summing in `brief.rs`.
- **DSH Plugin `field_state` Timeout Fix & Bounded `ReaderPool` RPCs (`T9`):**
  - Replaced $O(N^2)$ socket string concatenation in `packages/dsh-plugin-stet/host/v8-route.js` with $O(N)$ `Buffer` framing + in-flight coalescing; added native SQL `field_state({ scope: "palette" })` (shrinking 59 MB full-vault payloads 33× to 1.76 MB).
  - Added 4 bounded `ReaderPool` RPCs (`list_top_memes`, `get_nodes_by_ids`, `list_compositions_summary`, `get_session_turns`) in `v8/{mod,daemon}.rs`, refactored `host/v8-ontology.js` to make **0** unbounded `field_state({})` calls, and added the golden fixture eval suite `packages/dsh-plugin-stet/tests/v8-ontology-eval.test.mjs` (`T9`/`R9`/`R11`).
- **GStack Eng Review `T1–T9` Closure (`T2`, `T4`, `T7`, `T8`, `T9`):**
  - **`T2`:** Routed `stet` CLI (`census`, `export`, `import`, `compile`, `backup`, `models`, `doctor`, `crawl`, `flag`, `drone`, `memosomes`, `arrow`) over live `vault.sock` via `try_daemon_rpc` with offline direct-open fallback.
  - **`T4` (`R10`):** Upgraded `stet serve` (`crates/stet-cli/src/serve.rs`) to a bounded `Arc<Vault>` concurrent worker pool (`<= 16` threads, panic-safe slot release, clean drain on `--max-requests`) with a `2s` initial header read timeout.
  - **`T7`:** Made `evaluate_pinned_rule_on_block` (`v8/settle_gate.rs`) positive-contrast-quote aware (`Avoid "utilize"; use "use"`), Unicode word-boundary matched, and exposed `unlinted_semantic_rules` on `PreviewSettleOutcome`.
  - **`T8`:** Deduplicated `v8::sleep::stem_token` → `v8::autowire::stem_word`, aligned `_` → `" "` normalization across Rust `autowire.rs` and JS `v8-ontology.js`, added cross-language meme-normalization vectors in `contract/verify-stet-core-v1.test.mjs`, and removed dead `@tauri-apps/*` deps from root `package.json`.

## Security & Correctness Audit Closure (`stet-vault`, `stet-cli`, `dsh-plugin-stet`, `@stet/trace`, 2026-12-25)

- **Key Isolation, Secret Hygiene & Transport Hardening (`v8/routing.rs`, `v8/daemon.rs`, `v8/privacy.rs`, `v8/embedding.rs`, `host/vault.js`, `host/v8-route.js`):**
  - Enforced strict uppercase `[A-Z_][A-Z0-9_]*` env-var validation blocking `STET_VAULT_KEY_*`, `STET_VAULT_DB`, `STET_IPC_SOCKET`, and raw secret prefixes without echoing rejected values; removed cross-provider `STET_COMPILE_API_KEY` fallback on custom audit endpoints.
  - Cleared `STET_VAULT_KEY_HEX` from `stet-vaultd` process env after vault open; switched macOS Keychain wrapping to `/usr/bin/security -i` over stdin (zero `argv` secret exposure); added `keychain:` sentinel and `STET_VAULT_KEY_FILE` daemon spawning in DSH host.
  - Hardened HTTP/HTTPS clients with CR/LF/NUL rejection, IPv6 `Host:` bracketing, `curl --proto =https --proto-redir =https`, child reaping on stdin error, and HTTPS embedding support.
- **Fail-Closed `vault_only`, `off_the_record` & Visibility Propagation (`v8/schema.rs`, `v8/protocol.rs`, `v8/mod.rs`, `v8/autowire.rs`, `v8/mcp_tools.rs`, `v8/posture.rs`, `v8/settle_gate.rs`, `v8/sleep.rs`, `v8/brief.rs`, `v8/credo_prompts.rs`, `v8/prompt_essay.rs`):**
  - Scoped `staged`/`obfuscated` propagation in `node_effective_visibility` strictly to `parent_id` and `status = 'canon'` `causal`/`structural` arrows while keeping `vault_only` fail-closed across pruned links; guarded `promote_due_staged_nodes_in_tx`, OTR settlement/quote/visibility widening, `dpo_pairs`, `burst_graph`, `export_jsonl`, and semantic vectors on visibility/OTR transitions.
  - Closed bot-proposal oracle leaks with cycle-guarded transitive arrow visibility checks, uniform `PostNotFound` pre-checks, pre-mint citation elevation, and global + policy-aware hourly/open-proposal caps across model rotation.
- **Web UI, CLI, Backup & Editor Safety (`stet-cli/src/{serve,setup,ingest,wrap}.rs`, `web_ui.html`, `packages/dsh-plugin-stet`, `packages/trace`):**
  - Added loopback `Host` (anti-DNS-rebinding), `Origin`/`Sec-Fetch-Site`, and JSON `Content-Type` checks in `stet serve`; eliminated inline `onclick` XSS and fixed multi-turn `create_arrow` threading in `web_ui.html`.
  - Made `stet backup`/`restore` atomic and live-socket-guarded; eliminated Mermaid recursion & UTF-8 panics (`DEFAULT_PROMPTS_ONLY_MIN_CHARS = 10` preserved); refused JSONC overwrite and quoted hook paths in `stet setup`.
  - Hardened Automerge/CM6 surrogate-pair diffs, shredded-doc saves, `onBlur` vs Shred serialization, and async locking across `v8-palette.js`, `v8-panel.js`, `v8-burst-map.js`, `dsh-import.js`, and `active-orchestrator.js`; rebuilt `client.js`.
- **Verification Gates (59 verified findings fixed, 2026-12-25):**
  - `python3 .agents/skills/verify-stet/scripts/verify_stet.py`: **ALL GATES PASSED** (`contract` **6/6**, adversarial JCS **6/6**, `pnpm build` clean, Vitest **107/107**, DSH plugin **198/198**, secret-log scan **0 matches**, `cargo test --workspace` **308/308** including new `v8_security_regressions.rs` & `security_regressions.rs`).
  - `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings`: **exit 0 (0 warnings)**.

## Milestone 1A: Truthful Agent-MCP Loop, Deterministic Mermaid Credo, Prompt-Quote Capture & Tiered Audit Routing (2026-12-24)

- **Layer 2 MCP/Daemon Exposure & Enriched `get_topic_brief` (`v8/credo_prompts.rs`, `v8/daemon.rs`, `v8/brief.rs`, `crates/stet-mcp/src/lib.rs`):**
  - Exposed two new read-only, fail-closed MCP tools (`get_meme_web`, `get_chronology_findings`; total 14 MCP tools) backed by `stet-vaultd` RPCs so Antigravity, Hermes, and Claude Code can inspect standalone `#meme` argument webs, grounding status, provenance-paired contradictions/supersessions, and matching human prompt quotes directly over stdio.
  - Enriched `get_topic_brief` with verified `provenance_role`/`provenance_label`/`traced` on `live_canon` (strictly excluding `unverified` imports), per-`#meme` `grounding`, `authors`, up to 4 provenance-tagged `quote_glosses`, typed `argument_relations` (`stet:*`, `supports`, `contradicts`, `supersedes`, `synthesizes`, `abstracts`), `chronology_findings`, and matching human `prompt_quotes`.
- **Provenance Boundary Integrity (`stet-cli/src/ingest.rs`, `v8/active.rs`, `v8/routing.rs`):**
  - Unlabelled/unverified historical Markdown imports are now signed by a derived `proxy_sim` actor (`import:unverified`) instead of `root_pubkey`, and both `collect_v8_taste_corpus` and `get_topic_brief` explicitly exclude `provenance_role == "unverified"`, keeping Author Taste Profile and `live_canon` strictly free of unverified or model-drafted prose.
- **Deterministic Mermaid Credo DAG Compiler & Prompt-Quote Capture (`v8/credo_prompts.rs`, `stet-cli/src/ingest.rs`, `stet-cli/src/setup.rs`):**
  - `parse_mermaid_credo` + `Vault::ingest_mermaid_credo_atomic` deterministically compile `type: credo` / ```` ```mermaid ```` flowchart DAGs into human-signed verbatim blocks, standalone `#meme` nodes citing scriptural/source witnesses, `stet:thesis_of` root links, `stet:entails` canon arrows, and an immediately queryable `EssayArgumentMap` (zero LLM call, zero truncation).
  - `stet ingest` now supports `--prompts-only`, `--min-chars <N>`, `--hook` (emitting strict `{}` on stdout for native Antigravity `PreInvocation` and Hermes `pre_llm_call` shell hooks), real turn timestamps, and read-only historical backfill via `--source hermes` (`~/.hermes/state.db`) and `--source antigravity` (`transcript.jsonl`).
  - `stet setup` fixes Antigravity's global MCP path to `~/.gemini/config/mcp_config.json`, emits Antigravity `PreInvocation` prompt-capture hooks in `~/.gemini/config/hooks.json`, and adds `--host hermes`.
- **Retrieval Hardening & Persistent Local Embedder (`v8/retrieval.rs`, `v8/brief.rs`, `v8/embedding.rs`, `v8/mod.rs`, `v8/routing.rs`, `stet compile --embed`):**
  - Added inverse-log IDF hub-degree damping (`weight / (1.0 + ln(degree))`) on `#meme` `tagged_with` edges in `walk_arrows` PPR so high-degree generic tags (`#scar`, `#note`, `#draft`) do not bleed across unrelated domains while specific topic memes conduct strongly.
  - Scoped `get_topic_brief` `live_canon` and `open_tensions` via super-hub–gated `topic_core_ids` (`SPECIFIC_MEME_MAX_DEGREE = 12`) so generic tags (`#scar`, `#note`, `#draft`) cannot bridge unrelated nodes into `live_canon` or leak unrelated contradictions into `open_tensions`.
  - Wired `vault_meta['model_routing'].embed` directly into `EmbedderGate` on both `Vault::open` and `set_model_routing` (stripping `ollama/`/`local/` route prefixes automatically) and added `stet compile --embed` so local Ollama `nomic-embed-text` (`http://127.0.0.1:11434/api/embed`) populates `nodes_semantic_vec` out of the box with zero env vars.
- **Portable Privacy-First Prompt Keystroke Sensor (`v8/sensor_trace.rs`, `stet-cli/src/sensor.rs`, `stet sensor`):**
  - Introduces an OS-agnostic, character-free `SensorKeyEvent` (`insert`/`delete`/`paste`/`undo`/`submit` timings only — never logging typed letters) + short-TTL SQLCipher `v8_staged_prompt_traces` staging ring (`stage_sensor_burst` RPC) consumed one-time-only inside `ingest_turns_batch_atomic` to stamp matching `TurnUser` prompts with verified `stet.trace.v1` `trace_root_hash` (`human_traced`) while rejecting pasted dumps and replays.
  - Ships `stet sensor --status`, universal `--backend stdin` (zero OS permissions; works across macOS, Linux, Windows, browser extensions, editor plugins, and PTY wrappers), native `--backend macos` (listen-only `CGEventTap` linked against Apple system frameworks with zero external crates, hard-disabled on `IsSecureEventInputEnabled()`, and strictly scoped to allowlisted apps), and **`stet wrap [--host <name>] [--quiet] [--] <command> [args...]`** (`crates/stet-cli/src/wrap.rs`, zero-permission POSIX PTY wrapper for `hermes`, `claude`, `codex`, `gemini` with finite-state ANSI/VT parsing, bracketed/bulk paste rejection, `ICANON && !ECHO` password suppression, `SIGWINCH` forwarding, and exact child exit codes).
- **Daemon Concurrency, Cross-Process Freshness, Unified Path & `audit` Role (`v8/daemon.rs`, `v8/writer.rs`, `v8/retrieval.rs`, `v8/routing.rs`):**
  - Replaced `Arc<Mutex<Vault>>` with `Arc<Vault>` in `stet-vaultd` so concurrent MCP/UI reads utilize `ReaderPool` without stalling behind slow writes; added SQLite `PRAGMA data_version` external-epoch checks to `ReaderPool` + `TopologySnapshot` so CLI writes immediately invalidate a live daemon's cached topology.
  - Unified default vault/socket auto-discovery across CLI, daemon, and MCP to prefer `~/.dsh/profiles/web/stet/vault.db` when `~/.stet/vault.db` does not exist.
  - Added `ModelRole::Audit` (`stet models set audit ...`, inheriting `compile`'s endpoint/API key env when unset) and routed `audit_essay_chronology` through `HttpChatEndpoint::resolve_for_audit`.

## Role-Based Model Routing (`gate` / `compile` / `audit` / `draft` / `embed`), Headless Remote/Local Compiler & Meme Formulas (2026-12-24)

- **4-Slot Role-Based Model Router (`crates/stet-vault/src/v8/routing.rs`, `host/active-llm.js`, `host/v8-ontology.js`):**
  - Persists explicit per-role model slots (`gate`, `compile`, `draft`, `embed`) inside SQLCipher `vault_meta['model_routing']` (`get_model_routing` / `set_model_routing` RPCs + `field_state.model_routing` + `stet models` CLI).
  - Enforces a hard **no-hijack cost guardrail**: background `compile` and `gate` tasks never silently fall back to the active foreground chat model (`gate` inherits `compile` when unset; `draft` optionally falls back to chat when `allow_chat_fallback_for_draft = true`).
  - Rejects raw secret tokens in `api_key_env` (storing only POSIX env-var identifiers such as `DEEPSEEK_API_KEY` or `OPENROUTER_API_KEY`) and pipes `https://` requests through `curl --config -` over `stdin` so API keys never appear in process `argv`.
- **Headless Remote/Local LLM Ontology Compiler & Structural Meme Formulas (`v8/routing.rs`, `v8/protocol.rs`, `v8/brief.rs`, `v8/sleep.rs`, `v8/autowire.rs`, `stet compile --llm`):**
  - `EnsureMemeRequest.formula` and `extract_meme_formula` store 1-line cross-domain structural pattern formulas on `#meme` hubs (`local_meta_json.formula`, preserving BIP-340 `author_sig` immutability), preserved across `align_memes` duplicate folding and surfaced to assisting agents in `get_topic_brief.active_memes`.
  - `wire_cross_document_ontology_in_tx` deterministically extracts Essay-to-Essay directed `supersedes`, `synthesizes`, `supports`, and `stet:cites` DAG edges from YAML frontmatter (`synthesis_of:`, `supersedes:`, `lineage:`), version series (`v1 -> v7 -> v8 -> v10`), deprecation banners, and progression chains, while protecting `folder/subtopic` wikilink siblings and balanced parentheses.
  - `stet compile --llm [--force] [--limit <N>] [--align]` reads API keys automatically from process env or `~/.env`, samples substantive body paragraphs round-robin across root documents (skipping YAML frontmatter, markdown tables, and editorial provenance banners), runs 4-way concurrent HTTP compilation batches (`std::thread::scope`) with witness-frequency-ranked vocabulary, scores cross-document candidate targets by lexical stem overlap with root essay titles, and emits both block-level arrows and **first-class `#meme → #meme` directed epistemic arrows** (`meme_relations`: `proposed` `supersedes`, `contradicts`, `abstracts`, `synthesizes`, `supports`, anchored to grounding paragraphs via `arrow_witnesses` and resolved across active `aliases`) with `v8_compile_meta` content-hash idempotency (`--force` to recompile) and fail-closed `vault_only` exclusion.
  - `stet compile --synthesize-memes [--force] [--limit <N>]` harvests up to 4 clean verbatim body-prose direct quotes per `#meme` across essays, verifies every returned excerpt character-for-character against `nodes.content` (zero hallucinated human quotes), stores `definition`, distinctive `formula`, and 1-to-1 `quote_glosses` (`{ block_id, essay, quote, translation }`) in `local_meta_json` (`extract_meme_synthesis`), wires cross-register equivalent formulations as `proposed` `associative.aliases` arrows (`equivalent` / `register_variant`) anchored via `arrow_witnesses`, and surfaces `definition`, `quote_glosses`, and `equivalent_memes` inside `get_topic_brief.active_memes`.
  - `stet analyze <essay_id_or_title> [--force] [--no-audit]`, `stet analyze --audit <essay>`, & `stet analyze --web [essays...]` (`Vault::analyze_essay_argument`, `Vault::audit_essay_chronology`, `Vault::export_meme_argument_web`) decompose readable non-`vault_only` essays purely into standalone raw `#meme` nodes — each carrying a context-free self-contained plain-English `statement` (`local_meta_json.definition`), clear non-filename handle (filtering opaque `YYYY-MM-DD-...` handles), and merged SQLCipher-verified verbatim direct quotes + AI translations (`merge_meme_quote_glosses_in_tx`) citing why the meme exists — while encoding thesis/premise/evidence/objection/rebuttal/concession/falsifier purely as directed associative arrows (`stet:thesis_of`, `stet:premise_of`, `stet:evidence_for`, `stet:objection_to`, `stet:rebuttal_to`, `stet:concession_on`, `stet:falsifier_of`, `supersedes`, `synthesizes`, `abstracts`, `aliases`) stamped with real essay authoring dates (`valid_from = authored_at`, extracted via pure-stdlib `extract_markdown_authored_at_ms` from YAML frontmatter, inline `**Date:**` headers, filenames, or `mtime` fallback in `stet ingest` and resolved live on legacy vaults), **quote-level person/model provenance** (`MemeQuoteGloss.{author_role, author_label, traced, provenance_source}`, `stet ingest --author-role / --model / --author` with derived-actor signing, mixed-speaker inline quote attribution `extract_inline_quote_attribution`, and `#meme` `grounding` status `human_traced` / `human_voiced` / `coauthored` / `model_only` / `external_only` / `unverified`), plus first-class chronological contradiction/supersession/refinement auditing (`contradicts`, `supersedes`, `stet:concession_on`) comparing newer essays strictly against earlier/same-day peer non-`vault_only` essays (`MemeArgumentWeb.chronology_findings`, tagged with `provenance_pair` such as `model vs human` or `human vs human`).
- **Stet Console UI Controls (`packages/dsh-plugin-stet/src/v8-panel.js`, `src/v8-field.js`):**
  - Adds **Model Routing by Role** controls to the `Credo & Wire` Console tab (`gate`, `compile`, `draft`, `embed` route/endpoint/key-env inputs, enable/clear actions, and `Draft chat fallback` toggle), synced live into DSH's `ActiveOrchestrator` and `V8OntologyCompiler` without restart.
- **Multi-Essay Corpus Scaling & Linear `node_effective_visibility` Propagation (`v8/schema.rs`, `v8/protocol.rs`, `v8/autowire.rs`, `stet-cli/src/ingest.rs`):**
  - Replaces the $O(N^3)$ unindexed `OR` recursive CTE in `node_effective_visibility` with a linear $O(V + E)$ directional propagation view (`parent -> child` + bidirectional `causal`/`structural` arrows, auto-upgraded on existing v8 vaults), adds `idx_nodes_kind`, and raises SQLCipher `PRAGMA cache_size` to `32 MiB` (`-32768`).
  - Adds `Vault::ingest_markdown_document_atomic` and `autowire_nodes_batch_in_tx` so Markdown ingestion commits in 1 SQLCipher transaction per file and caches `canon_memes` per transaction (benchmarked on a real 59-essay / ~190k-word Obsidian corpus: `4,248` nodes + `5,223` arrows ingested in `29.9s`, and `stet compile --align` wiring `727` cross-essay stem links, `194` recurring `motif`s, and `15` 3-signal `#meme` alignments in `53.9s`).

---

## DSH Sole-GUI-Head Consolidation & `v8` Completion (2026-12-23)

`@stet/dsh-plugin-stet` (inside DeepSeek Harness) is now the **sole GUI head**, backed by the decoupled headless Rust engine (`crates/stet-vault`, `crates/stet-mcp`, `crates/stet-cli`) and `@stet/trace` (`packages/trace`, unifying the former `pulse` L0 sensor with `trace` provenance under one two-term model: a **`trace`** is a continuous composition stream + Merkle proof, chunked into discrete **`burst`** graph nodes). Both the duplicate standalone desktop clone (`apps/desktop`) and the historical pre-v7 Tauri prototype (`src/`, `src-tauri/`, `index.html`, `dist/`) have been retired, eliminating ~48k lines of duplicate/legacy UI and preventing multi-daemon split-brain.

All remaining Stage 1/2 `v8` product gaps and Stage 3/4 deterministic graph-analysis surfaces have been closed on `main`:

- **L0 + L1 → L2 Burst-to-Graph Compilation & Interactive 2D SVG Map:**
  - `packages/dsh-plugin-stet/src/composer.js` (`createV8TraceBridge`, `mountV8EssayEditor`) merges CodeMirror 6 transaction `edit: { inserted, deleted }`, `block_text`, and `signals` (`enter`, `undo`, `redo`) with `@stet/trace` L0 timings (`ingest_trace` -> `v8_trace_batches`), runs an unref'd `4100ms` idle burst-seal timer, and serializes real Automerge 3.5.0 CRDT binaries (`automerge_doc_base64`) + DAG `head_hash` on `save_essay_draft`.
  - `crates/stet-vault/src/v8/protocol.rs` compiles every sealed human burst into an immutable `staged` (or `vault_only`) `kind = 'snapshot'` (`meta_json.snapshot_role = "l2_burst"`) node, wires sequential `causal.replies_to`, pivot/undo/cut `causal.forks_from`, block-rewrite `associative.supersedes`, and `compilation.compiles_from` on `settle_edition`, extracts deterministic per-burst `#meme` subgraphs splitting surviving `canon_hits` from deleted negative-space `ghost_hits`, and exposes `Vault::burst_graph` (`burst_graph` RPC).
  - `packages/dsh-plugin-stet/host/v8-ontology.js` (`enqueueMintedBursts`) enriches every burst (fluent and high-friction alike) asynchronously with cross-text LLM semantic arrows, and `packages/dsh-plugin-stet/src/v8-burst-map.js` renders an interactive 3-band 2D SVG **Burst & Semantic Map** in the Essay Palette (`◈ Map`) and the 4-tab DSH `Stet` Console.
- **Native `v8` Taste Profile, G1–G4 Active Mode, Motif Promotion & All 4 DPO Sources:**
  - `crates/stet-vault/src/v8/active.rs` ports deterministic `stet.taste.profile.v1` reanalysis (`reanalyze_taste`, `add_taste_rule`, `set_taste_rule_active`, lazy `ensure_v8_taste_tables` preserving `legacy_tables = false` on untouched fresh vaults) and stateful `ActiveModeRunner` phase RPCs (`activePrepare`, `activeAdvanceGate`, `activeCommitDraft`, `activeAbort`, `active_summon`) directly onto `v8::Vault`, wired to `createActiveOrchestrator` and `createTasteReanalysisLoop` in `packages/dsh-plugin-stet/index.js` and `host/v8-route.js`, plus Active Mode & `Reanalyze Voice` controls in `v8-palette.js` and `v8-panel.js`.
  - All 4 `SPEC.md` §4.2 `dpo_pairs` sources (`burst_rewrite`, `ai_rejection`, `human_edit_of_ai`, `branch_prune`) are active; associative arrows reinforce by distinct UTC `session_day` spread; recurring `#meme` pairs across $\ge 3$ root contexts promote to `kind = 'motif'` hubs; due `publish_after` `staged` nodes promote to `public`; and `agent_blocks` human reclaim requires $\ge 12$ non-paste edited chars (or $\ge 25\%$ on short blocks).
- **5-Axis Witness-Cited Cognitive Profile & Cross-Slice Peer Superposition (`v8/mcp_tools.rs`):**
  - `get_cognitive_profile` computes all 5 empirical witness-cited `SPEC.md` §8.2 axes (`divergence_vs_convergence`, `epistemic_friction`, `editorial_instinct`, `ai_posture`, `temporal_plasticity`) with zero `vault_only` leakage.
  - `compute_superposition` supports cross-slice alignment (`mode: "cross_slice"`) between `solo` and verified peer `.stet.jsonl` slices imported via `import_peer_jsonl` (`peer_slice_records`), computing `constructive_memes`, `fault_lines`, and `A − B` differentials.
- **5-Stage Post-Cutover Upgrades Landed (2026-12-23):**
  1. **Cold-Boot CRDT Hydration, Multi-Block Move Lineage & Inline Ghost Scrubber:** `load_essay_automerge` reloads `live_projections.automerge_doc` via `Automerge.load` on cold boot; `LastCutRegister` + `local_meta.block_moves` preserve single- and multi-paragraph cut/paste continuity across `settle_edition`; and the Essay Palette `👻 Ghost` panel scrubs historical checkpoints and resurrects deleted negative-space passages in one undoable click.
  2. **Quote/Citation Provenance & Desktop Trace Modalities:** `cite_external_source` + `+ Cite` drawer mint external quote blocks wired via `supports` / `contradicts` / `synthesizes` / `stet:quotes`; Markdown blockquotes (`> ...`), `dictation`, and `external_file_diff` modalities never inflate `paste_ratio` or contaminate Author Taste Profile diction.
  3. **Async Host Semantic Embedder (`host/v8-embedder.js` + `v8_embedding_meta`):** Matryoshka $\ge 384$-d → unit 384-d background backfill (`list_unembedded_nodes` fail-closed against `vault_only` + `upsert_embedding`) and LRU-cached `query_embedding` in `v8-ontology.js`, preserving offline `hash_embedding_384` fallback without vector-space mixing.
  4. **Stance-Polarity PPR & `align_memes` Sleep Cycle (`field/ppr.rs`, `v8/sleep.rs`):** `ppr_with_stance` classifies recalled nodes into `endorsed`, `contested`, and `superseded` (`WalkNode.stance`, `self_context_partitioned`, `<stet_collisions>`); `align_memes` folds synonym `#meme` hubs via `associative.aliases` + witness pooling and decays aged 1-off noise tags.
  5. **Trace-Stripped Ghost Export, Off-the-Record Scratch Mode & Encrypted Backup (`v8/privacy.rs`, `stet-cli`):** `export_jsonl_full` (`stet export --include-obfuscated-ghosts`) emits trace-stripped, day-coarsened, unlinked `ephemeral_ghost`-signed records for `obfuscated` threads; `set_off_the_record` + `shred_scratchpad` (`🕶 Scratch` / `🔥 Shred`) suppress permanent L0–L2 logging and scrub scratchpads; `stet backup` / `stet restore` create verified SQLCipher `VACUUM INTO` snapshots; and `stet keychain wrap|unwrap|status` wraps `vault.key` in macOS Keychain.
- **`v8.1` Specification & Engine Upgrades Landed (`WP-U1`–`WP-U5`, 2026-12-23):**
  - **`WP-U1` — Homogeneous Daemon-Owned Vector Space (`v8/embedding.rs`, `v8/schema.rs`, `v8/retrieval.rs`):** Dedicated `nodes_semantic_vec` (`vec0`, strictly one `active_embedding_space` neural model) separated from `nodes_vec` (`fnv1a-384-v1` offline fallback, excluding `l2_burst` and `tool_run`), plus daemon-owned `EmbedderGate` (`http://` loopback / `unix://` / `QueryEmbedder`, 128-entry LRU cache, and fail-closed `allow_remote_query_embed` privacy guard) so `stet-mcp`, `stet serve`, and DSH share unified semantic recall without O(N) plaintext hash fallbacks.
  - **`WP-U2` — Macro Retrieval Floor, WAL `ReaderPool` & `TopologySnapshot` (`v8/writer.rs`, `v8/retrieval.rs`):** `DEFAULT_RETRIEVAL_KINDS` excludes raw `l2_burst` `snapshot`s and `tool_run` logs unless explicitly requested; 3-connection read-only SQLCipher WAL `ReaderPool` (`PRAGMA query_only = ON`) eliminates writer-queue contention; `meme_candidates` pushes down to `idx_arrows_target`; and `Arc<TopologySnapshot>` caches compact graph metadata per write epoch with late `Node` hydration.
  - **`WP-U3` — Headless Parity, Rust L2.5 Self-Wiring & `propose_node` (`v8/autowire.rs`, `stet-mcp`, `stet-cli`):** Synchronous zero-LLM `#tag` / `[[wikilink]]` / `[stet_ref]` / `stet://` / canon-meme stem wiring (ignoring code blocks and elevating `vault_only` citations), `stet compile [--align]`, `stet setup --with-hooks`, and `stet-mcp` Tool #11 `propose_node` (`stet-mcp:<model>` `bot`-signed observation nodes with `proposed` arrows, `20/hr` + `model_posture_policies` cap, and zero `TASTE` diction pollution).
  - **`WP-U4` — Non-Destructive Epistemic Briefs (`v8/brief.rs`, `stet-mcp` Tool #12 `get_topic_brief`):** Single-call witness-cited topic synthesis folding transitive `supersedes` chains into `live_canon`, surfacing `open_tensions`, `peer_fault_lines`, `negative_space_signals` (`ghost_hits` + `dpo_pairs`), `pivot_trail`, and `voice_and_posture`, plus `subgraph_watermark`-invalidated `compilation.distills` caching.
  - **`WP-U5` — Topological PPR Lenses & Pre-Settle Gate (`v8/retrieval.rs`, `v8/settle_gate.rs`):** Deterministic `default` | `spar` | `crossover` | `lineage` PPR lenses and `preview_settle_edition` (attribution disclosure for unreclaimed `agent_blocks`, deterministic pinned `taste_rules` lint, active canon `contradicts` check, and `vault_only_collision_hold` blocking silent `publish_after -> public` leaks until `approve_public_promotion`).

### Verified Gate Summary (measured 2026-12-23)

| command | result |
|---|---|
| `cargo fmt --all -- --check` | exit 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 — 0 warnings across `stet-vault`, `stet-mcp`, `stet-cli` |
| `cargo test -p stet-vault` | exit 0 — **260 passed** (including `v8_1_spec_upgrades` 4/4, `v8_retrieval` 14/14, `v8_protocol_editions` 13/13, `v8_schema_identity` 9/9, `v8_mcp_tools` 6/6) |
| `cargo test -p stet-mcp --test stdio` | exit 0 — **2/2 passed** (12-tool surface, `propose_node`, `get_topic_brief`, `lens: "spar"`, fail-closed `vault_only` isolation over live `vault.sock`) |
| `cargo test -p stet-cli --test cli_e2e` | exit 0 — **6/6 passed** (`stet ingest` L2.5 autowiring, `stet compile --align`, `stet setup --with-hooks` zero-key-leakage, `stet daemon`/`mcp`/`serve`) |
| `node --test contract/verify-stet-core-v1.test.mjs` | exit 0 — **6/6 passed** |
| `pnpm exec tsc --noEmit` | exit 0 |
| `pnpm test` (`vitest run`) | exit 0 — **11 files / 102 passed** |
| `node --test packages/dsh-plugin-stet/tests/v8-*.test.mjs` (in-process suites) | exit 0 — **29/29 passed** |

---

## Unified `v8` Protocol (`stet-core/v1`), Three-Audience Distribution & Two-Surface Workbench (2026-12-22)

`main` now unifies the **Stage 2 Two-Surface `v8` Workbench** and the **Three-Audience `stet/v1` Protocol Distribution Ladder** ([`docs/PROTOCOL.md`](PROTOCOL.md)) into a single workspace (`crates/stet-vault`, `crates/stet-mcp`, `crates/stet-cli`, `packages/dsh-plugin-stet`, `packages/stet-bin`, `apps/desktop`, and `contract/`):

- **Three-Audience Distribution Surfaces:**
  - **Tier 3 — Unified `stet` Protocol Engine (`crates/stet-cli` → `stet` binary):** zero-config `0700`/`0600` vault bootstrap (`stet daemon` with `--idle-timeout-ms`, `stet mcp`, content-addressed idempotent `stet ingest`, `stet census` [`seed` | `status` | `list` | `vote` | `state` | `fork` | `credo` | `diff`], `stet export` / `stet import` [`.stet.jsonl` & Nostr NIP-01], `stet setup` [`claude-code` | `cursor` | `antigravity` | `codex` | `dsh`], and `stet serve` localhost HTTP studio).
  - **Tier 2 — Distributable DSH Plugin (`packages/dsh-plugin-stet` + `packages/stet-bin`):** 5-tier binary resolver (`host/binary-resolver.js`), 5 `@stet/bin-<platform>-<arch>` platform packages + `stage-binaries.mjs`, linked into `$DSH_HOME/profiles/web` alongside `@local/dsh-chat-columns`.
  - **Tier 1 — `Stet.app` Desktop Shell (`apps/desktop`):** dual-mode `DesktopSupervisor` (embedded DSH or standalone localhost `/api/stet-v8` host with constant-time session cookie auth), atomic Essay/Credo `NativeBridge`, and Tauri v2 bundler (`scripts/bundle-desktop.mjs`).
- **Unified Wire, Trace, Nostr, Migration & Cross-Language Conformance:**
  - **`v8::trace` (`crates/stet-vault/src/v8/trace.rs`):** binary SHA-256 Merkle tree (`stet.trace.leaf.v1` / `stet.trace.branch.v1`) and selective-disclosure `TraceInclusionProof` generation/verification.
  - **`v8::nostr` (`crates/stet-vault/src/v8/nostr.rs`):** lossless bidirectional `wire_to_nostr` / `nostr_to_wire` NIP-01 event projection (kinds `4881`–`4884`) and relay WebSocket frame codecs (`EVENT`, `REQ`, `CLOSE`, `OK`, `EOSE`, `NOTICE`).
  - **`v8::census` (`crates/stet-vault/src/v8/census.rs`):** unified 30-prompt *Genesis Census v1* (`T1.01`..`T3.10`, Options A/B) sharing bit-for-bit identical RFC 8785 JCS manifest, prompt, and option IDs with `packages/dsh-plugin-stet/src/v8-census.js`.
  - **Automatic `v1..v6 → v7 → v8` Migration (`crates/stet-vault/src/v8/mod.rs`):** `v8::Vault::open` now automatically runs `store::schema::setup_schema` on `v1..v6` SQLCipher vaults (verified on a copy of the live `v4` `$DSH_HOME/profiles/web/stet/vault.db`) before migrating `v7 → v8`.
  - **Cross-Language Conformance Vectors (`contract/`):** Rust-generated `contract/stet-core-v1-vectors.json` verified by zero-dependency `contract/verify-stet-core-v1.test.mjs` (NIP-06 keys, RFC 8785 JCS, uniform content-addressed `Node` / traced `Node` + Merkle proof / `Delegation` / `Arrow` / `Attestation`, NIP-01 Nostr wrapper, and 30-prompt Census JCS IDs).

### Unified Verification Gate (measured 2026-12-22)

| command | result |
|---|---|
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 — 0 warnings across `stet-vault`, `stet-mcp`, `stet-cli` |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo test -p stet-vault` | exit 0 — **243 passed** (62 unit + `v8_conformance_vectors` 1 + `v8_protocol_editions` 7 + `v8_settle` 7 + `v8_schema_identity` 9 + `v8_retrieval` 12 + `v8_mcp_tools` 6 + `stet-vaultd` RPC dispatch 1 + all legacy suites + 2 doctests) |
| `cargo test -p stet-cli --test cli_e2e` | exit 0 — **5/5 passed** (zero-config `0700`/`0600` bootstrap, Tier 3 privacy gate, 2-vault Census diff + `.stet.jsonl` + Nostr round-trip, idempotent JCS `stet ingest` + `stet setup`, `stet daemon --idle-timeout-ms` + `stet mcp`, `stet serve`) |
| `cargo test -p stet-mcp --test stdio` | exit 0 — **2/2 passed** over real Unix socket |
| `node --test contract/verify-stet-core-v1.test.mjs` | exit 0 — **6/6 passed** (including bit-for-bit Rust ↔ `v8-census.js` JCS ID match) |
| `node --test apps/desktop/tests/supervisor.test.mjs` | exit 0 — **7/7 passed** |
| `node --test packages/dsh-plugin-stet/tests/*.test.mjs` | exit 0 — **164/164 passed** (including real-daemon `v8-cutover.test.mjs` 7/7 and `binary-resolver.test.mjs` 5/5) |
| `pnpm test` (`vitest run`) | exit 0 — **45 files / 501 passed** |
| `pnpm exec tsc --noEmit` | exit 0 |
| `stage-binaries.mjs` & `bundle-desktop.mjs` | exit 0 — `@stet/bin-darwin-arm64` & `Stet.app` bundle manifest verified |

---

## Stage 2 Cutover — `stet-core/v1` Protocol Freeze & Always-Split Two-Surface Workbench (2026-12-22)

The `stet-core/v1` + `stet-trace/v1` wire primitives and the **Two-Surface `v8` User Journey** are now implemented and green across `crates/stet-vault`, `@local/dsh-chat-columns`, and `@stet/dsh-plugin-stet`:

1. **`stet-core/v1` & `stet-trace/v1` in Rust (`crates/stet-vault/src/v8/{identity,signing,protocol,mcp_tools}.rs`, `src/bin/stet-vaultd.rs`):**
   - **NIP-06 Root Key (`m/44'/1237'/0'/0/0`):** `identity::root_secret_key` now derives the root `secp256k1` scalar along standard BIP-32 / NIP-06 hardened & normal steps (verified against official 12-word and 24-word NIP-06 test vectors).
   - **RFC 8785 (JCS) Content-Addressed IDs & `local_meta_json` Split:** `signing::canonicalize_jcs` and `domain_content_id` assign deterministic 64-hex content hashes for `stet.node.v1`, `stet.arrow.v1`, `stet.delegation.v1`, and `stet.attestation.v1`. Mutable UI fields (`ui_state`, `essay`, `title`, `pinned`, `linked_path`, `board`) live in unsigned `nodes.local_meta_json` (updated via `update_local_meta`), leaving BIP-340 `author_sig` permanently valid across UI changes.
   - **Signed `Delegation` & `Attestation` Ledgers:** `ensure_derived_actor` automatically records a root-signed `stet.delegation.v1` row in `delegations`. `create_arrow` and `attest_arrow` (`canon` / `pruned` / `revoked`) record root-signed `stet.attestation.v1` rows in `attestations` and update `arrows.status`, `weight`, witnesses, and `supersedes` `valid_until` retirement.
   - **Non-Destructive Essay Editions & Biometric `stet.trace.v1`:** `save_essay_draft` syncs ordered `(doc_id, block_id, ordinal)` rows on `live_projections`; `ingest_v8_pulse` runs `BurstAnalyzer` into `v8_bursts` and computes `stet.trace.v1` (`edit_span_ms`, `burst_count`, `revision_count`, `paste_ratio`, `trace_root_hash`); `settle_edition` keeps `live_projections` editable in the Palette, reuses unchanged paragraph `block` node IDs, mints traced signed `block` + `snapshot` nodes for changed blocks, and emits `associative.supersedes` arrows retiring prior block outgoing arrows.
   - **Margin Card Resolution + `dpo_pairs` + `v8` DSH Turn Import + `.stet.jsonl` Wire:** `resolve_margin_card` (`accept` / `modify` / `dismiss`) updates `margin_card_proposals` and `live_projections` while recording `human_edit_of_ai` / `ai_rejection` pairs in `dpo_pairs`. `import_dsh_turn` idempotently imports completed DSH turns (`turn_user` + `dsh:<model>` `turn_assistant` with `local_meta_json = {"board":"dsh"}` and `Canon` `causal.replies_to` chain). `export_jsonl` emits canonical JCS lines strictly for the `effective_visibility == 'public'` unpruned closure, and `import_jsonl` verifies every JCS ID and BIP-340 signature under `trust = "untrusted_peer"`.

2. **Surface 1 — Always-Split 2-Column Workbench (`/Users/peterwei/wokshop/dsh/dsh-chat-columns` + `packages/dsh-plugin-stet/src/{v8-palette,composer}.js`):**
   - `@local/dsh-chat-columns` divides the sticky Left Column (`[data-composer-seat]`) into the bounded **Head 1-Off Lexical Prompter** (`flex: 0 0 auto`, `--dsh-prompter-height`), a draggable horizontal `ns-resize` seam splitter with mutual-exclusion collapse toggles (`↑ Shoot prompt · ↓ Craft essay`), and `<div data-stet-workbench-host=""></div>` (`flex: 1 1 0; min-height: 0`), with focus & `⌘B`/`⌘I` guards scoped strictly to the Head Prompter.
   - `@stet/dsh-plugin-stet` portals the **Vault-Global Essay Palette** (`EssayWorkbench`) directly into `[data-stet-workbench-host]` with **zero `conversation.composer` takeover** (both Prompter and Essay stay displayed simultaneously across session switches, with a `[✎ Palette (N)]` inline dock fallback on narrow screens).
   - Mounts real **CodeMirror 6 + Automerge 3.5.0 + `@stet/pulse`** on the active essay tab with 1.2s autosave (`save_essay_draft`), `ingest_v8_pulse` outbox, optional `.md ⇄` disk mirror (`/api/stet-essay`), Visibility pill (`🔒` / `📝` / `🌐`), non-destructive **`Settle`** (`settle_edition`), inline Margin Cards (`resolve_margin_card`), and explicit **`↑ Quote`** / **`📎 Attach Essay`** seam actions inserting `doc_id`, `block_id`, and `anchor_tx_id` into `[data-composer-input]`.

3. **Surface 2 — 3-Tab Sidebar `Stet` Console (`packages/dsh-plugin-stet/src/{v8-panel,v8-census,v8-field}.js`):**
   - **Field & Arrows:** DAG thread tree (hiding `board: "dsh"` chat turns by default behind `[Show DSH turns]`), `traced` / `signed` / `migrated` badges, Visibility selector, `"Open in Palette"`, Prune/Restore, Arrow Canonize/Prune (`attest_arrow`), Vote (`vote_arrow`), and Create Arrow bar.
   - **Genesis Census v1:** 30 deterministic RFC 8785 JCS content-addressed Tier 1–3 prompts supporting Vote (`prefers`/`rejects`), State (`replies_to` / `supersedes`), Fork (`forks_from`), and `"Craft as Essay in Palette"`, with immutable signed Census `meta` surviving `.stet.jsonl` export.
   - **Credo & `.stet.jsonl` Wire:** Live `export_jsonl` Living Credo preview, `.stet.jsonl` / `Credo.md` copy & download, and `import_jsonl` peer signature verification & Credo diffing under `untrusted_peer`.

### Measured Gates (2026-12-22)

| command | result |
|---|---|
| `cargo test -p stet-vault` | exit 0 — **242 passed** (62 unit + 7 `v8_protocol_editions` + 7 `v8_settle` + 9 `v8_schema_identity` + 12 `v8_retrieval` + 6 `v8_mcp_tools` + 1 `stet-vaultd` full RPC dispatch + all legacy suites + 2 doctests) |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 |
| `pnpm test` (`vitest run`) | exit 0 — **45 files / 501 passed** (`@stet/pulse` 84 + `dsh-plugin-stet` src Vitest 16 + legacy 401) |
| `pnpm exec tsc --noEmit` | exit 0 |
| `node --test packages/dsh-plugin-stet/tests/v8-{route,palette,console}.test.mjs` | exit 0 — **12 passed** (156/156 total non-socket Node/JSDOM plugin tests pass inside sandbox) |
| `npm test --prefix /Users/peterwei/wokshop/dsh/dsh-chat-columns` | exit 0 — **13 passed** |

---

## Stage 1 — v8 graph core, MCP and Field foundation (2026-12-22, baseline)

The Stage 1 v8 implementation is now in the workspace, and with `v8Field: true` it is the
**primary head**: `crates/stet-vault/src/v8/` is the v8 engine (`v8::Vault`), while the old
`store::Vault` remains compiled as the legacy v7 test surface and the `v8Field: false` path. This
preserves every v7 test and lets a real v7 SQLCipher file prove the migration without rewriting
20k lines of old WP4 code in the same cut. New code uses `v8::Vault`, `stet-vaultd`, or
`stet-mcp`; the v7 module is not the v8 primary path.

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
  grant checks and the `vault_only`/prune admission gate. `nodes_vec` is backfilled in the
  migration and for newly minted nodes; the vector route recomputes cosine similarity and gates
  below 0.25 so the deterministic local hashing embedder does not recall orthogonal filler.
  `upsert_embedding` remains the host boundary for replacing a node's local vector with a
  semantic-model embedding.
- Review hardening: new v8 nodes and arrows carry a BIP-340 `author_sig` over their immutable
  assertion fields (root and derived authors sign; legacy v7 rows stay `NULL`), and
  `v8::signing::verify_*_signature` checks them. Witnesses from vault-only nodes are filtered out
  of `walk_arrows`/`get_node_subgraph`, and Arrow→Arrow visibility is resolved transitively. A
  canonized `supersedes` arrow now stamps `valid_until` on the target node's outgoing arrows at
  its `valid_from`; proposed supersedes do not retire anything.
- `crates/stet-mcp/`: new stdio MCP server (`2025-11-25` protocol, newline JSON) and the new
  `stet-vaultd` Unix-socket daemon in stet-vault. The MCP server exposes all ten SPEC §10.2 tools:
  `search_field`, `walk_arrows`, `get_node_subgraph`, `replay_node_lineage`,
  `get_recent_friction_events`, `get_taste_profile`, `get_cognitive_profile`,
  `compute_superposition`, `propose_margin_card`, `propose_arrow`. It never opens SQLCipher, reads
  a key, or exposes a human-decision method. `propose_arrow` writes `proposed` with the derived bot
  key. `propose_margin_card` writes the proposal-only `margin_card_proposals` table (content
  immutable, no delete; the v7 `margin_cards` table remains an untouched archive).
- `packages/dsh-plugin-stet/host/v8-route.js` `/api/stet-v8` authenticated route (via the shared
  vault daemon), `src/v8-field.js` pure v8 tree model (branches, merge parents, pruned stubs,
  associative backlinks, live-draft overlay, cycle-safe roots), and the v8 Field panel
  (`src/v8-panel.js`, bundled into `client.js`). `cordis.patch.yml` sets `v8Field: true`.
- **Primary-head cutover (2026-12-22, second pass).** With `v8Field: true` the Host
  (`index.js`) registers only `/api/stet-v8` (plus the vault-independent `/api/stet-essay` file
  bridge): the legacy `createStetRoute` is never created, so no v7 `stet-vault-host` sidecar is
  spawned on `settings.vaultPath`, and the v7 orchestrators, DSH turn import, taste loop and
  `stet_*` DSH tools are not wired. With the flag off the legacy head is exactly as before.
  The browser bundle is one file for both modes: `src/head-mode.js` decides the head from the
  synced Config (`v8Field`) or, failing that, a daemon-free `/api/stet-v8` probe (an allowlist
  `unknown_method` answer proves the route exists); the single `Stet` sidebar entry renders
  `StetRoot`, which shows the v8 Field in v8 mode and the legacy page otherwise (neutral shell
  until decided, so neither head requests the other's vault). The second `Stet Field` tab is gone.
- **v8 write/settle path.** `Vault::settle_live_projections(SettleRequest)` is one writer
  transaction: each live block of a document becomes a new signed `kind=block` node authored by
  the root human, `parent_id = doc_id`, with the document's *effective* visibility (a
  `vault_only` document never mints a readable child), canonical `heads`/`head_hash` taken from
  the projection head, a `settled_from` provenance object in `meta_json`, a canon `contains`
  arrow from the document, and the FTS row — all through the existing `insert_node_in_tx` /
  `insert_arrow_in_tx` rules; nothing existing is ever updated. Then the settled scratchpad rows
  are deleted. A named block with no live row refuses the whole settle (all-or-nothing).
  `Vault::delete_live_projection` discards one draft without minting anything. `stet-vaultd`
  exposes `create_document`, `upsert_live_projection`, `settle_live_projections`,
  `delete_live_projection` (closed, `deny_unknown_fields` params); all four are on the
  `/api/stet-v8` browser allowlist and on no MCP whitelist. The Field panel's composer is this
  flow: "New document" → "Draft under this node" (textarea → `draft` block) → "Save draft" /
  "Save & settle" / "Discard"; migrated v7 blocks show as live drafts under their post and settle
  the same way.

### Stage 1 gate (measured 2026-12-22, after the primary-head cutover)

| command | result |
|---|---|
| `cargo test --workspace` | exit 0 — 234 tests passed (stet-vault lib 60, `v8_settle` 7, v8 schema/identity 9, v8 retrieval 12, v8 MCP tools 6, MCP stdio 2, all legacy suites, 2 doctests) |
| `cargo test --test v8_settle` | 7 passed (settle mints signed immutable children; all-or-nothing block selection; inherited `vault_only`; refusals; discard; searchable through FTS/subgraph; real v7 file migrates and its blocks settle) |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo clippy --workspace --all-targets -- -D warnings` | exit 0 |
| `pnpm -r test` | exit 0 — pulse 84 + dsh-plugin-stet 151 (includes the 7 cutover tests: v8-mode `apply` never registers `/api/stet` or starts the v7 sidecar, v7 mode unchanged, real `stet-vaultd` document → draft → settle → read over the socket, v8-mode `apply` against a shared daemon, real v7 file migrates 7 → 8 then the v7 store refuses it) |
| `pnpm exec vitest run` | exit 0 — 45 files / 501 tests (includes head-mode 6, v8 field-view 6, and the 4 jsdom composer tests that drive create → draft → save & settle / discard / refusal / reader mode against a fake `/api/stet-v8`) |
| `pnpm exec tsc --noEmit` | exit 0 |

The daemon-level tests skip themselves when `target/debug/stet-vaultd` (or `stet-vault-host`) is
not built; build with `cargo build -p stet-vault --bins`. One pre-existing CM6 test
(`tests/client-behavior.test.mjs`) was seen once to fail with `getClientRects is not a function`
while a full `cargo test` ran concurrently on the same machine; it passed on every other run.

`STAGE1_PROPOSAL.md` is the approved design. `stet-mcp` is wired by a config-only
`@deepseek-ai/dsh-mcp-client` row (`serverName: stet`, stdio command `stet-mcp`, env
`STET_IPC_SOCKET` / `STET_VAULT_DB` / `STET_VAULT_KEY_FILE`) rather than duplicate `ctx.tools`
registrations. The v8 daemon may be started by either the plugin Host or `stet-mcp`; it is shared
through the owner-only socket and the existing key never enters a protocol frame or argv.

### Stage 1 remaining gaps (do not start Stage 2 until these are resolved or accepted)

- **The v8 composer is a plain textarea, not the SPEC's CM6 + Automerge 3.5.0 + @stet/pulse
  composer.** Draft → settle is real and tested (the legacy CM6/Automerge code still ships for the
  v7 page only), but a draft's head is the SHA-256 of its text (a content head, not a merge
  frontier) until the Automerge document is wired through the daemon socket, and `live_projections
  .automerge_doc` / `.visibility` stay unused. The Field panel says so in its note.
- **v7-only Host features are absent in v8 mode**, because they only exist against the v7 store:
  the Active Mode and lineage orchestrators, the DSH turn import (`importDshTurn`), the taste
  reanalysis loop, and the `stet_link` / `stet_posts` / `stet_arrows` / `stet_search` / `stet_walk`
  / `stet_context` DSH tools. The agent-facing v8 surface is `stet-mcp`; porting those Host
  features is follow-up work, not a Stage 2 feature.
- **Essay mode still posts to the v7 `/api/stet` route** (`state` / `createPost` / `updatePost`).
  Its file bridge `/api/stet-essay` stays registered in both modes, so in v8 mode the Essay panel
  reports that the Stet host route is unavailable instead of writing; it is not ported to the v8
  write path yet.
- `search_field` keeps its 0.20 default floor: on a tiny corpus RRF scores single-route hits
  below it (observed with 1–2 nodes), so a freshly settled node can need `min_score` lowered to
  appear. Ranking, not correctness — the FTS row is written in the settle transaction.
- The newly registered lineage/friction/taste tools read the v7 auxiliary archives; fresh v8
  vaults legitimately answer `available:false` for history they do not have. `compute_superposition`
  is solo-only (no P2P slices yet), and `get_cognitive_profile` is a deterministic Stage-1 metric
  profile with citations rather than a model-derived five-axis profile. `post_tool_events` and
  `dpo_pairs` are schema-only; `margin_card_proposals` has a writer and no MCP reader.
- The default 384-d vector route is a deterministic local hashing embedder (three signed feature
  buckets), not a semantic transformer model. It is now backfilled automatically and cosine-gated;
  a local model can replace it via `Vault::upsert_embedding` without schema changes; no model
  download or network call is in the write chain.
- v1–v6 vault files must first be opened once through the v7 `store::Vault` (reaching v7) before
  `v8::Vault::open` migrates them; v8 does not duplicate the v1→v7 migration chain.
- The shared daemon does not yet have an idle shutdown or cross-platform socket path; Stage 1 is
  the Unix-socket target used by macOS. `stet-vaultd` exits only with its process/OS session.
- A real UI render/click pass against the installed DSH bundle was not run; the composer flow is
  proven under jsdom (`src/v8-panel.test.mjs`) and the daemon path through the real socket
  (`tests/v8-cutover.test.mjs`). The installed profile must be reinstalled/reloaded to pick up
  the rebuilt bundle. A `stet-vaultd` process started before this pass (12:10, another agent's
  run) was still alive on this machine at the end of it; the tests here start and stop their own.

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
