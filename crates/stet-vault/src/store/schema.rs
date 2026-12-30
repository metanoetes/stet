//! Locked SQLite STRICT schema from `docs/CORE_SCHEMA.md`, plus append-only triggers.
//!
//! The DDL below is emitted verbatim for a fresh vault. The only additions to the locked tables,
//! indexes, and cycle triggers are the required append-only triggers on `post_changes` and the
//! matching immutability triggers on `bursts` (the PULSE contract says persisted burst rows are
//! immutable). `PRAGMA user_version` is the schema version: zero means "fresh and safe to
//! initialize", the expected value means "verified and reusable", anything else fails closed.
//!
//! v6 (the Arrow graph slice) adds the `posts.role` / `canonical_key` / `data_json` / `source_ref`
//! / `source_meta_json` facet columns, the `post_edges.anchor_node_id` / `data_json` columns, the
//! typed traversal and active-dedupe indexes, the `scaffold_runs` ledger, and renames the dissolved
//! `tag` Arrow to `subtag_of` while migrating. A fresh vault gets the columns inline; an existing
//! v5 file gets them through [`ARROW_V6_MIGRATION_DDL`] in the same ordered transaction.
//!
//! v7 (the retrieval slice) adds the FTS5 full-text index `post_nodes_fts` over every `post_nodes`
//! row (see [`super::search`]). A fresh vault creates it empty; a v6 file gets it created and
//! populated from the existing projection in the same transaction. Nothing reads the index before
//! [`verify_schema`] has passed.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OptionalExtension, Transaction};

use super::error::StoreError;
use super::key::Key;

const V7_SEARCH_INDEX_DDL: &str = "CREATE VIRTUAL TABLE post_nodes_fts USING fts5( \
     post_id UNINDEXED, \
     node_id UNINDEXED, \
     kind UNINDEXED, \
     text, \
     tokenize = 'unicode61 remove_diacritics 2' \
   )";

fn fts5_available(conn: &Connection) -> Result<bool, StoreError> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM pragma_compile_options WHERE compile_options LIKE 'ENABLE_FTS5%'",
        [],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn rebuild_v7_fts_in_tx(tx: &Transaction<'_>) -> Result<usize, StoreError> {
    tx.execute("DELETE FROM post_nodes_fts", [])?;
    let indexed = tx.execute(
        "INSERT INTO post_nodes_fts (post_id, node_id, kind, text) \
         SELECT post_id, node_id, kind, text FROM post_nodes ORDER BY post_id, ordinal, node_id",
        [],
    )?;
    Ok(indexed)
}

/// Open and initialize a real encrypted SQLCipher v7 database for v7→v8 migration integration tests.
#[doc(hidden)]
pub fn open_v7_fixture_conn(path: &Path, key: Key) -> Result<Connection, StoreError> {
    let mut conn = Connection::open(path)?;
    set_busy_timeout(&conn)?;
    unlock(&conn, &key)?;
    apply_pragmas(&conn, true)?;
    setup_schema(&mut conn)?;
    Ok(conn)
}

/// The schema version written to `PRAGMA user_version`.
///
/// v1 is the WP2 core. v2 appends the WP4 taste ledger. v3 appends immutable semantic lineage
/// nodes. v4 appends persistent Active Mode margin cards. v5 appends Arrow votes and walks. v6 adds
/// the Arrow graph facet columns, typed/unique edge indexes, the `scaffold_runs` ledger, and the
/// `tag` → `subtag_of` vocabulary migration. v7 adds the FTS5 search index over `post_nodes`.
pub const SCHEMA_VERSION: i64 = 7;

/// The user-visible tables the locked schema must contain.
pub(crate) const REQUIRED_TABLES: &[&str] = &[
    "actors",
    "posts",
    "post_edges",
    "post_changes",
    "post_snapshots",
    "post_nodes",
    "pulse_batches",
    "bursts",
    "taste_rules",
    "taste_evidence",
    "taste_snapshots",
    "lineage_nodes",
    "margin_cards",
    "edge_votes",
    "edge_walks",
    "scaffold_runs",
    // v7: the FTS5 virtual table over `post_nodes` (its `post_nodes_fts_*` shadow tables are
    // created by SQLite and verified indirectly through it).
    "post_nodes_fts",
];

/// The named indexes the locked schema must contain.
pub(crate) const REQUIRED_INDEXES: &[&str] = &[
    "posts_parent",
    "posts_board_visibility",
    "posts_author",
    "post_edges_source_status",
    "post_edges_target_status",
    "post_changes_post_tx",
    "pulse_batches_post_received",
    "bursts_post_high_friction",
    "taste_rules_scope",
    "taste_evidence_kind",
    "taste_snapshots_latest",
    "lineage_nodes_post",
    "lineage_nodes_burst",
    "margin_cards_post_status",
    "edge_votes_edge",
    "edge_walks_edge",
    "posts_source_ref",
    "posts_canonical_key",
    "post_edges_type_source_status",
    "post_edges_type_target_status",
    "post_edges_active_dedupe",
    "post_edges_alias_of_unique",
    "scaffold_runs_post_content",
    "scaffold_runs_status",
];

/// Every trigger the store expects after setup.
pub(crate) const REQUIRED_TRIGGERS: &[&str] = &[
    "posts_no_cycle_on_insert",
    "posts_no_cycle_on_parent_update",
    "post_changes_no_update",
    "post_changes_no_delete",
    "bursts_no_update",
    "bursts_no_delete",
    "taste_evidence_no_update",
    "taste_evidence_no_delete",
    "taste_snapshots_no_update",
    "taste_snapshots_no_delete",
    "lineage_nodes_no_update",
    "lineage_nodes_no_delete",
    "margin_cards_content_immutable",
    "margin_cards_no_delete",
    "edge_walks_no_update",
    "edge_walks_no_delete",
    "scaffold_runs_content_immutable",
    "scaffold_runs_terminal_immutable",
    "scaffold_runs_no_delete",
];

/// The v6 facet columns that must be present on their table (checked through
/// `PRAGMA table_info`). A v5 file that was merely re-stamped `user_version = 6` fails closed here.
pub(crate) const REQUIRED_COLUMNS: &[(&str, &str)] = &[
    ("posts", "role"),
    ("posts", "canonical_key"),
    ("posts", "data_json"),
    ("posts", "source_ref"),
    ("posts", "source_meta_json"),
    ("post_edges", "anchor_node_id"),
    ("post_edges", "data_json"),
];

/// The complete locked schema. `execute_batch` runs this inside one transaction on a fresh vault.
pub(crate) const SCHEMA_DDL: &str = r#"
CREATE TABLE actors (
  pubkey         BLOB PRIMARY KEY CHECK (length(pubkey) = 32),
  kind           TEXT NOT NULL CHECK (kind IN ('human','bot')),
  label          TEXT NOT NULL CHECK (length(trim(label)) > 0),
  parent_pubkey  BLOB REFERENCES actors(pubkey) ON DELETE RESTRICT,
  created_at     INTEGER NOT NULL CHECK (created_at >= 0),
  CHECK (kind = 'human' OR parent_pubkey IS NOT NULL)
) STRICT;

CREATE TABLE posts (
  post_id          TEXT PRIMARY KEY CHECK (length(post_id) > 0),
  parent_post_id   TEXT REFERENCES posts(post_id) ON DELETE RESTRICT,
  author_pubkey    BLOB NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  board            TEXT NOT NULL CHECK (length(trim(board)) > 0),
  visibility       TEXT NOT NULL CHECK (visibility IN ('canon','open','collapsed','pruned')),
  vault_only       INTEGER NOT NULL DEFAULT 0 CHECK (vault_only IN (0,1)),
  created_at       INTEGER NOT NULL CHECK (created_at >= 0),
  -- v6 Arrow graph facet. The role separates concept / DSH message / skill posts from ordinary
  -- claims; the unique indexes on source_ref and canonical_key live in ARROW_GRAPH_DDL.
  role             TEXT NOT NULL DEFAULT 'post'
                     CHECK (role IN ('post','concept','dsh_prompt','dsh_response','skill')),
  canonical_key    TEXT,
  data_json        TEXT NOT NULL DEFAULT '{}'
                     CHECK (json_valid(data_json) AND json_type(data_json) = 'object'),
  source_ref       TEXT,
  source_meta_json TEXT NOT NULL DEFAULT '{}'
                     CHECK (json_valid(source_meta_json) AND json_type(source_meta_json) = 'object'),
  CHECK (parent_post_id IS NULL OR parent_post_id <> post_id)
) STRICT;

CREATE INDEX posts_parent ON posts(parent_post_id);
CREATE INDEX posts_board_visibility ON posts(board, visibility);
CREATE INDEX posts_author ON posts(author_pubkey);

CREATE TRIGGER posts_no_cycle_on_insert
BEFORE INSERT ON posts
WHEN NEW.parent_post_id IS NOT NULL
BEGIN
  SELECT RAISE(ABORT, 'posts.parent_post_id would create a cycle')
  WHERE EXISTS (
    WITH RECURSIVE ancestors(id) AS (
      SELECT NEW.parent_post_id
      UNION
      SELECT p.parent_post_id FROM posts p JOIN ancestors a ON p.post_id = a.id
      WHERE p.parent_post_id IS NOT NULL
    )
    SELECT 1 FROM ancestors WHERE id = NEW.post_id
  );
END;

CREATE TRIGGER posts_no_cycle_on_parent_update
BEFORE UPDATE OF parent_post_id ON posts
WHEN NEW.parent_post_id IS NOT NULL
BEGIN
  SELECT RAISE(ABORT, 'posts.parent_post_id would create a cycle')
  WHERE EXISTS (
    WITH RECURSIVE ancestors(id) AS (
      SELECT NEW.parent_post_id
      UNION
      SELECT p.parent_post_id FROM posts p JOIN ancestors a ON p.post_id = a.id
      WHERE p.parent_post_id IS NOT NULL
    )
    SELECT 1 FROM ancestors WHERE id = NEW.post_id
  );
END;

CREATE TABLE post_edges (
  edge_id           TEXT PRIMARY KEY CHECK (length(edge_id) > 0),
  source_post_id    TEXT NOT NULL REFERENCES posts(post_id) ON DELETE RESTRICT,
  target_post_id    TEXT NOT NULL REFERENCES posts(post_id) ON DELETE RESTRICT,
  edge_type         TEXT NOT NULL CHECK (length(trim(edge_type)) BETWEEN 1 AND 64),
  author_pubkey     BLOB NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  rationale         TEXT NOT NULL DEFAULT '',
  status            TEXT NOT NULL CHECK (status IN ('proposed','canon','pruned')),
  created_at        INTEGER NOT NULL CHECK (created_at >= 0),
  -- v6 Arrow anchor and evidence. anchor_node_id points at a source-side node but carries no FK
  -- (node rows are rewritten); the quote/hash/confidence payload goes inside data_json. The two
  -- columns sit after created_at so a fresh vault and a migrated v5 vault share one layout.
  anchor_node_id    TEXT CHECK (anchor_node_id IS NULL OR length(trim(anchor_node_id)) > 0),
  data_json         TEXT NOT NULL DEFAULT '{}'
                       CHECK (json_valid(data_json) AND json_type(data_json) = 'object'),
  CHECK (source_post_id <> target_post_id)
) STRICT;

CREATE INDEX post_edges_source_status ON post_edges(source_post_id, status);
CREATE INDEX post_edges_target_status ON post_edges(target_post_id, status);

CREATE TABLE post_changes (
  tx_id          INTEGER PRIMARY KEY AUTOINCREMENT,
  post_id        TEXT NOT NULL REFERENCES posts(post_id) ON DELETE RESTRICT,
  author_pubkey  BLOB NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  change_hash    BLOB NOT NULL CHECK (length(change_hash) = 32),
  heads_json     TEXT NOT NULL CHECK (json_valid(heads_json) AND json_type(heads_json) = 'array'),
  change_bytes   BLOB NOT NULL CHECK (length(change_bytes) > 0),
  created_at     INTEGER NOT NULL CHECK (created_at >= 0),
  UNIQUE (post_id, change_hash)
) STRICT;

CREATE INDEX post_changes_post_tx ON post_changes(post_id, tx_id);

CREATE TABLE post_snapshots (
  post_id    TEXT PRIMARY KEY REFERENCES posts(post_id) ON DELETE RESTRICT,
  tx_id      INTEGER NOT NULL REFERENCES post_changes(tx_id) ON DELETE RESTRICT,
  bytes      BLOB NOT NULL CHECK (length(bytes) > 0),
  created_at INTEGER NOT NULL CHECK (created_at >= 0)
) STRICT;

CREATE TABLE post_nodes (
  post_id          TEXT NOT NULL REFERENCES posts(post_id) ON DELETE RESTRICT,
  node_id          TEXT NOT NULL CHECK (length(node_id) > 0),
  ordinal          INTEGER NOT NULL CHECK (ordinal >= 0),
  kind             TEXT NOT NULL CHECK (kind IN ('paragraph','heading')),
  text             TEXT NOT NULL,
  attribution_json TEXT NOT NULL CHECK (json_valid(attribution_json)),
  tx_id            INTEGER NOT NULL REFERENCES post_changes(tx_id) ON DELETE RESTRICT,
  PRIMARY KEY (post_id, node_id),
  UNIQUE (post_id, ordinal)
) STRICT;

CREATE TABLE pulse_batches (
  batch_id    INTEGER PRIMARY KEY AUTOINCREMENT,
  post_id     TEXT NOT NULL REFERENCES posts(post_id) ON DELETE RESTRICT,
  session_id  TEXT NOT NULL CHECK (length(session_id) > 0),
  batch_seq   INTEGER NOT NULL CHECK (batch_seq >= 1),
  schema      TEXT NOT NULL CHECK (schema = 'stet.pulse.batch.v1'),
  payload     TEXT NOT NULL CHECK (json_valid(payload)),
  received_at INTEGER NOT NULL CHECK (received_at >= 0),
  UNIQUE (session_id, batch_seq)
) STRICT;

CREATE INDEX pulse_batches_post_received ON pulse_batches(post_id, received_at);

CREATE TABLE bursts (
  burst_id        INTEGER PRIMARY KEY AUTOINCREMENT,
  post_id         TEXT NOT NULL REFERENCES posts(post_id) ON DELETE RESTRICT,
  node_id         TEXT NOT NULL,
  tx_first        INTEGER NOT NULL REFERENCES post_changes(tx_id) ON DELETE RESTRICT,
  tx_last         INTEGER NOT NULL REFERENCES post_changes(tx_id) ON DELETE RESTRICT,
  t_start_hw_us   INTEGER NOT NULL CHECK (t_start_hw_us >= 0),
  t_end_hw_us     INTEGER NOT NULL CHECK (t_end_hw_us >= t_start_hw_us),
  close_reason    TEXT NOT NULL CHECK (close_reason IN
                    ('pause','node_jump','enter','paste','big_delete','undo','ai_resolution')),
  high_friction   INTEGER NOT NULL CHECK (high_friction IN (0,1)),
  snapshot_json   TEXT NOT NULL CHECK (json_valid(snapshot_json)),
  created_at      INTEGER NOT NULL CHECK (created_at >= 0),
  UNIQUE (post_id, node_id, tx_first, tx_last, close_reason)
) STRICT;

CREATE INDEX bursts_post_high_friction ON bursts(post_id, high_friction, t_end_hw_us);

-- CORE_SCHEMA §3: post_changes is append-only. Lossless history is never rewritten or deleted.
CREATE TRIGGER post_changes_no_update
BEFORE UPDATE ON post_changes
BEGIN
  SELECT RAISE(ABORT, 'post_changes is append-only');
END;

CREATE TRIGGER post_changes_no_delete
BEFORE DELETE ON post_changes
BEGIN
  SELECT RAISE(ABORT, 'post_changes is append-only');
END;

-- docs/TRACE_SCHEMA.md §5: persisted burst rows are immutable.
CREATE TRIGGER bursts_no_update
BEFORE UPDATE ON bursts
BEGIN
  SELECT RAISE(ABORT, 'bursts is append-only');
END;

CREATE TRIGGER bursts_no_delete
BEFORE DELETE ON bursts
BEGIN
  SELECT RAISE(ABORT, 'bursts is append-only');
END;
"#;

/// WP4 v2 additions: explicit author rules, append-only evidence, and immutable numbered snapshots.
const TASTE_DDL: &str = r#"
CREATE TABLE taste_rules (
  rule_id         TEXT PRIMARY KEY CHECK (length(rule_id) > 0),
  author_pubkey   BLOB NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  scope           TEXT NOT NULL CHECK (scope IN ('global','project','document')),
  scope_ref       TEXT NOT NULL,
  polarity        TEXT NOT NULL CHECK (polarity IN ('prefer','avoid')),
  instruction     TEXT NOT NULL CHECK (length(trim(instruction)) > 0),
  active          INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0,1)),
  created_at      INTEGER NOT NULL CHECK (created_at >= 0),
  updated_at      INTEGER NOT NULL CHECK (updated_at >= created_at),
  CHECK ((scope = 'global' AND scope_ref = '') OR
         (scope <> 'global' AND length(trim(scope_ref)) > 0))
) STRICT;

CREATE INDEX taste_rules_scope ON taste_rules(scope, scope_ref, active);

CREATE TABLE taste_evidence (
  evidence_id    TEXT PRIMARY KEY CHECK (length(evidence_id) > 0),
  kind           TEXT NOT NULL CHECK (kind IN
                    ('diction','style','revision','rejection','acceptance')),
  polarity       TEXT NOT NULL CHECK (polarity IN ('positive','negative')),
  scope          TEXT NOT NULL CHECK (scope IN ('global','project','document')),
  scope_ref      TEXT NOT NULL,
  subject        TEXT NOT NULL CHECK (length(trim(subject)) > 0),
  detail_json    TEXT NOT NULL CHECK (json_valid(detail_json)),
  post_id        TEXT REFERENCES posts(post_id) ON DELETE RESTRICT,
  node_id        TEXT,
  tx_id          INTEGER REFERENCES post_changes(tx_id) ON DELETE RESTRICT,
  origin         TEXT NOT NULL CHECK (origin IN
                    ('human','human_adopted','ai','quoted','imported')),
  observed_at    INTEGER NOT NULL CHECK (observed_at >= 0),
  CHECK ((scope = 'global' AND scope_ref = '') OR
         (scope <> 'global' AND length(trim(scope_ref)) > 0)),
  CHECK ((post_id IS NULL AND node_id IS NULL AND tx_id IS NULL) OR
         (post_id IS NOT NULL AND node_id IS NOT NULL AND tx_id IS NOT NULL))
) STRICT;

CREATE INDEX taste_evidence_kind ON taste_evidence(kind, polarity, scope, scope_ref);

CREATE TABLE taste_snapshots (
  snapshot_id      TEXT PRIMARY KEY CHECK (length(snapshot_id) > 0),
  scope            TEXT NOT NULL CHECK (scope IN ('global','project','document')),
  scope_ref        TEXT NOT NULL,
  schema           TEXT NOT NULL CHECK (schema = 'stet.taste.profile.v1'),
  algorithm_version TEXT NOT NULL CHECK (length(trim(algorithm_version)) > 0),
  corpus_watermark TEXT NOT NULL CHECK (length(trim(corpus_watermark)) > 0),
  profile_json     TEXT NOT NULL CHECK (json_valid(profile_json)),
  created_at       INTEGER NOT NULL CHECK (created_at >= 0),
  CHECK ((scope = 'global' AND scope_ref = '') OR
         (scope <> 'global' AND length(trim(scope_ref)) > 0)),
  UNIQUE (scope, scope_ref, corpus_watermark, algorithm_version)
) STRICT;

CREATE INDEX taste_snapshots_latest
  ON taste_snapshots(scope, scope_ref, created_at, snapshot_id);

CREATE TRIGGER taste_evidence_no_update
BEFORE UPDATE ON taste_evidence
BEGIN
  SELECT RAISE(ABORT, 'taste_evidence is append-only');
END;

CREATE TRIGGER taste_evidence_no_delete
BEFORE DELETE ON taste_evidence
BEGIN
  SELECT RAISE(ABORT, 'taste_evidence is append-only');
END;

CREATE TRIGGER taste_snapshots_no_update
BEFORE UPDATE ON taste_snapshots
BEGIN
  SELECT RAISE(ABORT, 'taste snapshots are immutable');
END;

CREATE TRIGGER taste_snapshots_no_delete
BEFORE DELETE ON taste_snapshots
BEGIN
  SELECT RAISE(ABORT, 'taste snapshots are immutable');
END;
"#;

/// WP4 v3 additions: immutable semantic classifications of high-friction bursts.
const LINEAGE_DDL: &str = r#"
CREATE TABLE lineage_nodes (
  lineage_id  TEXT PRIMARY KEY CHECK (length(lineage_id) > 0),
  post_id     TEXT NOT NULL REFERENCES posts(post_id) ON DELETE RESTRICT,
  node_id     TEXT NOT NULL CHECK (length(node_id) > 0),
  burst_id    INTEGER NOT NULL REFERENCES bursts(burst_id) ON DELETE RESTRICT,
  tx_id       INTEGER NOT NULL REFERENCES post_changes(tx_id) ON DELETE RESTRICT,
  kind        TEXT NOT NULL CHECK (kind IN
                ('tone_shift','abandoned_branch','ai_rejection','structural_cut','refinement')),
  before_text TEXT NOT NULL,
  after_text  TEXT NOT NULL,
  summary     TEXT NOT NULL CHECK (length(trim(summary)) > 0),
  detail_json TEXT NOT NULL CHECK (json_valid(detail_json)),
  created_at  INTEGER NOT NULL CHECK (created_at >= 0)
) STRICT;

CREATE INDEX lineage_nodes_post ON lineage_nodes(post_id, created_at, lineage_id);
CREATE INDEX lineage_nodes_burst ON lineage_nodes(burst_id);

CREATE TRIGGER lineage_nodes_no_update
BEFORE UPDATE ON lineage_nodes
BEGIN
  SELECT RAISE(ABORT, 'lineage_nodes are immutable');
END;

CREATE TRIGGER lineage_nodes_no_delete
BEFORE DELETE ON lineage_nodes
BEGIN
  SELECT RAISE(ABORT, 'lineage_nodes are immutable');
END;
"#;

/// WP4 v4: persistent margin cards. A card is a reviewable row, never a body change.
const MARGIN_DDL: &str = r#"
CREATE TABLE margin_cards (
  card_id         TEXT PRIMARY KEY CHECK (length(card_id) > 0),
  post_id         TEXT NOT NULL REFERENCES posts(post_id) ON DELETE RESTRICT,
  target_node_id  TEXT NOT NULL CHECK (length(target_node_id) > 0),
  author_pubkey   BLOB NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  recipe          TEXT NOT NULL CHECK (recipe IN
                    ('undo_fork','cut_check','loop_breaker','voice_drift','stall_bridge')),
  kind            TEXT NOT NULL CHECK (kind IN ('comment','inline_edit')),
  body            TEXT NOT NULL CHECK (length(trim(body)) > 0),
  diff_from       TEXT,
  diff_to         TEXT,
  rationale       TEXT NOT NULL CHECK (length(trim(rationale)) > 0),
  evidence_json   TEXT NOT NULL CHECK (json_valid(evidence_json)),
  status          TEXT NOT NULL CHECK (status IN ('proposed','accepted','modified','dismissed')),
  created_at      INTEGER NOT NULL CHECK (created_at >= 0),
  resolved_at     INTEGER,
  resolved_by     BLOB REFERENCES actors(pubkey) ON DELETE RESTRICT,
  resolution_tx_id INTEGER REFERENCES post_changes(tx_id) ON DELETE RESTRICT,
  CHECK (
    (kind = 'comment' AND diff_from IS NULL AND diff_to IS NULL) OR
    (kind = 'inline_edit' AND diff_from IS NOT NULL AND diff_to IS NOT NULL AND diff_from <> diff_to)
  ),
  CHECK (
    (status = 'proposed' AND resolved_at IS NULL AND resolved_by IS NULL AND resolution_tx_id IS NULL) OR
    (status IN ('accepted','modified') AND resolved_at IS NOT NULL AND resolved_by IS NOT NULL AND resolution_tx_id IS NOT NULL) OR
    (status = 'dismissed' AND resolved_at IS NOT NULL AND resolved_by IS NOT NULL AND resolution_tx_id IS NULL)
  ),
  CHECK (resolved_at IS NULL OR resolved_at >= created_at)
) STRICT;

CREATE INDEX margin_cards_post_status ON margin_cards(post_id, status, created_at);

CREATE TRIGGER margin_cards_content_immutable
BEFORE UPDATE OF card_id, post_id, target_node_id, author_pubkey, recipe, kind, body, diff_from,
  diff_to, rationale, evidence_json, created_at ON margin_cards
BEGIN
  SELECT RAISE(ABORT, 'margin-card content is immutable');
END;

CREATE TRIGGER margin_cards_no_delete
BEFORE DELETE ON margin_cards
BEGIN
  SELECT RAISE(ABORT, 'margin_cards are never deleted');
END;
"#;

const ARROW_STATS_DDL: &str = r#"
CREATE TABLE edge_votes (
  edge_id         TEXT NOT NULL REFERENCES post_edges(edge_id) ON DELETE RESTRICT,
  actor_pubkey    BLOB NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  value           INTEGER NOT NULL CHECK (value IN (-1, 1)),
  created_at      INTEGER NOT NULL CHECK (created_at >= 0),
  PRIMARY KEY (edge_id, actor_pubkey)
) STRICT;

CREATE INDEX edge_votes_edge ON edge_votes(edge_id);

CREATE TABLE edge_walks (
  walk_id         INTEGER PRIMARY KEY AUTOINCREMENT,
  edge_id         TEXT NOT NULL REFERENCES post_edges(edge_id) ON DELETE RESTRICT,
  actor_pubkey    BLOB NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  direction       TEXT NOT NULL CHECK (direction IN ('out', 'in')),
  created_at      INTEGER NOT NULL CHECK (created_at >= 0)
) STRICT;

CREATE INDEX edge_walks_edge ON edge_walks(edge_id);

CREATE TRIGGER edge_walks_no_update
BEFORE UPDATE ON edge_walks
BEGIN
  SELECT RAISE(ABORT, 'edge_walks are append-only');
END;

CREATE TRIGGER edge_walks_no_delete
BEFORE DELETE ON edge_walks
BEGIN
  SELECT RAISE(ABORT, 'edge_walks are append-only');
END;
"#;

/// v5 → v6 for an existing vault: the facet columns with the same definitions as the fresh DDL
/// (ALTER TABLE fills them with their defaults, so every old row keeps its data and reads back as
/// `role = 'post'` with empty JSON objects), then the dissolved `tag` Arrow becomes `subtag_of`
/// with the same source → target direction. No row is deleted; `edge_votes` / `edge_walks` keep
/// pointing at the same `edge_id`. The unique indexes that could reject the result are created
/// afterwards by [`ARROW_GRAPH_DDL`], behind the duplicate pre-check in `setup_schema`.
const ARROW_V6_MIGRATION_DDL: &str = r#"
ALTER TABLE posts ADD COLUMN role TEXT NOT NULL DEFAULT 'post'
  CHECK (role IN ('post','concept','dsh_prompt','dsh_response','skill'));
ALTER TABLE posts ADD COLUMN canonical_key TEXT;
ALTER TABLE posts ADD COLUMN data_json TEXT NOT NULL DEFAULT '{}'
  CHECK (json_valid(data_json) AND json_type(data_json) = 'object');
ALTER TABLE posts ADD COLUMN source_ref TEXT;
ALTER TABLE posts ADD COLUMN source_meta_json TEXT NOT NULL DEFAULT '{}'
  CHECK (json_valid(source_meta_json) AND json_type(source_meta_json) = 'object');

ALTER TABLE post_edges ADD COLUMN anchor_node_id TEXT
  CHECK (anchor_node_id IS NULL OR length(trim(anchor_node_id)) > 0);
ALTER TABLE post_edges ADD COLUMN data_json TEXT NOT NULL DEFAULT '{}'
  CHECK (json_valid(data_json) AND json_type(data_json) = 'object');

UPDATE post_edges SET edge_type = 'subtag_of' WHERE edge_type = 'tag';
"#;

/// v6 graph objects shared by the fresh and the migrated path (one definition, applied once):
/// the post facet indexes, the typed traversal indexes, the active-edge dedupe and functional
/// `alias_of` indexes, and the (not yet written) `scaffold_runs` ledger.
///
/// `post_edges_active_dedupe` keys an active Arrow by `(source, target, edge_type, anchor)`; a
/// pruned row never occupies a slot, so a pruned Arrow can be re-proposed. `anchor_node_id` has no
/// foreign key on purpose: node rows are rewritten by edits, and an orphaned anchor is handled by
/// the host, not by the schema.
const ARROW_GRAPH_DDL: &str = r#"
CREATE UNIQUE INDEX posts_source_ref ON posts(source_ref) WHERE source_ref IS NOT NULL;
CREATE UNIQUE INDEX posts_canonical_key ON posts(canonical_key)
  WHERE role = 'concept' AND visibility <> 'pruned' AND canonical_key IS NOT NULL;

CREATE INDEX post_edges_type_source_status ON post_edges(edge_type, source_post_id, status);
CREATE INDEX post_edges_type_target_status ON post_edges(edge_type, target_post_id, status);
CREATE UNIQUE INDEX post_edges_active_dedupe
  ON post_edges(source_post_id, target_post_id, edge_type, COALESCE(anchor_node_id, ''))
  WHERE status <> 'pruned';
CREATE UNIQUE INDEX post_edges_alias_of_unique ON post_edges(source_post_id)
  WHERE edge_type = 'alias_of' AND status <> 'pruned';

-- Scaffolder ledger (unused until the scaffolder slice). One row per LLM run over one post:
-- inserted as running when the run starts, finished exactly once as committed / failed / skipped.
-- content_tx_id + content_hash pin the post revision the run read; a retry is a new row with
-- attempt + 1. pair_post_id is the read-only context (the other half of a prompt/response pair).
CREATE TABLE scaffold_runs (
  run_id          TEXT PRIMARY KEY CHECK (length(run_id) > 0),
  post_id         TEXT NOT NULL REFERENCES posts(post_id) ON DELETE RESTRICT,
  content_tx_id   INTEGER NOT NULL REFERENCES post_changes(tx_id) ON DELETE RESTRICT,
  content_hash    BLOB NOT NULL CHECK (length(content_hash) = 32),
  pair_post_id    TEXT REFERENCES posts(post_id) ON DELETE RESTRICT,
  trigger_kind    TEXT NOT NULL CHECK (length(trim(trigger_kind)) > 0),
  status          TEXT NOT NULL CHECK (status IN ('running','committed','failed','skipped')),
  attempt         INTEGER NOT NULL DEFAULT 1 CHECK (attempt >= 1),
  model           TEXT CHECK (model IS NULL OR length(trim(model)) > 0),
  tokens_in       INTEGER CHECK (tokens_in IS NULL OR tokens_in >= 0),
  tokens_out      INTEGER CHECK (tokens_out IS NULL OR tokens_out >= 0),
  result_json     TEXT NOT NULL DEFAULT '{}'
                    CHECK (json_valid(result_json) AND json_type(result_json) = 'object'),
  error_code      TEXT CHECK (error_code IS NULL OR length(trim(error_code)) > 0),
  created_at      INTEGER NOT NULL CHECK (created_at >= 0),
  finished_at     INTEGER,
  CHECK (pair_post_id IS NULL OR pair_post_id <> post_id),
  CHECK (finished_at IS NULL OR finished_at >= created_at),
  CHECK ((status = 'running' AND finished_at IS NULL) OR
         (status <> 'running' AND finished_at IS NOT NULL)),
  CHECK ((status = 'failed') = (error_code IS NOT NULL)),
  CHECK (status <> 'skipped' OR (COALESCE(tokens_in, 0) = 0 AND COALESCE(tokens_out, 0) = 0))
) STRICT;

CREATE INDEX scaffold_runs_post_content ON scaffold_runs(post_id, content_hash, created_at);
CREATE INDEX scaffold_runs_status ON scaffold_runs(status, created_at);

CREATE TRIGGER scaffold_runs_content_immutable
BEFORE UPDATE OF run_id, post_id, content_tx_id, content_hash, pair_post_id, trigger_kind,
  attempt, model, created_at ON scaffold_runs
BEGIN
  SELECT RAISE(ABORT, 'scaffold-run content is immutable');
END;

CREATE TRIGGER scaffold_runs_terminal_immutable
BEFORE UPDATE ON scaffold_runs
WHEN OLD.status <> 'running'
BEGIN
  SELECT RAISE(ABORT, 'a finished scaffold run is immutable');
END;

CREATE TRIGGER scaffold_runs_no_delete
BEFORE DELETE ON scaffold_runs
BEGIN
  SELECT RAISE(ABORT, 'scaffold_runs is append-only');
END;
"#;

/// `PRAGMA key`, the SQLCipher presence check, and the first real read that fails closed on a
/// wrong key. Returns [`StoreError::WrongKey`] when the file cannot be decrypted with `key`.
pub(crate) fn unlock(conn: &Connection, key: &Key) -> Result<(), StoreError> {
    // The raw-key form skips the passphrase KDF. SQLCipher requires the key before the first
    // statement that touches the database file.
    let pragma = format!("PRAGMA key = \"{}\";", key.pragma_literal());
    conn.execute_batch(&pragma)?;

    // A linked plain SQLite would ignore PRAGMA key silently. Refuse to run without SQLCipher.
    let cipher: Option<String> = conn
        .query_row("PRAGMA cipher_version", [], |row| row.get(0))
        .optional()?;
    if cipher.unwrap_or_default().is_empty() {
        return Err(StoreError::NotSqlcipher);
    }

    // The first read decrypts page 1; a wrong key (or a plaintext file) fails here.
    match conn.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
        row.get::<_, i64>(0)
    }) {
        Ok(_) => Ok(()),
        Err(err) if err.sqlite_error_code() == Some(ErrorCode::NotADatabase) => {
            Err(StoreError::WrongKey)
        }
        Err(err) => Err(err.into()),
    }
}

/// Set and verify the locked connection pragmas: `foreign_keys=ON`, `synchronous=FULL`, and
/// `journal_mode=WAL` for file-backed databases. In-memory SQLite cannot use WAL; its mode is
/// reported as `memory` and left alone.
pub(crate) fn apply_pragmas(conn: &Connection, file_backed: bool) -> Result<(), StoreError> {
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "synchronous", "FULL")?;

    let journal_mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
    if file_backed && !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(StoreError::Pragma {
            pragma: "journal_mode",
            expected: "wal",
            got: journal_mode,
        });
    }

    let synchronous: i64 = conn.pragma_query_value(None, "synchronous", |row| row.get(0))?;
    if synchronous != 2 {
        return Err(StoreError::Pragma {
            pragma: "synchronous",
            expected: "2 (FULL)",
            got: synchronous.to_string(),
        });
    }
    let foreign_keys: i64 = conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
    if foreign_keys != 1 {
        return Err(StoreError::Pragma {
            pragma: "foreign_keys",
            expected: "1 (ON)",
            got: foreign_keys.to_string(),
        });
    }
    Ok(())
}

/// Set a writer-friendly busy timeout. The queue is the only writer by contract; this only makes
/// an external reader's brief write lock a wait rather than an immediate SQLITE_BUSY error.
pub(crate) fn set_busy_timeout(conn: &Connection) -> Result<(), StoreError> {
    conn.busy_timeout(Duration::from_secs(30))?;
    Ok(())
}

/// Create the schema on a fresh vault, or verify an existing versioned vault. Safe to call on
/// every open (idempotent): an already-initialized vault is only verified, never re-created.
pub(crate) fn setup_schema(conn: &mut Connection) -> Result<(), StoreError> {
    // The v7 index is a hard requirement of this build; refuse before touching the file when the
    // linked SQLite cannot create it (a plain "no such module: fts5" would be far less clear).
    if !fts5_available(conn)? {
        return Err(StoreError::FtsUnavailable);
    }

    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version == SCHEMA_VERSION {
        return verify_schema(conn);
    }
    if (1..SCHEMA_VERSION).contains(&version) {
        // Ordered additive migrations: v1 -> v2 (taste ledger), v3 (semantic lineage), v4
        // (persistent margin cards), v5 (Arrow votes and walks), v6 (Arrow graph facet columns,
        // typed/unique indexes, the scaffold_runs ledger, and `tag` -> `subtag_of`), v7 (the FTS5
        // search index, built from the projection rows already present). The existing tables and
        // rows are never dropped or rewritten. verify_schema still runs before commit, so an
        // incomplete old vault fails closed and rolls back.
        let tx = conn.transaction()?;
        if version == 1 {
            tx.execute_batch(TASTE_DDL)?;
        }
        if version <= 2 {
            tx.execute_batch(LINEAGE_DDL)?;
        }
        if version <= 3 {
            tx.execute_batch(MARGIN_DDL)?;
        }
        if version <= 4 {
            tx.execute_batch(ARROW_STATS_DDL)?;
        }
        if version <= 5 {
            tx.execute_batch(ARROW_V6_MIGRATION_DDL)?;
            check_active_edge_unique(&tx, version)?;
            tx.execute_batch(ARROW_GRAPH_DDL)?;
        }
        if version <= 6 {
            tx.execute_batch(V7_SEARCH_INDEX_DDL)?;
            rebuild_v7_fts_in_tx(&tx)?;
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        verify_schema(&tx)?;
        tx.commit()?;
        return Ok(());
    }
    if version != 0 {
        return Err(StoreError::SchemaVersion {
            found: version,
            expected: SCHEMA_VERSION,
        });
    }

    // user_version == 0 is only safe to adopt when no user objects exist. An existing schema that
    // lost its version marker must fail closed rather than be re-initialized or overwritten.
    let existing: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master \
         WHERE type IN ('table','index','trigger','view') AND name NOT LIKE 'sqlite_%'",
        [],
        |row| row.get(0),
    )?;
    if existing != 0 {
        return Err(StoreError::UnversionedSchema);
    }

    let tx = conn.transaction()?;
    tx.execute_batch(SCHEMA_DDL)?;
    tx.execute_batch(TASTE_DDL)?;
    tx.execute_batch(LINEAGE_DDL)?;
    tx.execute_batch(MARGIN_DDL)?;
    tx.execute_batch(ARROW_STATS_DDL)?;
    tx.execute_batch(ARROW_GRAPH_DDL)?;
    tx.execute_batch(V7_SEARCH_INDEX_DDL)?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;

    verify_schema(conn)
}

/// Refuse the v5 → v6 migration before its unique indexes exist when the converted rows would
/// violate them: two active Arrows on one `(source, target, edge_type, anchor)` slot, or a source
/// with two active `alias_of` targets. Nothing is pruned or merged automatically (standing is a
/// human decision); the transaction rolls back, so the vault stays at `from` with its rows
/// untouched and the human prunes the redundant Arrow before reopening.
fn check_active_edge_unique(tx: &Transaction<'_>, from: i64) -> Result<(), StoreError> {
    let mut stmt = tx.prepare(
        "SELECT source_post_id, target_post_id, edge_type, COUNT(*) \
         FROM post_edges WHERE status <> 'pruned' \
         GROUP BY source_post_id, target_post_id, edge_type, COALESCE(anchor_node_id, '') \
         HAVING COUNT(*) > 1 \
         ORDER BY source_post_id, target_post_id, edge_type",
    )?;
    let duplicates = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if !duplicates.is_empty() {
        let shown = duplicates
            .iter()
            .take(5)
            .map(|(source, target, edge_type, count)| {
                format!("{source} -> {target} {edge_type} x{count}")
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Err(StoreError::MigrationBlocked {
            from,
            to: SCHEMA_VERSION,
            reason: format!(
                "{} arrow group(s) have more than one active row on one \
                 (source, target, edge_type, anchor) slot; prune the redundant arrow(s) first: {shown}",
                duplicates.len()
            ),
        });
    }

    let mut stmt = tx.prepare(
        "SELECT source_post_id, COUNT(*) FROM post_edges \
         WHERE edge_type = 'alias_of' AND status <> 'pruned' \
         GROUP BY source_post_id HAVING COUNT(*) > 1 ORDER BY source_post_id",
    )?;
    let aliases = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if !aliases.is_empty() {
        let shown = aliases
            .iter()
            .take(5)
            .map(|(source, count)| format!("{source} x{count}"))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(StoreError::MigrationBlocked {
            from,
            to: SCHEMA_VERSION,
            reason: format!(
                "{} source post(s) keep more than one active alias_of arrow; \
                 prune the redundant arrow(s) first: {shown}",
                aliases.len()
            ),
        });
    }
    Ok(())
}

/// Verify that `user_version` is the expected value and every required table, index, and trigger
/// exists, and that every column added after v1 is present on its table. Missing objects are a
/// fail-closed [`StoreError::SchemaIncomplete`].
pub(crate) fn verify_schema(conn: &Connection) -> Result<(), StoreError> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version != SCHEMA_VERSION {
        return Err(StoreError::SchemaVersion {
            found: version,
            expected: SCHEMA_VERSION,
        });
    }

    for (kind, names) in [
        ("table", REQUIRED_TABLES),
        ("index", REQUIRED_INDEXES),
        ("trigger", REQUIRED_TRIGGERS),
    ] {
        for name in names {
            let found: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = ?1 AND name = ?2",
                    rusqlite::params![kind, name],
                    |row| row.get(0),
                )
                .optional()?;
            if found.is_none() {
                return Err(StoreError::SchemaIncomplete(format!("{kind} {name}")));
            }
        }
    }
    for (table, column) in REQUIRED_COLUMNS {
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2",
                rusqlite::params![table, column],
                |row| row.get(0),
            )
            .optional()?;
        if found.is_none() {
            return Err(StoreError::SchemaIncomplete(format!(
                "column {table}.{column}"
            )));
        }
    }
    Ok(())
}

/// Values read back from the writer connection's PRAGMAs (for tests and host diagnostics).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PragmaState {
    /// `journal_mode` in lowercase (`wal` for file-backed vaults, `memory` for in-memory ones).
    pub journal_mode: String,
    /// SQLite synchronous level: 0 OFF, 1 NORMAL, 2 FULL, 3 EXTRA.
    pub synchronous: i64,
    /// Whether foreign-key enforcement is on for this connection.
    pub foreign_keys: bool,
    /// `PRAGMA user_version`.
    pub user_version: i64,
}
