# Stet Security & Threat Model (`stet/v1`)

**Status:** Active across `crates/stet-ipc`, `crates/stet-vault`, `crates/stet-code`, `crates/stet-mcp`, `crates/stet-cli`, `packages/trace`, `packages/ui-shared`, and `plugins/dsh-{core,draft,console,focus-monitor,cjk,brand}`.
Read alongside [PROTOCOL.md](./PROTOCOL.md), [TASTE.md](./TASTE.md), and [SPEC.md](../SPEC.md).

This document defines **what Stet protects**, **where the trust boundaries sit**, and **what is explicitly out of scope** so contributors and coding agents make sharp local-first security decisions without adding enterprise cloud ceremony.

---

## 1. Protected Assets

1. **Root Identity Secret (`secp256k1` / BIP-39 / NIP-06 `m/44'/1237'/0'/0/0`):**
   - Signs human `Node`, `Arrow`, `Delegation`, and `Attestation` wire envelopes (`stet-core/v1`).
   - Compromise allows permanent impersonation of the human operator across `.stet.jsonl`, Nostr relays, and P2P peers.
   - Connected agents and tools use deterministically derived child keys (`HMAC-SHA256` with `bot`, `proxy_sim`, or `human_accepted_ai` roles) authorized by a root-signed `Delegation`, keeping the root scalar isolated inside `stet-vault`.
2. **`vault_only` Private Graph & Raw Biometric Trace Ledger (SQLCipher `vault.db`):**
   - Includes Tier-3 Census ("Inner Chamber") nodes, `staged` scratchpads (`live_projections`), raw keystroke dwell/flight timings, pauses, typos, deleted text (`ghost_hits`), `burst_rewrite` `dpo_pairs`, and SQLCipher encryption keys.
   - **Inherited-visibility closure:** any arrow, compilation edge, or `taste_evidence` citation touching a `vault_only` node inherits `vault_only` restrictions and must never leak into public exports, taste corpus scans (`load_taste_corpus`), or unauthenticated surfaces.
3. **Authorship & Epistemic Standing Integrity (`signed` vs. `traced`, `canon` vs. `proposed`):**
   - Distinguishing lived human writing (`stet.trace.v1` commitment + `author_role = "human"`) from delegated agent output (`bot`) and unverified peer slices.
   - Protecting the Author Taste Profile (`TASTE.md`) from voice-poisoning: raw AI, quoted, or imported text must never be ingested as positive `human` diction evidence by default, and no inference may delete or invert explicit `taste_rules`.

---

## 2. Four Hard Trust Boundaries

### B1 — Local Storage, 3-Plane Isolation & Logging (`stet-vault` / `stet-code` / `stet-ipc`)
- **At-rest encryption & Keychain hygiene:** `vault.db` (Planes 1 & 2) is encrypted via bundled SQLCipher. Never create sidecar SQLite databases, JSON caches, or temporary files containing unencrypted `vault_only` prose, raw keystrokes, BIP-39 mnemonics, or SQLCipher passphrases. macOS Keychain wrapping pipes secrets strictly over `/usr/bin/security -i` `stdin` (never `-w` in `argv`); `STET_VAULT_KEY_HEX` is scrubbed from `stet-vaultd` process env after vault open; `stet-ipc::http` enforces uppercase POSIX `api_key_env` validation blocking `STET_VAULT_KEY_*`, `STET_VAULT_DB`, `STET_IPC_SOCKET`, `STET_CODE_IPC_SOCKET`, and raw secret prefixes, pipes HTTPS payloads strictly via zero-tempfile `curl --config -` stdin, and refuses to send Bearer tokens over non-loopback `http://`.
- **3-Plane isolation:** Plane 2 project memory (`v8_project_nodes`, `slice_id: "project:<slug>"`, `thought_field_visible = 0` by default) never contaminates Plane 1 personal prose, Author Taste Profile, or Cognitive Profile; `record_project_note` over MCP hard-enforces `as_human = false, thought_field_visible = false`. Plane 3 disposable code indexes (`~/.stet/code/*.db`, `code.sock`) contain zero vault keys or personal prose and live strictly outside encrypted `vault.db`.
- **Off-the-record & mutable-edge `vault_only` ratchet:** `off_the_record` scratchpads suppress permanent L0–L2 logging and fail closed against settlement/quoting/visibility widening. Direct mutable-arrow updates/deletes (`stet arrow`) enforce a strict `vault_only` ratchet (never widening effective visibility of private closure) and preserve **Human Epistasis** (human-pinned chromatin flags and canon attestations cannot be overridden by crawlers or bots).
- **Zero-keystroke-content sensors (`stet sensor` / `stet wrap`):** `stet wrap` suppresses capture whenever the child PTY sets `ICANON && !ECHO` (password/secret prompts), and `stet sensor` hard-disables on macOS `IsSecureEventInputEnabled()`.
- **Localhost HTTP studio (`stet serve`) CSRF & concurrency boundary:** Enforces loopback `Host` (anti-DNS-rebinding), same-origin `Origin` / `Sec-Fetch-Site`, and `Content-Type: application/json` on `POST /api/stet-v8`, scrubs `?token=` via `history.replaceState`, and dispatches requests across a bounded `Arc<Vault>` worker pool (`<= 16` threads, `2s` initial header read timeout).
- **Single-writer daemon routing & live-restore guard:** CLI commands (`census`, `export`, `import`, `compile`, `backup`) route over `vault.sock` when `stet-vaultd` is active; `TopologySnapshot` pairs `(writer.epoch, PRAGMA data_version)` for cross-process coherence; `stet restore` refuses to overwrite a vault while `vault.sock` is live.
- **Log & error hygiene:** Never emit mnemonics, passphrases, `root_secret_key` bytes, or `vault_only` node content in `stdout`/`stderr`, panic strings, RPC error payloads, or debug traces.
- **Signature-preserving local state:** Mutable UI metadata (`ui_state`, `pinned`, `linked_path`, collapsed state) must stay in unsigned `nodes.local_meta_json`, never inside signed `meta`, so local UI edits cannot corrupt BIP-340 signatures.

### B2 — Wire Export & Sync (`stet export` / Nostr / P2P)
- **Fail-closed visibility gate:** Public wire exporters (`.stet.jsonl`, NIP-01 Nostr events) export strictly `visibility = public` records whose endpoint closure contains zero `vault_only` nodes. When visibility is missing, ambiguous, or references an unresolved endpoint, drop the record.
- **Coarse trace commitment only:** `stet.trace.v1` exports only summary scalars (`edit_span_ms`, `burst_count`, `revision_count`, `paste_ratio`) and `trace_root_hash` — never raw keystroke streams, deleted drafts, or Automerge patch histories unless explicitly disclosed by the author.

### B3 — Untrusted Peer Slices & Editor DOM (`stet import` / `plugins/dsh-*` / `@stet/trace`)
- **Verify the object, never the transport:** Every imported `Node`, `Arrow`, `Delegation`, and `Attestation` must pass strict RFC 8785 (JCS) canonicalization (`SHA-256(domain_tag || "\0" || JCS(unsigned))`) and 64-byte BIP-340 Schnorr signature verification before touching storage. Reject `NaN`, `Infinity`, malformed hex, unknown record kinds, and non-associative open predicates.
- **Peer quarantine (`<slice_context trust="untrusted_peer">`):** Peer imports are isolated from local `solo` standing. Peer records cannot mutate local `taste_rules`, overwrite local nodes, or promote arrows to `canon` without a local human root-signed `Attestation`.
- **XSS & UTF-16 safety in GUI/editor:** Render peer and node content as escaped text (never raw `innerHTML` execution without sanitization), and preserve UTF-16 surrogate-pair boundaries (`assertPairSafe` in CM6 ↔ Automerge binding) so malformed indices cannot corrupt CRDT state.

### B4 — MCP, Remote Split-Engine & Agent Gatekeeper (`stet-mcp` / `stet serve /mcp`)
- **Zero-key stdio boundary:** `stet-mcp` is a thin gatekeeper (`serde_json` + `stet-ipc` only) with zero direct filesystem access to `vault.db` or root key material.
- **Proposal-only agent standing:** MCP tools (`propose_node`, `propose_arrow`, `propose_margin_card`, `record_project_note`) emit records attributed to a delegated child actor (`bot`) with `proposed` standing (or `thought_field_visible = 0` for Plane 2), and `set_memome_flag` respects Human Epistasis and `vault_only` refusal (**26 domain tools** [22 vault/project + 4 local Plane 3 `code_*`] + `request_tools`). Only an explicit human action signed by the root key produces a `canon` or `pruned` `Attestation`.
- **Remote split-engine boundary (`POST /mcp` + `stet mcp --remote`):** `stet serve` restricts `/mcp` to `MCP_REMOTE_METHODS` (blocking human-only UI/export routes and requiring Bearer auth with `--allow-remote`), while `stet mcp --remote` rejects non-loopback `http://` and keeps Plane 3 `code_*` strictly local on `code.sock`.
- **Fail-closed remote query embedding:** Both `stet-vault` (`EmbedderGate`) and DSH Host (`host/v8-embedder.js`) block sending user query strings to non-loopback `https://` endpoints unless `allow_remote_query_embed` / `allowRemoteQueryEmbed` is explicitly enabled.

---

## 3. Explicit Non-Goals (Do Not Over-Engineer)

To keep Stet lean, auditable, and local-first, the following are **explicitly out of scope**:

1. **No multi-tenant cloud auth / RBAC / OAuth ceremony:** Stet is a single-operator local engine communicating over Unix domain sockets (`vault.sock`), stdio (`stet-mcp`), or localhost DSH plugin routes. Do not add JWT user sessions, OAuth flows, RBAC tables, or cloud KMS wrappers.
2. **Root or same-UID local OS compromise while unlocked:** If malicious code already executes as the local user (or `root`) with `ptrace`/memory-read access while `stet daemon` holds the unlocked vault, in-memory extraction cannot be prevented in userspace. Do not add brittle theatre (custom string obfuscation or fake memory-encryption wrappers) pretending otherwise; focus on clean SQLCipher at-rest encryption, idle daemon lock/shutdown, and zero secret leaks to disk/logs.
3. **Anti-cheat DRM against the local machine owner:** `stet.trace.v1` provides cryptographic commitment and selective-disclosure provenance for honest authors and reputation graphs — not kernel-level DRM or hardware attestation attempting to stop a user from modifying their own open-source binary.
4. **Trusted relays or servers:** Static HTTP hosts and Nostr relays are untrusted byte pipes. Do not add server-side authorization logic that assumes a relay enforces honesty or standing.
