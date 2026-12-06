-- 0001_init: Phase 1 schema, verbatim from docs/PROPOSAL.md §2.
-- Conventions: integer-ms timestamps (*_ms); hashes/keys are BLOBs with length CHECKs.

-- Documents
CREATE TABLE docs (
  doc_id      TEXT PRIMARY KEY CHECK (length(doc_id) = 32),   -- random 16 bytes hex, minted in Rust
  title       TEXT NOT NULL DEFAULT '',
  created_ms  INTEGER NOT NULL
) STRICT;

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
