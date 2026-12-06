# Phase 1 Proposal: architecture, schemas, compatibility

Status: for author approval (SPEC §7 steps 1–2). Nothing is scaffolded. Written 2026-12-06.

**Verification legend.** Each compat claim is tagged: **[reg]** read from the npm/crates.io registry today; **[src]** read from published package source or the GitHub tag; **[docs]** read from the Tauri docs page today; **[mem]** from memory and *not* verified, so it needs a spike test before it is relied on.

**Legacy code.** Nothing migrates, with one exception. The `detectHost()` pattern (browser returns `false`, so the UI can never claim durability) is kept as an idea and rebuilt as the `Storage` port below. The XChaCha20-Poly1305 envelope idea is reused for sealing the seed. The legacy password/Argon2 vault is dropped because SPEC invariant 4 forbids a launch prompt.

---

## 1. Directory structure

```
stet/
├─ SPEC.md
├─ docs/PROPOSAL.md
├─ contract/                         # shared by both test suites: the TS↔Rust IPC boundary
│  └─ fixtures/*.json                # golden DTOs; Rust deserializes them, TS validates them
├─ package.json                      # React 19, Vite, Vitest, CodeMirror 6, @automerge/automerge (slim entry)
├─ vite.config.ts                    # alias none; wasm via `?url` asset (see §4.2)
├─ index.html
├─ src/                              # front end (React/TS)
│  ├─ main.tsx
│  ├─ app/                           # React shell: App.tsx, StatusBadge.tsx, panels. No domain logic.
│  ├─ core/                          # PURE. No DOM, no Tauri, no network, no Date.now(). Vitest only.
│  │  ├─ nodes/                      # splitParagraphs(), resolveAnchors(), classifyTransition() (§3)
│  │  ├─ events/                     # patchesToL1Events(): Automerge patches -> L1 rows
│  │  ├─ attribution/                # spans(doc) -> human|ai spans from the `ai` mark
│  │  └─ schema/                     # StetDoc type, initDoc(), DTO validators for contract/
│  ├─ automerge/                     # impure adapters around WASM
│  │  ├─ init.ts                     # initializeWasm(url) once; exposes ready promise
│  │  ├─ session.ts                  # owns the live Doc, author/actor setup, change hook
│  │  └─ cmBinding.ts                # VENDORED ~80-line CM6<->Automerge adapter (MIT, from automerge-codemirror 0.2.0)
│  ├─ editor/                        # CM6 setup: prose theme, markdown, nodeField (StateField), gutter markers
│  ├─ storage/
│  │  ├─ port.ts                     # interface Storage { appendChanges, loadDoc, appendEvents, ack$ }
│  │  ├─ tauri.ts                    # invoke() adapter; the ONLY place that can mint a DurableAck
│  │  └─ memory.ts                   # browser-only adapter; durability = 'volatile', never emits DurableAck
│  └─ identity/                      # identity port: tauri.ts (Rust keys) / ephemeral.ts (random, labelled "ephemeral")
├─ src-tauri/
│  ├─ Cargo.toml                     # workspace; feature `desktop` gates tauri so `cargo test` needs no webview (kept from legacy)
│  ├─ tauri.conf.json                # CSP incl. 'wasm-unsafe-eval'
│  ├─ capabilities/default.json      # allow only our commands; no sql plugin
│  ├─ migrations/0001_init.sql       # the DDL in §2, applied by rusqlite_migration (user_version)
│  └─ src/
│     ├─ lib.rs / main.rs
│     ├─ commands/                   # thin #[tauri::command] wrappers; desktop feature only
│     ├─ core/                       # PURE Rust, no tauri, no fs: keys.rs (BIP39/32, NIP-06), seal.rs, burst.rs (Phase 2), ids.rs
│     ├─ store/                      # rusqlite: open(), migrate(), changes.rs, events.rs, keys.rs; tested on :memory:
│     ├─ keychain.rs                 # OS keychain port (trait + keyring impl + in-memory fake for tests)
│     └─ workers/                    # l2.rs (Phase 2, thread + idle timer), l3.rs (Phase 3, job queue over l3_jobs)
└─ tests/e2e/                        # Phase 1: one Tauri-driven smoke test (relaunch persistence)
```

**Where the layers live.**
- **Layer 1** is split in two. The deriver (`core/events`) runs synchronously inside the editing transaction in the webview, because it needs the Automerge patches. Rust persists the resulting rows.
- **Layer 2** is a Rust worker over SQLite rows (Phase 2). The webview throttles timers when backgrounded, so the "pause > 3–5 s" trigger must not live there. The chunker is a pure function `chunk(events, now) -> (closed, open_tail)` in `core/burst.rs`.
- **Layer 3** is a Rust worker (Phase 3). Outbound calls from Rust avoid webview CORS, which is the reason SPEC §3 gives for Tauri.

**Test layout.**
- `src/core/**/*.test.ts`: Vitest, node environment, no jsdom.
- `src/automerge/*.test.ts`: Vitest with real WASM.
- `src-tauri/src/**` uses `#[cfg(test)]` on `:memory:` databases and the fake keychain.
- `contract/` is exercised from both sides.

**Browser-only dev mode (`vite dev`).**
- It selects `memory.ts` and `ephemeral.ts` automatically.
- The status badge is a pure function of the last `DurableAck`. That type is branded and constructible only in `tauri.ts`. In the browser the badge reads "In memory" and cannot read anything else.
- No secret is ever put in `localStorage`.

---

## 2. SQLite schema (`migrations/0001_init.sql`)

Conventions:
- Text timestamps are avoided; times are integer ms (`*_ms`).
- Hashes and keys are BLOBs with length CHECKs.
- Foreign keys are on (`PRAGMA foreign_keys=ON; journal_mode=WAL; synchronous=FULL`). `FULL` is what lets an ack mean durable.

**Primary versus derived.**
- Primary: `am_changes`, `keys`, and the non-CRDT L1 event kinds (`focus`, `proposal_resolved`).
- Derived and rebuildable from changes: the `change` rows of `l1_events` and `nodes`. A test asserts rebuild equals incremental.

```sql
-- Documents
CREATE TABLE docs (
  doc_id      TEXT PRIMARY KEY CHECK (length(doc_id) = 32),   -- random 16 bytes hex, minted in Rust
  title       TEXT NOT NULL DEFAULT '',
  created_ms  INTEGER NOT NULL
) STRICT;
-- Phase 3 adds taste_scope + taste_reset_at to this table by plain ALTER (docs/taste-profile.md §5, §7).
-- Keep it ALTER-able: no WITHOUT ROWID, and no trigger or view over docs that a new column would rewrite.
-- Phase 1 obligation: store::docs_accepts_taste_columns_future_migration proves the ALTER needs no rebuild.

-- Automerge change store. Opaque bytes; metadata supplied by JS (getChangesMetaSince / decodeChange).
CREATE TABLE am_changes (
  hash        BLOB PRIMARY KEY CHECK (length(hash) = 32),
  doc_id      TEXT NOT NULL REFERENCES docs(doc_id),
  actor       BLOB NOT NULL,                                  -- Automerge actor id; random per session
  seq         INTEGER NOT NULL CHECK (seq >= 1),
  author      BLOB CHECK (author IS NULL OR length(author) = 32),  -- x-only pubkey from the 3.5 `author` field
  am_time_s   INTEGER NOT NULL,                               -- author-claimed, seconds. NOT used for bursts.
  bytes       BLOB NOT NULL,
  ingest_ord  INTEGER NOT NULL,                               -- local arrival order; a causal linearisation
  ingested_ms INTEGER NOT NULL,
  UNIQUE (doc_id, actor, seq),
  UNIQUE (doc_id, ingest_ord)
) STRICT;
CREATE INDEX am_changes_doc_ord ON am_changes(doc_id, ingest_ord);

CREATE TABLE am_change_deps (
  hash     BLOB NOT NULL REFERENCES am_changes(hash),
  dep_hash BLOB NOT NULL CHECK (length(dep_hash) = 32),       -- may be absent briefly (out-of-order sync): no FK
  PRIMARY KEY (hash, dep_hash)
) STRICT, WITHOUT ROWID;

-- Optional compaction: save() output. Load = latest snapshot + changes with ingest_ord > covers_ord.
CREATE TABLE am_snapshots (
  doc_id TEXT NOT NULL REFERENCES docs(doc_id),
  covers_ord INTEGER NOT NULL, bytes BLOB NOT NULL, created_ms INTEGER NOT NULL,
  PRIMARY KEY (doc_id, covers_ord)
) STRICT;

-- Paragraph anchors: birth / death / merge ancestry (derived mirror of doc.anchors; §3)
CREATE TABLE nodes (
  node_id      TEXT PRIMARY KEY CHECK (node_id GLOB 'n_[0-9a-z]*' AND length(node_id) = 14),
  doc_id       TEXT NOT NULL REFERENCES docs(doc_id),
  born_kind    TEXT NOT NULL CHECK (born_kind IN ('init','split','paste','move','repair')),
  born_tx      INTEGER NOT NULL,                              -- l1_events.tx_id
  parent_id    TEXT REFERENCES nodes(node_id),                -- split-from / moved-from
  end_kind     TEXT CHECK (end_kind IN ('deleted','merged')), -- NULL = alive
  end_tx       INTEGER,
  merged_into  TEXT REFERENCES nodes(node_id),
  CHECK ((end_kind IS NULL) = (end_tx IS NULL)),
  CHECK ((end_kind = 'merged') = (merged_into IS NOT NULL))
) STRICT;
CREATE INDEX nodes_doc_alive ON nodes(doc_id) WHERE end_kind IS NULL;

-- Layer 1: append-only event index. UPDATE/DELETE are blocked by triggers below.
CREATE TABLE l1_events (
  tx_id        INTEGER PRIMARY KEY AUTOINCREMENT,
  doc_id       TEXT NOT NULL REFERENCES docs(doc_id),
  kind         TEXT NOT NULL CHECK (kind IN ('change','focus','proposal_resolved')),
  change_hash  BLOB REFERENCES am_changes(hash),              -- required iff kind='change'
  ord          INTEGER NOT NULL DEFAULT 0,                    -- row within one change (a change can span nodes)
  t_ms         INTEGER NOT NULL,                              -- local wall clock at capture
  actor_pubkey BLOB NOT NULL CHECK (length(actor_pubkey) = 32),
  node_id      TEXT NOT NULL REFERENCES nodes(node_id),
  op_type      TEXT NOT NULL CHECK (op_type IN
               ('insert','delete','replace','paste','cut','split','merge','focus','accept','modify','dismiss')),
  chars_ins    INTEGER NOT NULL DEFAULT 0 CHECK (chars_ins >= 0),
  chars_del    INTEGER NOT NULL DEFAULT 0 CHECK (chars_del >= 0),
  inserted     TEXT NOT NULL DEFAULT '',                      -- diff payload; redundant with the CRDT by design (fast Layer 3 input)
  deleted      TEXT NOT NULL DEFAULT '',
  CHECK ((kind = 'change') = (change_hash IS NOT NULL)),
  UNIQUE (change_hash, ord)
) STRICT;
CREATE INDEX l1_doc_tx   ON l1_events(doc_id, tx_id);
CREATE INDEX l1_node_tx  ON l1_events(node_id, tx_id);
CREATE TRIGGER l1_no_update BEFORE UPDATE ON l1_events BEGIN SELECT RAISE(ABORT,'l1_events is append-only'); END;
CREATE TRIGGER l1_no_delete BEFORE DELETE ON l1_events BEGIN SELECT RAISE(ABORT,'l1_events is append-only'); END;
CREATE TRIGGER am_no_update BEFORE UPDATE ON am_changes BEGIN SELECT RAISE(ABORT,'am_changes is append-only'); END;
CREATE TRIGGER am_no_delete BEFORE DELETE ON am_changes BEGIN SELECT RAISE(ABORT,'am_changes is append-only'); END;

-- Layer 2 (Phase 2 worker writes; table created now so the migration history is linear)
CREATE TABLE l2_bursts (
  burst_id    INTEGER PRIMARY KEY,
  doc_id      TEXT NOT NULL REFERENCES docs(doc_id),
  node_id     TEXT NOT NULL REFERENCES nodes(node_id),
  tx_first    INTEGER NOT NULL, tx_last INTEGER NOT NULL CHECK (tx_last >= tx_first),
  t_start_ms  INTEGER NOT NULL, t_end_ms INTEGER NOT NULL CHECK (t_end_ms >= t_start_ms),
  close_reason TEXT NOT NULL CHECK (close_reason IN ('pause','node_jump','enter','paste','big_delete','ai_resolution')),
  chars_ins   INTEGER NOT NULL, chars_del INTEGER NOT NULL,
  del_ins_ratio REAL,                                         -- chars_del / chars_ins; NULL when chars_ins = 0
  rewrite_count INTEGER NOT NULL DEFAULT 0,                   -- bursts on this node in trailing window
  stall_ms    INTEGER NOT NULL DEFAULT 0,                     -- max intra-burst gap
  high_friction INTEGER NOT NULL DEFAULT 0 CHECK (high_friction IN (0,1)),
  config_json TEXT NOT NULL,                                  -- thresholds used, so bursts are reproducible
  UNIQUE (doc_id, tx_first)
) STRICT;
CREATE INDEX l2_friction ON l2_bursts(doc_id, high_friction, t_end_ms DESC);

-- Layer 3 (Phase 3)
CREATE TABLE l3_lineage (
  lineage_id  TEXT PRIMARY KEY,
  doc_id      TEXT NOT NULL REFERENCES docs(doc_id),
  node_id     TEXT NOT NULL REFERENCES nodes(node_id),
  tx_first    INTEGER NOT NULL, tx_last INTEGER NOT NULL CHECK (tx_last >= tx_first),
  classification TEXT NOT NULL CHECK (classification IN
              ('tone_shift','abandoned_branch','ai_rejection','structural_cut','refinement')),
  before_state TEXT NOT NULL, after_state TEXT NOT NULL, inferred_intent TEXT NOT NULL,
  ai_involvement TEXT NOT NULL CHECK (ai_involvement IN
              ('none','accepted_ai_suggestion','modified_ai_suggestion','rejected_ai_suggestion')),
  model_id    TEXT NOT NULL, created_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX l3_node ON l3_lineage(node_id, tx_last);
CREATE TABLE l3_jobs (                                        -- queue consumed by workers/l3.rs
  job_id INTEGER PRIMARY KEY, doc_id TEXT NOT NULL REFERENCES docs(doc_id),
  tx_first INTEGER NOT NULL, tx_last INTEGER NOT NULL,
  state TEXT NOT NULL DEFAULT 'queued' CHECK (state IN ('queued','running','done','failed')),
  attempts INTEGER NOT NULL DEFAULT 0, last_error TEXT
) STRICT;

-- Margin: threads, messages, AI proposals (Phase 4; private, never in the CRDT)
CREATE TABLE threads (
  thread_id TEXT PRIMARY KEY, doc_id TEXT NOT NULL REFERENCES docs(doc_id),
  node_id TEXT NOT NULL REFERENCES nodes(node_id),
  anchor_cursor TEXT,                                         -- Automerge cursor string, sub-paragraph range
  status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open','resolved')),
  created_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE thread_messages (
  msg_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL REFERENCES threads(thread_id),
  author_pubkey BLOB NOT NULL CHECK (length(author_pubkey) = 32),
  body TEXT NOT NULL, created_ms INTEGER NOT NULL,
  sig BLOB CHECK (sig IS NULL OR length(sig) = 64)            -- BIP-340 over sha256(thread_id||msg_id||body); NULL in Phase 1
) STRICT;
CREATE TABLE proposals (
  proposal_id TEXT PRIMARY KEY, thread_id TEXT REFERENCES threads(thread_id),
  doc_id TEXT NOT NULL REFERENCES docs(doc_id), node_id TEXT NOT NULL REFERENCES nodes(node_id),
  agent_pubkey BLOB NOT NULL CHECK (length(agent_pubkey) = 32),   -- NIP-06 child key
  base_heads TEXT NOT NULL,                                   -- JSON heads the diff was computed against
  before_text TEXT NOT NULL, proposed_text TEXT NOT NULL,
  created_ms INTEGER NOT NULL,
  resolution TEXT CHECK (resolution IN ('accepted','modified','dismissed')),   -- NULL = pending
  resolved_ms INTEGER,
  final_text TEXT,                                            -- what the human actually inserted (modified/accepted)
  accepted_change_hash BLOB REFERENCES am_changes(hash),      -- the HUMAN's change carrying the text
  resolved_tx INTEGER REFERENCES l1_events(tx_id),
  sig BLOB CHECK (sig IS NULL OR length(sig) = 64),
  CHECK ((resolution IS NULL) = (resolved_ms IS NULL)),
  CHECK ((resolution IN ('accepted','modified')) = (accepted_change_hash IS NOT NULL)),
  CHECK ((resolution = 'modified') = (final_text IS NOT NULL AND final_text <> proposed_text))
) STRICT;

-- Rolling taste profile: versioned, never overwritten
CREATE TABLE taste_profile (
  version INTEGER PRIMARY KEY, doc_id TEXT REFERENCES docs(doc_id),   -- NULL = global
  profile_md TEXT NOT NULL, built_from_lineage_max TEXT, model_id TEXT NOT NULL, created_ms INTEGER NOT NULL
) STRICT;

-- Key material
CREATE TABLE keys (
  key_id     INTEGER PRIMARY KEY,
  role       TEXT NOT NULL CHECK (role IN ('human','agent')),
  account    INTEGER NOT NULL CHECK (account >= 0),           -- NIP-06 path m/44'/1237'/<account>'/0/0 ; human = 0
  pubkey     BLOB NOT NULL UNIQUE CHECK (length(pubkey) = 32),-- x-only, PLAINTEXT
  label      TEXT NOT NULL DEFAULT '',
  retired_ms INTEGER,
  created_ms INTEGER NOT NULL,
  UNIQUE (role, account)
) STRICT;
CREATE TABLE key_seed (                                       -- exactly one row
  id INTEGER PRIMARY KEY CHECK (id = 1),
  version INTEGER NOT NULL DEFAULT 1,
  nonce BLOB NOT NULL CHECK (length(nonce) = 24),             -- PLAINTEXT
  sealed BLOB NOT NULL,                                       -- XChaCha20-Poly1305(KEK, nonce, 32-byte entropy, AAD='stet/seed/v1'||pubkey0)
  keychain_ref TEXT NOT NULL                                  -- service/account name of the KEK; NOT the KEK
) STRICT;
```

**Key material: exactly what sits where.**
- **Plaintext in SQLite:** all public keys (x-only, 32 B), derivation accounts, labels, the AEAD nonce, and the keychain item name.
- **Ciphertext in SQLite:** one 32-byte BIP-39 entropy value. It is sealed under a random 32-byte KEK with XChaCha20-Poly1305. The AAD binds the ciphertext to the human pubkey, so the row cannot be swapped between vaults.
- **What decrypts it:** the KEK, which lives only in the OS keychain (macOS Keychain, Windows Credential Manager, Secret Service). It is never in SQLite, never in the webview, and never logged. The user types nothing.
- **Never stored:** private keys (derived on demand, zeroized after use), the mnemonic words, and any agent secret. Agent keys are `m/44'/1237'/n'/0/0` from the same entropy, so there is one secret at rest.
- **Consequence:** losing the keychain item loses the identity (Q4).

---

## 3. Automerge document schema

```ts
import type { Cursor, ImmutableString as IS } from "@automerge/automerge";
type NodeId = `n_${string}`;                       // 'n_' + 12 chars base32, CSPRNG

interface StetDoc {
  schema: IS;                                      // "stet/1"
  doc_id: IS;                                      // same 32-hex as SQLite docs.doc_id
  body: string;                                    // CRDT TEXT: the markdown source. Only collaborative text field.
  anchors: { [id: NodeId]: Anchor };               // map: concurrent births use distinct keys, so never conflict
}
interface Anchor {
  at: IS;                                          // Cursor string: a "witness" char inside the paragraph
  born: IS;                                        // 'init'|'split'|'paste'|'move'|'repair'
  parent?: IS;                                     // NodeId split-from / moved-from
  end?: { kind: IS; into?: IS };                   // set once by the actor whose change killed it: 'deleted'|'merged'
}
// Inline attribution is a MARK on `body`, not a field (Phase 4 writes it). Measured in S3: Automerge 3.5.0
// REJECTS non-scalar mark values ("Invalid mark value"), so attribution is TWO scalar marks, not one object:
//   A.mark(doc, ["body"], { start, end, expand: "none" }, "ai", "<proposal_id>")   // opaque id; no pubkey, no prompt, no text
//   A.mark(doc, ["body"], { start, end, expand: "none" }, "ai_modified", "1")      // present only when the author edited it
```

**Type choices.**
- In Automerge 3.x every plain JS string is collaborative text. Every id, enum and cursor is therefore an `ImmutableString` (LWW scalar). Plain strings there would merge character by character.
- `body` is the only text. It is one flat markdown string, which is what the CM6 binding and Live Preview need.

**`node_id` and anchors.**
- A paragraph is a blank-line-separated block (Phase 1 limitation: a fenced code block with blank lines becomes several nodes).
- Each paragraph has a witness cursor inside it. Paragraph ownership is resolved by pure function `resolveAnchors(text, resolvedIndices, anchors)`:
  - A paragraph with one live witness keeps that id.
  - A paragraph with several witnesses (a merge) keeps the earliest-in-document witness; the others get `end = {merged, into}`.
  - A paragraph with none gets a `repair` anchor.
- A split mints a new anchor for the tail, in the **same Automerge change** as the edit. The `session.ts` handle wrapper runs `reconcileAnchors(d)` inside the `change()` callback so the edit and its anchors are atomic.
- **Deleted versus merged cannot be read from state.** The index API cannot see tombstones, so a deleted paragraph's witness resolves to the next paragraph's start and looks like a merge. Classification therefore happens at edit time, from the transaction's `ChangeSet` and the pre-edit paragraph map. The result is written to `anchor.end` and is authoritative from then on. Remote peers do the same for their own edits.
- Cut-and-paste identity is tracked with an in-process "last cut" register (content hash, 30 s TTL), not clipboard MIME types **[mem: WKWebView custom MIME support unverified]**. A matching paste mints `born='move', parent=<cut node>`. Pasting from another app is a new node.

**Human versus accepted-AI attribution.**
- The AI never holds an Automerge actor. Invariant 1 becomes machine-checkable: every change in `body`'s history has `author` equal to a `role='human'` pubkey (`assertNoAgentAuthors`).
- The 3.5.0 `author` field **[src]** stamps the pubkey on each change. Actor ids stay random per session, because reusing one actor across two replicas corrupts sequence numbers.
- Accepted-AI provenance is the `ai` mark. A mark follows its characters through concurrent edits and travels with an exported doc. Unmarking of human keystrokes inside the span is Phase 4 logic; Phase 1 only proves marks survive merge (spike test).

**What deliberately is not in the CRDT.**
- **L1 events, bursts, lineage, threads, proposals, the taste profile:** these are private by invariant 2. Anything in the doc replicates to every future collaborator, and the CRDT cannot un-share it. History is derivable from the DAG anyway; lineage is a lossy LLM interpretation, which has no business in a merge structure.
- **Selections and focus events:** they are not changes.
- **What the doc exposes:** only the text, the paragraph identities, and a minimal "this span was AI-originated" mark.
- **Rejected alternative: Automerge block markers (`splitBlock`).**
  - They are CRDT-native paragraphs and the ideal fit.
  - Each marker occupies an index slot and shows up as U+FFFC in the string, so the CM doc no longer equals the markdown source.
  - The existing binding would render them as `[object Object]`.
  - Behavior of deleting across markers is unverified.
  - I would revisit this only if cursor anchors prove fragile.

**CM6: is a decoration enough?** No. Decorations are view-derived, ephemeral and not authoritative. Automerge `Cursor`s are the Yjs-relative-position equivalent, so no extra position-map library is needed. The design has two parts:
- A CM `StateField` holds the live paragraph map, mapped through each `ChangeSet`. It drives the gutter markers and the "spatial jump" trigger.
- The CRDT anchors are the durable truth.
- A fuzz test asserts the two agree after random local and remote edit sequences.

---

## 4. Compatibility findings

### 4.1 `@automerge/automerge-codemirror@0.2.0` with `@automerge/automerge@3.5.0`
- **It does not pin 2.x.** `dependencies` has `"@automerge/automerge": "^3.0.0"`. Its changelog for 0.2.0 reads "Update the automerge dependency to 3.0.0". It was published 2025-07-21, a week after automerge 3.0.0 (2025-07-14). The latest tag is 0.2.0 and there has been no release since **[reg][src]**.
- Everything it calls (`getHeads`, `diff`, `splice`, `equals`) exists in 3.5.0's `implementation.d.ts` **[src]**. Nobody has tested the pair, and I did not run it.
- It declares automerge, `codemirror`, `@codemirror/view` and `@codemirror/state` as **dependencies, not peers** **[reg]**. A second copy of any of them means two WASM instances or the "multiple @codemirror/state" failure.
- The whole package is five small files **[src]**:
  - It ignores marks and blocks.
  - It replaces the whole document on a string `put`.
  - It has no hook to attach `author` or to add anchor ops to the same change.
- **Decision: vendor the ~80 lines** into `src/automerge/cmBinding.ts` (MIT, attributed).
  - Cost: we own the reconcile loop and must fuzz it. We would want that fuzz test anyway.
  - Alternative: install 0.2.0 and wrap the handle. This works for a spike but still leaves the duplicate-instance hazard.
  - The downgrade-to-2.x route is **not needed**.

### 4.2 JS 3.5.0 versus Rust 0.12.0; WASM versus native
- The tag `js/automerge-3.5.0` contains `rust/automerge/Cargo.toml` at version `0.12.0`, the same as crates.io latest **[src][reg]**. The wasm wrapper builds against that path crate. There is **no format skew**.
- **JS owns the live document and `load`/`save`.**
  - The editor needs a synchronous call per keystroke, and IPC per keystroke is not acceptable.
  - Rust stores opaque change bytes plus metadata that JS supplies.
  - **Phase 1 does not depend on the Rust `automerge` crate.** Only one implementation touches the format. Rust-side verification of hash and deps on ingest (`load_incremental`) can be added later without a migration.
- **WASM entrypoint.**
  - `@automerge/automerge` resolves under the `browser` condition to `fullfat_bundler`, which needs `vite-plugin-wasm` and top-level await. Those plugins declare Vite `^8` support, but I have not seen them work on Vite 8's bundler **[reg][src]**.
  - The default `import` entry is `fullfat_base64`. It inlines the WASM and calls `initSync` at import time, which is a 4.86 MB JS file **[src]**. Chromium restricts synchronous WASM compile on the main thread to 4 KB, which would hit WebView2 on Windows **[mem]**.
  - **Decision: use `@automerge/automerge/slim` with an explicit `initializeWasm(url)`.** The wasm is imported with `?url` from the package's `./automerge.wasm` export **[src]**. This needs no Vite plugin and no top-level await. The cost is an async boot step, which the vault-open sequence needs anyway.
  - The vendored binding must import the same slim module. This is why vendoring matters.
- **`@automerge/automerge-repo`: skip in Phase 1.**
  - Its `latest` dist-tag points at the prerelease `2.6.0-alpha.3`, so a bare `npm i` installs an alpha **[reg]**. The newest stable is 2.5.6; its dependency range is `@automerge/automerge 2.2.8 - 3` **[reg]**.
  - Its storage adapter duplicates `am_changes`.
  - Future Nostr and WebRTC sync uses the raw sync protocol (`saveSince`, `getChangesSince`), not repo network adapters.
  - If adopted later, write a `StorageAdapter` over our Tauri commands. The handle shape stays the same.
- **Author field.** `author` on `init`/`load` and in change metadata (`getAuthor`, `getActorsForAuthor`) is new in 3.5.0 **[src]**. Whether a 64-hex author is accepted is **[mem]** and is tested in the spike. It is hashed into the change but not signed.

### 4.3 Tauri 2.13
- **CSP.** Tauri's docs say WASM needs `'wasm-unsafe-eval'` in `script-src` **[docs]**. Set `app.security.csp` explicitly: `default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; connect-src ipc: http://ipc.localhost`. LLM calls go through Rust, so no remote origin is ever needed in `connect-src`.
- **`tauri-plugin-sql` versus explicit `rusqlite` commands. Decision: explicit commands.**
  - The plugin's latest stable is 2.7.0 and the crate also has `3.0.0-alpha.3` **[reg]**. It uses sqlx and defines migrations as Rust structs **[docs]**.
  - It hands the webview a generic `execute`/`select` capability. Our invariants (append-only, ack means fsync, no AI authorship) belong in Rust behind typed commands.
  - Its JSON transport turns BLOBs into number arrays. Tauri 2 raw bodies (`tauri::ipc::Request`, `InvokeBody::Raw`) and `tauri::ipc::Response` carry bytes directly **[docs]**.
  - `rusqlite 0.43.0` pulls `libsqlite3-sys ^0.40.0` and has a `bundled-sqlcipher` feature **[reg]**.
  - Migrations: `rusqlite_migration` (`user_version`), crate version 2.9.0 per `cargo search` today, not otherwise checked.
- **Crypto crates** (all from `cargo search` / registry today; whether they compile together is **[mem]** until the spike runs):
  - `secp256k1 0.33.1`, `bip32 0.6.0` and `bip39 3.0.0`. `bip32` declares optional `secp256k1 ^0.33` and `k256 ^0.14` backends **[reg]**.
  - I pick `secp256k1`, the C `libsecp256k1` binding, because Nostr signatures are BIP-340 Schnorr and the C compiler is already required by bundled SQLite. `k256` is the pure-Rust fallback.
  - `chacha20poly1305 0.11.0` and `keyring 4.2.0`.
  - The legacy `Cargo.toml` pins `chacha20poly1305 0.10`, so this is an upgrade, not a carry-over.
- **NIP-06** specifies `m/44'/1237'/<account>'/0/0` and publishes test vectors **[src: NIP-06 text]**. Its header marks it `draft unrecommended` ("prefer a single nsec"). See Q5.

### 4.4 Toolchain notes
- Today's registry latest **[reg]**: Vite 8.4.1, React 19.3.1, Vitest 5.1.2, TypeScript 7.0.2, `@vitejs/plugin-react` 6.3.1 (peer `vite ^8`), `@codemirror/state` 6.7.6.
- `codemirror` and `@codemirror/view` are the versions you gave.
- The legacy repo is on Vite 5 and Vitest 2. Scaffolding should pin exact versions in a lockfile and run the spike on that exact set before any feature work.

---

## 5. Risks and open questions

1. **Vendor the CM binding (my recommendation) or take `automerge-codemirror@0.2.0` as-is?** If deferred, I wrap the package for the spike and the duplicate-instance and same-change-anchor problems surface later. Anchor atomicity then needs a rewrite.
2. **Anchor model.** Do you accept cursor-witness anchors with `end` written at edit time? The alternative is Automerge block markers, which cost markdown-source fidelity. If deferred, Phase 1 cannot define `node_id` and nothing downstream can start.
3. **Paragraph definition.** Is a blank-line-separated block acceptable for Phase 1, or must headings, list items and code fences be their own nodes? Using Lezer block boundaries is possible but couples the "pure" layer to CM. If deferred, I use blank-line blocks and a later change re-mints ids.
4. **Is silent key creation backed only by the OS keychain acceptable?** There is no recovery if the keychain item is lost, which is the price of invariant 4. Should "Export recovery phrase" exist in Phase 1, or is it a Phase 5 item? If deferred, a reinstall silently orphans the identity and all `author` stamps.
5. **NIP-06 is marked `unrecommended`.** Keep the NIP-06 account-per-agent derivation, or use a plain HKDF from one seed with a private path scheme? NIP-06 is interoperable with other Nostr tooling. HKDF avoids the "unrecommended" flag and BIP-32 hardened-path baggage. If deferred, I use NIP-06 as the spec says.
6. **Is the SQLite file encrypted at rest (SQLCipher keyed by the same KEK)?** The legacy app encrypted its journal. Deferring costs a one-time `sqlcipher_export` migration, but it changes the `rusqlite` feature flags and the bundled C build now.
7. **Signatures.** Stamp-only in Phase 1 (`author` field, `sig` columns NULL)? Detached signatures over change hashes can be added later without altering the Automerge bytes. If deferred, nothing breaks, but untrusted peers cannot be admitted later.
8. **Undo.** Use CM `history()`? Each undo becomes a normal new change, so the log stays lossless but not self-describing. The alternative is explicit `undo` events, as the legacy app did. If deferred, I use CM `history()` and L1 sees undo as ordinary insert/delete.
9. **Is the "ai-originated" mark visible to future collaborators acceptable under invariant 2?** It carries only an opaque proposal id. If not, attribution moves to SQLite cursor spans, which lose portability with the document. Phase 1 only reserves the shape.
10. **Persist on every change, or batch?** I propose one `append_changes` per Automerge change with `synchronous=FULL`, acked before the badge reads "Saved to this device". If you want debounced writes, the badge must show "Unsaved" for the debounce window.
11. **Cut/paste identity.** The in-process "last cut" register is cheap, but text typed in another app and pasted back becomes a new node. Is that acceptable lineage for "what became what"?
12. **TypeScript 7 / Vite 8 / Vitest 5 versus the older stack the legacy repo ran.** I will pin Vite 8, Vitest 5 and the newest TypeScript that passes the spike. Say so if you would rather stay on Vite 5 for stability.

---

## Phase 1 exit criteria

Every item is checkable by a command's exit code or a file on disk.

1. `npm test` exits 0, including:
   - `automerge/spike.test.ts`: slim init via `initializeWasm`; `init({author: <64-hex>})` round-trips through `save`/`load` and `getAuthor`; `getCursor` works inside `change()`; two concurrent peers insert inside an `ai`-marked range and merge, and the mark spans the expected text.
   - `nodes/resolve.test.ts`: typing, split, backspace-merge and whole-paragraph delete yield the expected `born`/`end` transitions.
   - `nodes/fuzz.test.ts`: after 1000 random local and remote edit sequences, the CM `StateField` paragraph map equals `resolveAnchors(doc)`, and the CM text equals `doc.body`.
   - `attribution/invariant.test.ts`: `assertNoAgentAuthors` fails on a doc containing an agent-authored change.
   - `storage/memory.test.ts`: the memory adapter never produces a `DurableAck`, and `tsc` rejects constructing one outside `tauri.ts`.
   - `contract.test.ts`: every `contract/fixtures/*.json` validates.
2. `cargo test --manifest-path src-tauri/Cargo.toml` exits 0 without the `desktop` feature (no webview compiled), including:
   - `keys::nip06_vector_0`: the mnemonic "leader monkey parrot ring guide accident before fence cannon height naive bean" at account 0 yields public key `17162c921dc4d2518f9a101db33695df1afb56ab82f5ff3e5da6eec3ca5cd917`.
   - `keys::agent_derivation_deterministic`: account 1 is stable across runs and differs from account 0.
   - `seal::roundtrip_and_aad_binding`: the seed seals and opens; opening with a different pubkey AAD fails.
   - `store::append_only_triggers`: `UPDATE` and `DELETE` on `l1_events` and `am_changes` abort.
   - `store::migration_applies_and_is_idempotent`: `0001_init.sql` applies to `:memory:` and `PRAGMA foreign_key_check` is empty.
   - `store::crash_durability`: a change is acked only after commit; reopening the file returns identical bytes.
   - `contract::fixtures_deserialize`: every fixture deserializes into the Rust DTOs.
3. `l1::rebuild_equals_incremental` (Vitest plus Rust, shared fixture): rebuilding derived L1 and `nodes` rows from `am_changes` alone equals the incrementally written rows.
4. `npm run build` and `npm run tauri build -- --debug` exit 0. `tauri.conf.json` contains `'wasm-unsafe-eval'` and the capabilities file names no `sql:*` permission.
5. `tests/e2e/relaunch.test` (Tauri-driven): type text, quit, relaunch. The editor shows the same text; `stet.db` exists in the app-data directory; `SELECT count(*) FROM l1_events` is greater than 0; `SELECT count(*) FROM keys WHERE role='human'` is 1 and `SELECT count(*) FROM keys WHERE role='agent'` is 1. A second launch produces no new `keys` rows.
6. `grep -c "BEGIN PRIVATE\|nsec1" stet.db` returns 0, and the raw seed bytes do not appear in the file (asserted by `store::no_plaintext_secret`).
7. `npm run dev` in a plain browser: a Playwright check asserts the badge text is "In memory", the identity label is "ephemeral", and `localStorage` and `indexedDB` hold no key material.
