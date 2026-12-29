# Stet Protocol (`stet/v1`) — Draft Specification & Distribution Architecture

**Status:** Implemented in `crates/stet-vault/src/v8/` and `packages/dsh-plugin-stet/` (2026-12-22). Sits alongside [STAGE1_PROPOSAL.md](./STAGE1_PROPOSAL.md) (Stage 1 graph foundation), [AGGREGATION.md](./AGGREGATION.md) (multi-user meme-graph overlap & curated Observatory overlays), and [STATUS.md](./STATUS.md) (live workspace state & measured gates).

---

## 1. Thesis & Three-Audience Distribution Ladder

Stet v8 already has the cryptographic and structural primitives of an open protocol: `secp256k1` + BIP-340 Schnorr identities, typed immutable nodes and arrows, bitemporal validity, explicit privacy boundaries, biometric editing traces (`@stet/trace`), and a zero-key stdio MCP gatekeeper (`stet-mcp`).

To stay focused without duplicating an AI harness, Stet ships **one decoupled Rust engine** across **two clean surfaces** (with DSH as the **sole GUI head**):

| Audience | Distribution Artifact | Entry Experience |
|---|---|---|
| **1. Interactive Writing Studio & AI Workbench** | **`@stet/dsh-plugin-stet`** (inside DeepSeek Harness + `@stet/bin-<platform>-<arch>`) | Sole GUI head: 2-column Essay Palette (`traced` CM6 + Automerge 3.5.0 + `@stet/trace`), live 2D Burst & Semantic Map, G1–G4 Active Mode, `stet_composition`, **Genesis Census v1**, and `stet-mcp`. *(Any future desktop `.dmg` wraps DSH + `@stet/dsh-plugin-stet` directly rather than maintaining a separate standalone desktop UI.)* |
| **2. External Agents, CLI & Protocol Builders** *(Claude Code, Cursor, Codex, Antigravity, Obsidian)* | **`stet` Protocol Engine** (headless CLI / daemon / `stet-mcp` binary) + **`stet-core/v1` spec & test vectors** | `stet setup` auto-wires `stet mcp` + `stet ingest` against the same encrypted `vault.db` — or implement the storage-agnostic wire spec directly in any language. |

Every tier shares the same local vault format and wire protocol: a user can start with `stet mcp` in Claude Code / Antigravity / Hermes and graduate into `@stet/dsh-plugin-stet` for `traced` long-form writing with zero migration.

```text
  DSH Sole GUI Head                     Headless Agents & CLI (Claude Code,
  @stet/dsh-plugin-stet + @stet/trace   Cursor, Antigravity, Hermes, Codex, Obsidian)
          │                                                │
     POST /api/stet-v8                             MCP stdio / stet ingest / stet wrap
          │                                                │
          └──────────────────────► stet engine ◄───────────┘
                           (SQLCipher + Vault + Key + @stet/trace)
                                           │
                    ┌──────────────────────┼──────────────────────┐
                    ▼                      ▼                      ▼
           Static HTTP / Git         Nostr Relays            Direct P2P
            (.stet.jsonl)         (live async public)      (Iroh / WebRTC)
```

---

## 2. Wire Boundary: What Crosses vs. What Stays Local

A protocol stays adoptable only if the wire surface is small and storage-agnostic. Anyone should be able to verify a Stet slice in ~150 lines of TypeScript, Python, or Go without SQLite or SQLCipher.

| Crosses the Wire (`stet-core/v1` + `stet-trace/v1`) | Strictly Local (Never Wire Protocol) |
|---|---|
| Signed `Node` records (`visibility = public`, or explicitly shared slices) | `vault_only` nodes and any arrow touching them (inherited-visibility closure) |
| Signed `Arrow` records | `staged` drafts and `live_projections` (Automerge scratchpads) |
| Signed `Delegation` records (`root → child` actor authorization) | **Raw** keystroke timings, pauses, backspaces, deleted text, bursts, friction traces, `dpo_pairs`, Active Mode recipes |
| Signed `Attestation` records (human `canon` / `pruned` / `supersedes` decisions) | Local materialized `votes`, `canon_hits`, `ghost_hits`, FTS5 and `nodes_vec` indexes |
| Optional **`TraceCommitment`** (`stet-trace/v1`: privacy-preserving proof of human composition) | SQLCipher encryption keys, BIP-39 recovery phrases, local file paths |
| Signed `Census` manifests (standard `Node` + `contains` arrows) | |

**Rule:** A peer never trusts transport metadata or a relay's claim about status. A peer trusts only cryptographic signatures over canonical payloads, and imports remote material under an explicit untrusted trust boundary (`<slice_context trust="untrusted_peer">`).

---

## 3. Core Wire Spec (`stet-core/v1`)

### 3.1 Identity & Cryptography

- **Keys:** 32-byte x-only `secp256k1` public keys encoded as 64 lowercase hex characters (`pubkey`). Signatures are 64-byte BIP-340 Schnorr signatures encoded as 128 lowercase hex characters (`sig`).
- **Actor Roles:** `human | human_accepted_ai | bot | proxy_sim`.
- **Root vs. Child Keys:**
  - A human owns one root `secp256k1` keypair (backed locally by a 24-word BIP-39 phrase).
  - Derived child keys (`bot`, `proxy_sim`, `human_accepted_ai`) are derived deterministically from the root seed (`HMAC-SHA256`), so the human can rotate/revoke or label agents without exposing the root private key.
  - **NIP-06 / Nostr portability:** `crates/stet-vault/src/v8/identity.rs` derives the root scalar via standard NIP-06 (`m/44'/1237'/0'/0/0`), verified by `contract/stet-core-v1-vectors.json`, so the same 24-word BIP-39 phrase restores identically in Nostr wallets and signs NIP-01 events (`v8::nostr`) directly.

### 3.2 Canonical Serialization & Content-Addressed IDs

Every wire object has a deterministic canonical encoding using **RFC 8785 (JCS)** (sorted UTF-16 object keys, no insignificant whitespace, standard number formatting):

```text
payload_bytes = JCS(unsigned_object)
id            = hex(SHA-256(domain_tag || "\0" || payload_bytes))
sig           = hex(BIP340_Sign(author_sk, SHA-256(domain_tag || "\0" || payload_bytes)))
```

Domain tags:
- `stet.node.v1`
- `stet.arrow.v1`
- `stet.delegation.v1`
- `stet.attestation.v1`

### 3.3 The Four Wire Objects

#### 1. `Node` (`stet.node.v1`)
Immutable authored unit.

```json
{
  "v": 1,
  "record": "node",
  "kind": "block",
  "author_pubkey": "<64-hex>",
  "author_role": "human",
  "parent_id": null,
  "span": null,
  "content": "Text of the claim, turn, prompt, or block.",
  "meta": {},
  "created_at": 1766435000000
}
```

- Closed `kind` vocabulary (9): `turn_user`, `turn_assistant`, `block`, `span`, `tool_run`, `snapshot`, `trace_gloss`, `meme`, `motif`.
- `meta` contains **only immutable assertion metadata** (e.g. `head_hash`, `source_ref`, `census_role`). Mutable UI state (collapsed flags, local draft state) is stored locally outside `meta` so signatures never break.
- `id` and `sig` are attached to the outer envelope alongside the unsigned fields (or as sibling keys excluded from the JCS digest).

#### 2. `Arrow` (`stet.arrow.v1`)
Immutable typed relation connecting two nodes (or arrow→arrow pointers).

```json
{
  "v": 1,
  "record": "arrow",
  "source_id": "<node-or-arrow-id>",
  "target_id": "<node-or-arrow-id>",
  "role": "associative",
  "type": "contradicts",
  "author_pubkey": "<64-hex>",
  "valid_from": 1766435000000,
  "meta": { "rationale": "..." },
  "created_at": 1766435000000
}
```

- **5 frozen roles and 18 core types:**
  - `causal` (DAG): `replies_to`, `forks_from`, `merges`
  - `structural` (DAG): `contains`, `span_of`, `member_of`
  - `compilation` (DAG): `compiles_from`, `interprets`, `distills`
  - `associative`: `tagged_with`, `aliases`, `supports`, `contradicts`, `synthesizes`, `abstracts`, `supersedes`, plus **open namespaced predicates** (`prefix:name`, matching `^[a-z][a-z0-9_-]*:[a-z][a-z0-9_-]*$`)
  - `preference`: `prefers`, `rejects`
- Open predicates are valid **only** under `associative`, keeping causal/structural/compilation invariants strict while letting communities extend semantics without permission.

#### 3. `Delegation` (`stet.delegation.v1`)
Signed by `operator_pubkey` (human root) so any third party can verify that a `bot`, `proxy_sim`, or `human_accepted_ai` pubkey genuinely acts for that human.

```json
{
  "v": 1,
  "record": "delegation",
  "operator_pubkey": "<64-hex-root>",
  "child_pubkey": "<64-hex-child>",
  "author_role": "bot",
  "label": "stet-scaffolder",
  "created_at": 1766435000000,
  "expires_at": null
}
```

#### 4. `Attestation` (`stet.attestation.v1`)
Signed by a human root key to assert standing or retirement transitions over an existing `Node` or `Arrow`, without mutating the original signed object.

```json
{
  "v": 1,
  "record": "attestation",
  "target_id": "<arrow-or-node-id>",
  "author_pubkey": "<64-hex-root>",
  "standing": "canon",
  "valid_until": null,
  "created_at": 1766435000000
}
```

- `standing`: `canon | pruned | revoked`.
- Local SQLite `arrows.status` and `arrows.valid_until` become deterministic materialized views of the latest valid human `Attestation` (and canonized `supersedes` arrows). A bot can emit `proposed` arrows, but only a human-signed `Attestation` can mark an arrow `canon` across peers.

### 3.4 Authorship Provenance Layer (`stet-trace/v1` — `signed` vs. `traced`)

Raw keystroke telemetry never leaves the local vault, **but editing-trace provenance is not secondary** — it is Stet's primary differentiator in an AI-saturated world. A `secp256k1` signature alone proves *who signed the bytes*; it does not distinguish a 3-second pasted LLM generation from lived human composition.

`stet/v1` separates **adoption width** from **provenance depth** via two first-class authorship tiers on any `Node`:

1. **`signed` (baseline, zero-friction):** Any compliant tool (CLI, MCP, Obsidian, mobile Census votes) can author a valid signed `Node` with no editor instrumentation required.
2. **`traced` (high-trust, Stet-native):** Editors instrumented with `@stet/trace` + Automerge (`@stet/dsh-plugin-stet`, or future editor plugins) attach an optional immutable `meta.trace` (`stet-trace/v1`) commitment inside the signed `Node` payload:

```json
{
  "schema": "stet.trace.v1",
  "edit_span_ms": 482000,
  "burst_count": 19,
  "revision_count": 7,
  "paste_ratio": 0.04,
  "trace_root_hash": "<64-hex-merkle-root-of-local-burst-and-automerge-dag>"
}
```

- **Privacy preserved:** Raw keystrokes, dwell timings, typos, and abandoned drafts remain strictly `vault_only`. Only the coarse composition summary and `trace_root_hash` cross the wire.
- **Selective disclosure:** Because `trace_root_hash` commits to the local burst/Automerge DAG at signing time, an author can later reveal a verifiable replay proof if authenticity is challenged, without publishing raw edit history by default.
- **Locally primary:** Inside the vault, the full pulse/burst/friction ledger continues to drive Author Taste Profiles, semantic lineage, and Active Mode.

### 3.5 Landed `stet-core/v1` & `stet-trace/v1` Primitives (`crates/stet-vault/src/v8/`)

All core wire deltas are now implemented and verified in `crates/stet-vault/src/v8/{identity,signing,protocol,mcp_tools}.rs`:

1. **NIP-06 Root Key Derivation (`m/44'/1237'/0'/0/0`):** `identity::root_secret_key` derives the root `secp256k1` scalar along standard NIP-06 BIP-32 hardened/normal steps so the 24-word BIP-39 phrase restores identically in Nostr clients.
2. **Canonical RFC 8785 JCS + Split `local_meta_json`:** `signing::canonicalize_jcs` and `domain_content_id` compute deterministic 64-hex content-addressed IDs (`stet.node.v1`, `stet.arrow.v1`, `stet.delegation.v1`, `stet.attestation.v1`), while mutable local UI properties (`ui_state`, `essay`, `title`, `pinned`, `linked_path`) live in unsigned `nodes.local_meta_json` so UI actions never invalidate `author_sig`.
3. **Signed `Delegation` & `Attestation` Ledgers:** `ensure_derived_actor` automatically persists a root-signed `stet.delegation.v1` record in `delegations`; human arrow creation, canonization, pruning, and revocation persist root-signed `stet.attestation.v1` records in `attestations`.
4. **Non-Destructive Essay Editions, L2 Burst-to-Graph Compilation + `stet.trace.v1`:** `save_essay_draft` persists ordered block rows, real Automerge 3.5.0 CRDT binaries (`automerge_doc`), and DAG heads onto `live_projections`. `ingest_trace` compiles every sealed human burst into an immutable `staged` (or `vault_only`) L2 `snapshot` node (`meta.snapshot_role = "l2_burst"`), wires trajectory arrows (`replies_to` / `forks_from` / `supersedes`), harvests `burst_rewrite` `dpo_pairs`, and attaches per-burst semantic `#meme` witnesses (`canon_hits` for surviving prose vs. `ghost_hits` for negative-space deletions). `settle_edition` links settled blocks back to their L2 bursts via `compilation.compiles_from`, promotes recurring `#meme` pairs ($\ge 3$ contexts) into `motif` nodes, and stamps `stet.trace.v1` commitments.
5. **Native `v8` Taste Reanalysis, Active Mode, 5-Axis Profiler & Cross-Slice Superposition:** `v8::active` drives policy-gated Author Taste Profile snapshots and G1–G4 Active Mode margin proposals directly over `v8` tables; `get_cognitive_profile` computes all 5 witness-cited empirical axes; and `compute_superposition` overlays `solo` against cryptographically verified peer `.stet.jsonl` slices (`peer_slice_records`) to surface constructive `#meme` attractors, fault lines, and `A − B` differentials.

---

## 4. Local Interface & Packaging (Going Wide Before Networking)

Protocols succeed when the local developer and user experience is effortless on day one — even in single-player mode.

### 4.1 One Standalone Binary (`stet`)

Consolidate `stet-vaultd`, `stet-mcp`, and CLI tooling into one statically linked binary (`rusqlite` with `bundled-sqlcipher-vendored-openssl` + `sqlite-vec` already requires zero system dependencies):

| Subcommand | Role |
|---|---|
| `stet daemon` | Owns the SQLCipher vault (1 serialized `Writer` + read-only WAL `ReaderPool`), root seed, `Arc<TopologySnapshot>`, homogeneous embedder gate (`WP-U1`), IPC socket (`vault.sock`), and idle shutdown |
| `stet mcp` | Thin stdio MCP gatekeeper exposing 18 fail-closed tools (`search_field`, `walk_arrows` + lenses, `get_node_subgraph`, `get_topic_brief`, `get_meme_web`, `get_chronology_findings`, `get_subconscious_inbox`, `get_memome_strands`, `list_memome_flags`, `set_memome_flag`, `propose_arrow`, `propose_node`, `propose_margin_card`, etc.) — zero DB/key access |
| `stet models` | Inspect or configure 5-slot role-based model routing (`gate`, `compile`, `audit`, `draft`, `embed`) |
| `stet ingest` | Deterministic content-addressed JSON/stdin/Markdown/Mermaid/voice ingest (`--prompts-only`, `--min-chars`, `--hook`, `--source hermes|antigravity`) with synchronous Rust L2.5 self-wiring (`WP-U3`) |
| `stet sensor` / `stet wrap` | Privacy-first character-free prompt keystroke-timing sensor (`macos` / `stdin`) and zero-permission POSIX PTY wrapper for CLI agents (`hermes`, `claude`, `codex`, `gemini`) |
| `stet compile` / `stet analyze` | Headless L2.5/L3 ontology compilation (`--llm`, `--synthesize-memes`, `--embed`, `--align`) and single-essay argument/chronology decomposition (`--audit`, `--web`) |
| `stet doctor` / `stet crawl` / `stet flag` / `stet drone` / `stet memosomes` / `stet arrow` | Deterministic full-graph invariant audit/repair, 5-species epigenetic Markov crawlers, chromatin binding flags, unread subconscious inbox triage, Hasse memosome decomposition, and direct mutable-arrow editing |
| `stet census` | Seed, vote, state, fork, render Living Credo, and diff *Genesis Census v1* |
| `stet export` / `stet import` | Read/write verified `.stet.jsonl` and NIP-01 Nostr streams (enforcing `visibility = public` and stripping `vault_only` closure) |
| `stet backup` / `stet restore` / `stet keychain` | Verified SQLCipher `VACUUM INTO` snapshots (live-daemon guarded on restore) and macOS Keychain wrapping via `/usr/bin/security -i` stdin |
| `stet setup` | One-command registration of `stet mcp` (and optional `--with-hooks` prompt/turn-ingest hooks) into detected hosts (DSH, Claude Code, Cursor, Antigravity, Hermes, Codex) |
| `stet serve` | Standalone localhost HTTP studio (`Arc<Vault>` bounded worker pool + Host/Origin/Content-Type CSRF guards) for browsing/answering the Field without DSH |

### 4.2 Distributing `@stet/dsh-plugin-stet` (Tier 2: DSH Users)

`@stet/dsh-plugin-stet` plugs directly into an existing DSH installation with full CodeMirror 6 + Automerge + `@stet/trace` (`traced` composition), Essay mode, and Active Mode:

1. **Pure v8 daemon + MCP runtime:** The legacy v7 `stet-vault-host` sidecar is retired; `@stet/dsh-plugin-stet` depends only on `stet` (`daemon` + `mcp`).
2. **Binary resolution (`host/binary-resolver.js`):** Resolves installed platform `optionalDependencies` (`@stet/bin-darwin-arm64`, `@stet/bin-darwin-x64`, `@stet/bin-linux-x64`, `@stet/bin-linux-arm64`, `@stet/bin-win32-x64`) first, then `~/.stet/bin/stet`, `PATH`, and Cargo `target/` during local development.
3. **Wire MCP in `cordis.patch.yml`:** Installing the DSH plugin configures `@deepseek-ai/dsh-mcp-client` against the resolved `stet mcp` entrypoint automatically.
4. **Publish clean package metadata:** remove `"private": true`, strip dev/build scripts from `"files"`, and ship only runtime Host files, bundled `client.js`, locales, icon, and patch manifest.

### 4.3 Future Desktop Packaging Note (Wrap DSH Directly, No Separate GUI)

The standalone `apps/desktop` clone of DSH and the historical `src/` + `src-tauri/` prototype have been retired so `@stet/dsh-plugin-stet` is the single GUI codebase. If a double-clickable desktop installer (`.dmg` / `.msi` / `.AppImage`) is distributed in the future, it should package a pinned DSH runtime with `@stet/dsh-plugin-stet` and `@stet/bin-*` preinstalled rather than maintaining a parallel UI or custom LLM bridge.

---

## 5. Transport Ladder (Verify the Object, Never the Transport)

Because every public record is content-addressed and BIP-340 signed, Stet does not lock into a single network topology. All three layers carry the exact same `stet-core/v1` envelopes:

### Layer A — Static HTTP & `.stet.jsonl` *(Build First: Widest Reach)*
- A newline-delimited stream of canonical signed objects (`Node`, `Arrow`, `Delegation`, `Attestation`).
- Publishable anywhere static files live: personal domains (`https://example.com/.well-known/stet/field.jsonl`), GitHub repositories, Gists, or IPFS.
- Works behind every corporate firewall, requires zero relay infrastructure, and lets anyone link their signed Field or Census from a bio like an RSS feed.

### Layer B — Nostr Relays *(Build Second: Live Async Public Graph)*
- Reuses Stet's existing `secp256k1` + BIP-340 keys directly (a Stet root `pubkey` is already a valid Nostr public key).
- Solves the "offline laptop" problem without a central server: peers publish public nodes/arrows to any set of relays and subscribe by author pubkey or by **target/prompt ID** (enabling real-time multiplayer replies, votes, and forks around shared prompts or essays).
- Mapping guideline: wrap or project `stet-core/v1` objects onto standard NIPs where natural (e.g., NIP-23 / kind-1 for public blocks, NIP-10 tags for causal replies, NIP-32 labels or dedicated Stet event kinds for typed arrows + attestations) while preserving the canonical `stet-core/v1` payload hash so verification is identical across HTTP and Nostr.

### Layer C — Direct P2P via Iroh / WebRTC *(Build Third: Private Sync & Intimate Sharing)*
- Used strictly where relays and public HTTP are inappropriate:
  - Encrypted multi-device sync of a user's own vault (`laptop ↔ phone`).
  - Selective 1-to-1 or small-group sharing of non-public slices (e.g. `staged`, `obfuscated`, or consented Tier 3 Census exchanges) with zero third-party server ever observing ciphertext or social-graph metadata.

---

## 6. The Enzymatic Census Primitive (Solving Cold Start)

Stet faces two simultaneous cold-start barriers:
1. **Local cold start:** An empty vault gives MCP agents zero context about the user's taste, epistemic norms, or live tensions.
2. **Network cold start:** Independent writers produce disconnected graphs with no shared anchors, preventing structured comparison or traversal across minds.

A **Census** acts *enzymatically*: it lowers the activation energy to populate a first graph and provides **shared canonical binding sites (Prompt node IDs)** so independent graphs snap together on contact.

### 6.1 Protocol Primitive (Zero New Tables)

The wire core does **not** hardcode one questionnaire. Instead, any Census is an ordinary signed subgraph:

1. **Census Manifest:** A signed `Node` (`kind = motif`, `meta.stet_profile = "census.v1"`, plus title/version/tiers) linked via `structural.contains` arrows to ordered **Prompt nodes** (`kind = block`). Because each Prompt node is content-addressed, every participant answering the same Census targets the exact same `prompt_id`.
2. **Three Response Speeds per Prompt:**
   - **Vote (2 seconds):** Emit a signed `preference.prefers` or `preference.rejects` arrow toward one of the prompt's canonical starter formulations or another peer's public answer. Eliminates blank-page paralysis.
   - **State (1 minute):** Author a concise signed `block` node with `causal.replies_to` → `prompt_id` (and optionally `supports` / `contradicts` arrows to peer answers).
   - **Fork (Nuance):** Emit a `causal.forks_from` or `associative.synthesizes` arrow to split a false dichotomy or reframe the prompt itself — something polls and Likert scales cannot represent.
3. **Living Revision:** Re-answering months or years later emits a new signed node with `associative.supersedes` → prior answer, creating a verifiable bitemporal intellectual biography.

### 6.2 The Default Onboarding Pack: *Genesis Census v1*

Ship one carefully crafted default Census (~30 prompts across three escalating tiers, combining Arthur Aron's progressive intimacy, philosophical foundations, and Pol.is-style statements/votes) while allowing any community to publish its own signed Census (`founders`, `research-lab`, `theology`, `couples`, `hiring`):

| Tier | Prompts & Focus | Default Visibility | Immediate Payoff |
|---|---|---|---|
| **Tier 1: Calibration & Taste** *(~10 prompts, 5 min)* | Epistemic posture, aesthetic instincts, what earns trust, what bores/repels you, how you prefer feedback. | `staged` (one-click flip to `public`) | `stet-mcp` immediately personalizes every connected AI agent with grounded `<self_context>`. |
| **Tier 2: Foundations & Tensions** *(~10 prompts, 15 min)* | Agency, beauty vs. utility, institutions, what this era gets wrong, a belief you reversed and why. | `staged` | Locks your graph into the shared claim web; reveals peers with productive `contradicts` or `synthesizes` arrows. |
| **Tier 3: Inner Chamber** *(~10 prompts, deep)* | Personal vow, what you fear losing, what you owe, what you'd build with zero applause, formative wounds. | `vault_only` (locked local by default) | Teaches Stet's hard privacy boundary in practice; stays private unless selectively shared via Layer C P2P or obfuscated export. |

### 6.3 Cultural Distribution Loop

Completing Tier 1–2 renders a portable, self-owned **Living Credo** (both a verified `.stet.jsonl` file and a clean static HTML/Markdown card): *"Here are my foundations, votes, and open tensions — fork or contradict any node."*

- **Single-player value on minute 5:** Every MCP agent immediately reads your signed foundation without copy-pasting system prompts.
- **Multiplayer value on day 1:** Dropping someone else's `.stet.jsonl` URL or Nostr pubkey into Stet loads their public Census answers into `<slice_context trust="untrusted_peer">` and surfaces exact overlap, sharp contradictions, and missing syntheses across two minds.

---

## 7. Conformance & Recommended Sequence

A protocol is real when a second independent implementation can pass its test vectors. Recommended build sequence after Stage 1:

1. **Freeze `stet-core/v1` + `stet-trace/v1` + Test Vectors:** Apply the 3 `signing.rs` fixes (JCS canonicalization + split `local_meta`, signed `Delegation`, signed `Attestation`), define the `stet.trace.v1` commitment hash, and publish a tiny JSON conformance fixture suite (`input → canonical bytes → id → BIP-340 sig → visibility gate`).
2. **Standalone `stet` Engine + Distributable DSH Plugin:** Finish the v8 composer cutover, bundle platform binaries via `optionalDependencies`, and ship `stet setup` for MCP hosts (`@stet/dsh-plugin-stet` is the sole GUI head; legacy `Stet.app`/Tauri is retired).
3. **`.stet.jsonl` Export/Import + Genesis Census v1:** Ship the 30-prompt Census primitive, interactive CLI/DSH onboarding, and static HTTP/file import so any two users can exchange and diff signed (and `traced`) Credos immediately.
4. **Nostr Relay Adapter:** Map public `stet-core/v1` records and Census prompt subscriptions onto Nostr relays.
5. **Direct P2P Sync (Iroh / WebRTC):** Add encrypted multi-device vault sync and selective 1-to-1 sharing for private slices.
