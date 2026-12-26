//! The v8 schema (`docs/STAGE1_PROPOSAL.md` §2): DDL, verification, the sqlite-vec loader, and
//! the one-way v7 → v8 migration driver.
//!
//! [`V8_DDL`] is the proposal's §2.1 DDL verbatim. [`INTERNAL_DDL`] adds the objects this crate
//! needs but the proposal leaves implicit: the one-row `vault_identity` table (recovery phrase,
//! seed, root pubkey; lives only inside the SQLCipher file), `actor_derivations` (the stable
//! per-operator derivation index), `vault_meta`, and the `node_effective_visibility` view that is
//! the base of every export/read gate.
//!
//! **Migration.** `PRAGMA foreign_keys` cannot change inside a transaction, so the driver owns
//! the raw connection: it turns enforcement off, runs one `BEGIN IMMEDIATE` transaction that
//! renames the v7 graph to `v7_*`, builds v8, copies, runs `PRAGMA foreign_key_check`, verifies
//! and commits, then turns enforcement back on. Any failure rolls back at v7.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Once;
use std::time::Duration;

use rusqlite::{
    params, Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::store::{PragmaState, StoreError};

use super::model::{canonical_heads, ArrowRole, ArrowStatus, Visibility};

/// The schema version written to `PRAGMA user_version` by this module.
pub const SCHEMA_VERSION_V8: i64 = 8;

/// The v7 schema version this module migrates from.
pub const SCHEMA_VERSION_V7: i64 = 7;

/// The proposal's §2.1 DDL, verbatim except for the Stage 1 parity additions marked
/// `parity`: `actors.cohort_tags` / `actors.meta_json`, the `ephemeral_ghost` key origin, and the
/// nullable `live_projections.automerge_doc` / `live_projections.visibility`. Older v8 files
/// gain the same shape on open through [`ensure_signature_columns`].
pub const V8_DDL: &str = r#"
CREATE TABLE actors (
  pubkey        TEXT PRIMARY KEY CHECK (length(pubkey) = 64 AND pubkey NOT GLOB '*[^0-9a-f]*'),
  author_role   TEXT NOT NULL CHECK (author_role IN ('human','human_accepted_ai','bot','proxy_sim')),
  key_origin    TEXT NOT NULL CHECK (key_origin IN
                  ('root_secp256k1','derived_child','legacy_hash','ephemeral_ghost')),  -- parity
  operator_key  TEXT REFERENCES actors(pubkey) ON DELETE RESTRICT,
  display_name  TEXT,
  cohort_tags   TEXT NOT NULL DEFAULT '[]'                                    -- parity
                  CHECK (json_valid(cohort_tags) AND json_type(cohort_tags) = 'array'),
  meta_json     TEXT NOT NULL DEFAULT '{}'                                    -- parity
                  CHECK (json_valid(meta_json) AND json_type(meta_json) = 'object'),
  created_at    INTEGER NOT NULL CHECK (created_at >= 0),
  CHECK (key_origin <> 'root_secp256k1' OR (author_role = 'human' AND operator_key IS NULL)),
  CHECK (key_origin <> 'derived_child' OR operator_key IS NOT NULL)
) STRICT;
CREATE INDEX idx_actors_operator ON actors(operator_key, author_role);

CREATE TABLE live_projections (
  doc_id     TEXT NOT NULL CHECK (length(doc_id) > 0),
  block_id   TEXT NOT NULL CHECK (length(block_id) > 0),
  ordinal    INTEGER NOT NULL DEFAULT 0,                                      -- parity
  kind       TEXT NOT NULL CHECK (kind IN ('paragraph','heading','code')),
  content    TEXT NOT NULL,
  head_hash  TEXT NOT NULL,
  updated_at INTEGER NOT NULL CHECK (updated_at >= 0),
  automerge_doc BLOB,                                                         -- parity
  visibility TEXT CHECK (visibility IN ('public','staged','obfuscated','vault_only')), -- parity
  PRIMARY KEY (doc_id, block_id)
) STRICT;

CREATE TABLE nodes (
  id            TEXT PRIMARY KEY CHECK (length(id) > 0),
  kind          TEXT NOT NULL CHECK (kind IN
                  ('turn_user','turn_assistant','block','span','tool_run',
                   'snapshot','trace_gloss','meme','motif')),
  author_pubkey TEXT NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  author_role   TEXT NOT NULL CHECK (author_role IN ('human','human_accepted_ai','bot','proxy_sim')),
  parent_id     TEXT REFERENCES nodes(id) ON DELETE RESTRICT,
  span_start    INTEGER,
  span_end      INTEGER,
  content       TEXT NOT NULL,
  visibility    TEXT NOT NULL DEFAULT 'staged'
                  CHECK (visibility IN ('public','staged','obfuscated','vault_only')),
  publish_after INTEGER,
  meta_json     TEXT NOT NULL DEFAULT '{}'
                  CHECK (json_valid(meta_json) AND json_type(meta_json) = 'object'),
  local_meta_json TEXT NOT NULL DEFAULT '{}'                                  -- parity
                  CHECK (json_valid(local_meta_json) AND json_type(local_meta_json) = 'object'),
  created_at    INTEGER NOT NULL CHECK (created_at >= 0),
  author_sig    BLOB CHECK (author_sig IS NULL OR length(author_sig) = 64),
  CHECK ((span_start IS NULL) = (span_end IS NULL)),
  CHECK (span_start IS NULL OR (span_start >= 0 AND span_end > span_start)),
  CHECK (publish_after IS NULL OR publish_after >= created_at)
) STRICT;
CREATE INDEX idx_nodes_parent ON nodes(parent_id, created_at);
CREATE INDEX idx_nodes_vis ON nodes(visibility, publish_after);
CREATE INDEX idx_nodes_kind ON nodes(kind, created_at);

CREATE TABLE arrows (
  id            TEXT PRIMARY KEY CHECK (length(id) > 0),
  source_id     TEXT NOT NULL CHECK (length(source_id) > 0),
  target_id     TEXT NOT NULL CHECK (length(target_id) > 0),
  role          TEXT NOT NULL CHECK (role IN
                  ('causal','structural','compilation','associative','preference')),
  type          TEXT NOT NULL CHECK (length(trim(type)) BETWEEN 1 AND 128),
  votes         INTEGER NOT NULL DEFAULT 0,
  weight        REAL NOT NULL DEFAULT 1.0,
  canon_hits    INTEGER NOT NULL DEFAULT 0 CHECK (canon_hits >= 0),
  ghost_hits    INTEGER NOT NULL DEFAULT 0 CHECK (ghost_hits >= 0),
  author_pubkey TEXT NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  status        TEXT NOT NULL DEFAULT 'canon'
                  CHECK (status IN ('proposed','canon','pruned')),
  valid_from    INTEGER NOT NULL,
  valid_until   INTEGER,
  meta_json     TEXT NOT NULL DEFAULT '{}'
                  CHECK (json_valid(meta_json) AND json_type(meta_json) = 'object'),
  created_at    INTEGER NOT NULL CHECK (created_at >= 0),
  author_sig    BLOB CHECK (author_sig IS NULL OR length(author_sig) = 64),
  CHECK (valid_until IS NULL OR valid_until > valid_from),
  CHECK (
    (role = 'causal'      AND type IN ('replies_to','forks_from','merges')) OR
    (role = 'structural'  AND type IN ('contains','span_of','member_of')) OR
    (role = 'compilation' AND type IN ('compiles_from','interprets','distills')) OR
    (role = 'preference'  AND type IN ('prefers','rejects')) OR
    (role = 'associative' AND type IN ('tagged_with','aliases','supports','contradicts',
                                        'synthesizes','abstracts','supersedes')) OR
    (role = 'associative' AND type LIKE '%:%' AND type NOT LIKE '% %'
                          AND substr(type, 1, 1) <> ':' AND substr(type, -1) <> ':')
  )
) STRICT;
CREATE INDEX idx_arrows_source ON arrows(source_id, role, valid_until, weight DESC);
CREATE INDEX idx_arrows_target ON arrows(target_id, role, valid_until, weight DESC);
CREATE INDEX idx_arrows_type ON arrows(type, valid_until, weight DESC);

CREATE TABLE arrow_witnesses (
  content_node_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE RESTRICT,
  arrow_id        TEXT NOT NULL REFERENCES arrows(id) ON DELETE CASCADE,
  survived        INTEGER NOT NULL DEFAULT 1 CHECK (survived IN (0,1)),
  session_day     TEXT NOT NULL,
  created_at      INTEGER NOT NULL CHECK (created_at >= 0),
  PRIMARY KEY (content_node_id, arrow_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_witness_arrow ON arrow_witnesses(arrow_id, session_day);

CREATE TABLE post_tool_events (
  id           TEXT PRIMARY KEY CHECK (length(id) > 0),
  node_id      TEXT NOT NULL REFERENCES nodes(id) ON DELETE RESTRICT,
  run_id       TEXT NOT NULL CHECK (length(run_id) > 0),
  seq          INTEGER NOT NULL CHECK (seq >= 0),
  event_type   TEXT NOT NULL CHECK (event_type IN
                 ('tool_call','tool_result','subagent_start','subagent_complete')),
  payload_json TEXT NOT NULL CHECK (json_valid(payload_json) AND json_type(payload_json) = 'object'),
  created_at   INTEGER NOT NULL CHECK (created_at >= 0),
  UNIQUE (run_id, seq)
) STRICT;
CREATE INDEX idx_tool_events_node ON post_tool_events(node_id, created_at);

CREATE TABLE dpo_pairs (
  id              TEXT PRIMARY KEY CHECK (length(id) > 0),
  meme_or_node_id TEXT NOT NULL CHECK (length(meme_or_node_id) > 0),
  prompt_context  TEXT NOT NULL,
  preferred_text  TEXT NOT NULL,
  rejected_text   TEXT NOT NULL,
  signal_source   TEXT NOT NULL CHECK (signal_source IN
                    ('burst_rewrite','ai_rejection','human_edit_of_ai','branch_prune')),
  weight          REAL NOT NULL DEFAULT 1.0,
  created_at      INTEGER NOT NULL CHECK (created_at >= 0),
  CHECK (preferred_text <> rejected_text)
) STRICT;
CREATE INDEX idx_dpo_subject ON dpo_pairs(meme_or_node_id, created_at);

CREATE VIRTUAL TABLE nodes_fts USING fts5(
  id UNINDEXED,
  content,
  tokenize = 'porter unicode61'
);

CREATE VIRTUAL TABLE nodes_vec USING vec0(
  node_id TEXT PRIMARY KEY,
  embedding float[384]
);

CREATE TRIGGER nodes_content_immutable
BEFORE UPDATE OF id, kind, author_pubkey, author_role, parent_id,
  span_start, span_end, content, created_at, author_sig ON nodes
BEGIN SELECT RAISE(ABORT, 'node content and provenance are immutable'); END;

CREATE TRIGGER nodes_no_delete BEFORE DELETE ON nodes
BEGIN SELECT RAISE(ABORT, 'nodes are immutable and never deleted'); END;
"#;

/// Crate-internal objects the proposal leaves implicit. All regular tables are `STRICT`.
///
/// - `vault_identity`: exactly one row (`id = 1`). The 24-word phrase and the 64-byte BIP-39 seed
///   exist only here, inside the SQLCipher file. Nothing logs them; the only way out is
///   `Vault::export_recovery_phrase`.
/// - `actor_derivations`: the smallest-unused-index ledger behind deterministic child keys.
/// - `vault_meta`: small key/value facts (the migration report, the schema tag).
/// - `node_effective_visibility`: the recursive privacy-inheritance gate base. `vault_only` (rank
///   4) propagates fail-closed across `parent_id` and all `causal`/`structural` arrows in both
///   directions regardless of arrow status/validity, so pruning or superseding can never make a
///   `vault_only` descendant readable. `staged` (rank 2) and `obfuscated` (rank 3) propagate across
///   `parent_id` and `status = 'canon'` `causal`/`structural` arrows only, so a bot-proposed
///   `staged` node or pruned arrow can never suppress a `public` document. Rank:
///   `vault_only > obfuscated > staged > public`.
pub const INTERNAL_DDL: &str = r#"
CREATE TABLE vault_identity (
  id          INTEGER PRIMARY KEY CHECK (id = 1),
  mnemonic    TEXT NOT NULL CHECK (length(trim(mnemonic)) > 0),
  seed        BLOB NOT NULL CHECK (length(seed) = 64),
  root_pubkey TEXT NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  created_at  INTEGER NOT NULL CHECK (created_at >= 0)
) STRICT;

CREATE TABLE actor_derivations (
  operator_key  TEXT NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  author_role   TEXT NOT NULL CHECK (author_role IN ('human_accepted_ai','bot','proxy_sim')),
  label         TEXT NOT NULL CHECK (length(trim(label)) > 0),
  deriv_index   INTEGER NOT NULL CHECK (deriv_index >= 0),
  child_pubkey  TEXT NOT NULL UNIQUE REFERENCES actors(pubkey) ON DELETE RESTRICT,
  created_at    INTEGER NOT NULL CHECK (created_at >= 0),
  PRIMARY KEY (operator_key, author_role, label, deriv_index)
) STRICT, WITHOUT ROWID;

CREATE TABLE vault_meta (
  key   TEXT PRIMARY KEY CHECK (length(key) > 0),
  value TEXT NOT NULL CHECK (json_valid(value))
) STRICT;

CREATE TABLE v8_embedding_meta (
  node_id      TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE RESTRICT,
  model        TEXT NOT NULL CHECK (length(trim(model)) > 0),
  content_hash TEXT NOT NULL CHECK (length(content_hash) = 64),
  updated_at   INTEGER NOT NULL CHECK (updated_at >= 0)
) STRICT;

CREATE VIRTUAL TABLE nodes_semantic_vec USING vec0(
  node_id TEXT PRIMARY KEY,
  embedding float[384]
);

CREATE TABLE delegations (
  id              TEXT PRIMARY KEY CHECK (length(id) > 0),
  operator_pubkey TEXT NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  child_pubkey    TEXT NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  author_role     TEXT NOT NULL CHECK (author_role IN ('human_accepted_ai','bot','proxy_sim')),
  label           TEXT NOT NULL CHECK (length(trim(label)) > 0),
  created_at      INTEGER NOT NULL CHECK (created_at >= 0),
  expires_at      INTEGER,
  author_sig      BLOB NOT NULL CHECK (length(author_sig) = 64)
) STRICT;
CREATE INDEX idx_delegations_child ON delegations(child_pubkey, created_at);

CREATE TABLE attestations (
  id            TEXT PRIMARY KEY CHECK (length(id) > 0),
  target_id     TEXT NOT NULL CHECK (length(target_id) > 0),
  author_pubkey TEXT NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  standing      TEXT NOT NULL CHECK (standing IN ('canon','pruned','revoked')),
  valid_until   INTEGER,
  created_at    INTEGER NOT NULL CHECK (created_at >= 0),
  author_sig    BLOB NOT NULL CHECK (length(author_sig) = 64)
) STRICT;
CREATE INDEX idx_attestations_target ON attestations(target_id, created_at);

CREATE TABLE v8_trace_batches (
  id                INTEGER PRIMARY KEY,
  doc_id            TEXT NOT NULL REFERENCES nodes(id) ON DELETE RESTRICT,
  session_id        TEXT NOT NULL CHECK (length(session_id) > 0),
  batch_seq         INTEGER NOT NULL CHECK (batch_seq >= 0),
  event_count       INTEGER NOT NULL CHECK (event_count >= 0),
  paste_bytes       INTEGER NOT NULL DEFAULT 0 CHECK (paste_bytes >= 0),
  typed_bytes       INTEGER NOT NULL DEFAULT 0 CHECK (typed_bytes >= 0),
  min_hw_ts_us      INTEGER,
  max_hw_ts_us      INTEGER,
  batch_hash        TEXT NOT NULL CHECK (length(batch_hash) = 64),
  events_json       TEXT NOT NULL CHECK (json_valid(events_json) AND json_type(events_json) = 'array'),
  created_at        INTEGER NOT NULL CHECK (created_at >= 0),
  UNIQUE (session_id, doc_id, batch_seq)
) STRICT;
CREATE INDEX idx_v8_trace_doc ON v8_trace_batches(doc_id, id);

CREATE TABLE v8_bursts (
  burst_id       INTEGER PRIMARY KEY,
  doc_id         TEXT NOT NULL REFERENCES nodes(id) ON DELETE RESTRICT,
  block_id       TEXT NOT NULL DEFAULT '',
  tx_first       INTEGER NOT NULL DEFAULT 0,
  tx_last        INTEGER NOT NULL DEFAULT 0,
  t_start_hw_us  INTEGER NOT NULL CHECK (t_start_hw_us >= 0),
  t_end_hw_us    INTEGER NOT NULL CHECK (t_end_hw_us >= t_start_hw_us),
  close_reason   TEXT NOT NULL,
  high_friction  INTEGER NOT NULL DEFAULT 0 CHECK (high_friction IN (0,1)),
  is_revision    INTEGER NOT NULL DEFAULT 0 CHECK (is_revision IN (0,1)),
  paste_bytes    INTEGER NOT NULL DEFAULT 0 CHECK (paste_bytes >= 0),
  snapshot_json  TEXT NOT NULL CHECK (json_valid(snapshot_json) AND json_type(snapshot_json) = 'object'),
  created_at     INTEGER NOT NULL CHECK (created_at >= 0)
) STRICT;
CREATE INDEX idx_v8_bursts_doc ON v8_bursts(doc_id, created_at DESC, burst_id DESC);

CREATE TABLE v8_node_effective_visibility (
  node_id              TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE RESTRICT,
  effective_visibility TEXT NOT NULL
                         CHECK (effective_visibility IN ('public','staged','obfuscated','vault_only'))
) STRICT;
CREATE INDEX idx_v8_node_eff_vis_vis ON v8_node_effective_visibility(effective_visibility);

CREATE VIEW node_effective_visibility AS
SELECT node_id, effective_visibility FROM v8_node_effective_visibility;

CREATE TABLE v8_memome_flags (
  id           TEXT PRIMARY KEY CHECK (length(id) > 0),
  target_id    TEXT NOT NULL CHECK (length(target_id) > 0),
  species      TEXT NOT NULL DEFAULT '*' CHECK (length(trim(species)) > 0),
  mark_kind    TEXT NOT NULL DEFAULT 'affinity'
                 CHECK (mark_kind IN ('accessibility','affinity','insulator','poised','refractory')),
  polarity     TEXT NOT NULL CHECK (polarity IN ('promote','inhibit')),
  strength     REAL NOT NULL DEFAULT 1.0 CHECK (strength > 0.0 AND strength <= 10.0),
  source       TEXT NOT NULL DEFAULT 'human' CHECK (source IN ('human','crawler','system')),
  reason       TEXT NOT NULL DEFAULT '',
  half_life_ms INTEGER CHECK (half_life_ms IS NULL OR half_life_ms > 0),
  expires_at   INTEGER,
  created_at   INTEGER NOT NULL CHECK (created_at >= 0),
  updated_at   INTEGER NOT NULL CHECK (updated_at >= created_at),
  UNIQUE (target_id, species, source, mark_kind)
) STRICT;
CREATE INDEX idx_v8_memome_flags_target ON v8_memome_flags(target_id, mark_kind, species);
CREATE INDEX idx_v8_memome_flags_species ON v8_memome_flags(species, mark_kind, polarity, expires_at);

CREATE TABLE v8_inbox_markers (
  arrow_id         TEXT PRIMARY KEY REFERENCES arrows(id) ON DELETE CASCADE,
  finding_node_id  TEXT NOT NULL REFERENCES nodes(id) ON DELETE RESTRICT,
  anchor_id        TEXT NOT NULL CHECK (length(anchor_id) > 0),
  species          TEXT NOT NULL CHECK (length(trim(species)) > 0),
  finding_kind     TEXT NOT NULL
                     CHECK (length(trim(finding_kind)) BETWEEN 1 AND 64
                            AND finding_kind NOT LIKE '% %'),
  inbox_state      TEXT NOT NULL DEFAULT 'unread'
                     CHECK (inbox_state IN ('unread','surfaced','acknowledged','promoted','dismissed')),
  salience         REAL NOT NULL DEFAULT 0.5 CHECK (salience >= 0.0 AND salience <= 1.0),
  evidence_hash    TEXT NOT NULL DEFAULT '',
  surface_count    INTEGER NOT NULL DEFAULT 0 CHECK (surface_count >= 0),
  last_surfaced_at INTEGER,
  created_at       INTEGER NOT NULL CHECK (created_at >= 0),
  updated_at       INTEGER NOT NULL CHECK (updated_at >= created_at)
) STRICT;
CREATE INDEX idx_v8_inbox_anchor ON v8_inbox_markers(anchor_id, inbox_state, salience DESC);
CREATE INDEX idx_v8_inbox_state ON v8_inbox_markers(inbox_state, salience DESC, updated_at DESC);
CREATE INDEX idx_v8_inbox_finding ON v8_inbox_markers(finding_node_id);
"#;

/// The complete v8 DDL in creation order: the proposal's §2.1 objects, then the internal ones.
pub const V8_DDL_BATCHES: [&str; 2] = [V8_DDL, INTERNAL_DDL];

fn create_v8_objects(tx: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
    for batch in V8_DDL_BATCHES {
        tx.execute_batch(batch)?;
    }
    Ok(())
}
/// Tables `verify_schema` requires (v8 graph, ledgers, and internal).
pub const REQUIRED_TABLES_V8: &[&str] = &[
    "actors",
    "live_projections",
    "nodes",
    "arrows",
    "arrow_witnesses",
    "post_tool_events",
    "dpo_pairs",
    "nodes_fts",
    "nodes_vec",
    "vault_identity",
    "actor_derivations",
    "vault_meta",
    "delegations",
    "attestations",
    "v8_trace_batches",
    "v8_bursts",
    "v8_embedding_meta",
    "nodes_semantic_vec",
    "v8_node_effective_visibility",
    "v8_memome_flags",
    "v8_inbox_markers",
];

/// Indexes `verify_schema` requires.
pub const REQUIRED_INDEXES_V8: &[&str] = &[
    "idx_actors_operator",
    "idx_nodes_parent",
    "idx_nodes_vis",
    "idx_nodes_kind",
    "idx_arrows_source",
    "idx_arrows_target",
    "idx_arrows_type",
    "idx_witness_arrow",
    "idx_tool_events_node",
    "idx_dpo_subject",
    "idx_delegations_child",
    "idx_attestations_target",
    "idx_v8_trace_doc",
    "idx_v8_bursts_doc",
    "idx_v8_node_eff_vis_vis",
    "idx_v8_memome_flags_target",
    "idx_v8_memome_flags_species",
    "idx_v8_inbox_anchor",
    "idx_v8_inbox_state",
    "idx_v8_inbox_finding",
];

/// Triggers `verify_schema` requires: nodes remain strictly immutable while arrows are mutable.
pub const REQUIRED_TRIGGERS_V8: &[&str] = &["nodes_content_immutable", "nodes_no_delete"];

/// Views `verify_schema` requires.
pub const REQUIRED_VIEWS_V8: &[&str] = &["node_effective_visibility"];

/// `(table, column)` pairs that must exist, so a re-stamped older file fails closed.
pub const REQUIRED_COLUMNS_V8: &[(&str, &str)] = &[
    ("actors", "key_origin"),
    ("actors", "operator_key"),
    ("actors", "cohort_tags"),
    ("actors", "meta_json"),
    ("live_projections", "ordinal"),
    ("live_projections", "automerge_doc"),
    ("live_projections", "visibility"),
    ("nodes", "author_role"),
    ("nodes", "publish_after"),
    ("nodes", "meta_json"),
    ("nodes", "local_meta_json"),
    ("nodes", "author_sig"),
    ("arrows", "role"),
    ("arrows", "type"),
    ("arrows", "canon_hits"),
    ("arrows", "ghost_hits"),
    ("arrows", "author_sig"),
    ("arrow_witnesses", "survived"),
    ("vault_identity", "mnemonic"),
    ("actor_derivations", "deriv_index"),
];

/// `(table, fragment)` pairs that must appear in the stored `CREATE TABLE` text, so a CHECK
/// vocabulary that predates an upgrade fails closed at open instead of at the first write.
pub const REQUIRED_SQL_FRAGMENTS_V8: &[(&str, &str)] = &[("actors", "'ephemeral_ghost'")];

/// v7 tables that become `v7_*` archives, with the archive name first.
pub const V7_ARCHIVE_TABLES: &[(&str, &str)] = &[
    ("v7_actors", "actors"),
    ("v7_posts", "posts"),
    ("v7_post_nodes", "post_nodes"),
    ("v7_post_edges", "post_edges"),
    ("v7_edge_votes", "edge_votes"),
    ("v7_edge_walks", "edge_walks"),
];

/// The predicate every export/read gate applies on top of
/// `node_effective_visibility`. `vault_only` (own or inherited) never passes.
pub const EXPORTABLE_PREDICATE: &str = "effective_visibility <> 'vault_only'";

// ---- connection helpers (the v7 store's, reproduced; its modules are private) ---------------

/// Set a writer-friendly busy timeout.
pub(crate) fn set_busy_timeout(conn: &Connection) -> Result<(), StoreError> {
    conn.busy_timeout(Duration::from_secs(5))?;
    Ok(())
}

/// `PRAGMA key`, the SQLCipher presence check, and the first real read that fails closed on a
/// wrong key ([`StoreError::WrongKey`]).
pub(crate) fn unlock(conn: &Connection, key: &crate::store::Key) -> Result<(), StoreError> {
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
        Ok(_) => {
            // Raise SQLCipher page cache from 2 MiB default to 32 MiB so multi-essay vaults
            // keep hot B-tree pages decrypted in RAM instead of re-verifying HMAC-SHA512 per query.
            conn.pragma_update(None, "cache_size", -32_768i64)?;
            Ok(())
        }
        Err(err) if err.sqlite_error_code() == Some(ErrorCode::NotADatabase) => {
            Err(StoreError::WrongKey)
        }
        Err(err) => Err(err.into()),
    }
}

/// Set and verify the locked pragmas: `foreign_keys=ON`, `synchronous=FULL`, `journal_mode=WAL`
/// for file-backed databases (in-memory SQLite cannot use WAL).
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

/// Read the connection's locked pragma state (also proves WAL / FULL / foreign_keys).
pub(crate) fn read_pragma_state(conn: &Connection) -> Result<PragmaState, StoreError> {
    let journal_mode: String = conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    let synchronous: i64 = conn.pragma_query_value(None, "synchronous", |row| row.get(0))?;
    let foreign_keys: i64 = conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
    let user_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    Ok(PragmaState {
        journal_mode,
        synchronous,
        foreign_keys: foreign_keys != 0,
        user_version,
    })
}

/// Whether the linked SQLite reports `ENABLE_FTS5` in its compile options.
pub(crate) fn fts5_available(conn: &Connection) -> Result<bool, StoreError> {
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM pragma_compile_options WHERE compile_options LIKE 'ENABLE_FTS5%'",
        [],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

// ---- sqlite-vec --------------------------------------------------------------------------

static SQLITE_VEC_REGISTERED: Once = Once::new();

/// Register sqlite-vec's `vec0` module with every connection this process opens, once.
///
/// Uses the `sqlite-vec` crate's `sqlite3_vec_init` through `sqlite3_auto_extension`, exactly as
/// that crate's own test does, so the extension is statically linked and loaded before any `vec0`
/// use. **Must run before the connection is opened**: `sqlite3_auto_extension` only reaches
/// connections opened afterwards. No download happens at open time.
pub fn register_sqlite_vec() {
    SQLITE_VEC_REGISTERED.call_once(|| {
        type EntryPoint = unsafe extern "C" fn(
            *mut rusqlite::ffi::sqlite3,
            *mut *mut std::os::raw::c_char,
            *const rusqlite::ffi::sqlite3_api_routines,
        ) -> std::os::raw::c_int;
        // SAFETY: `sqlite3_vec_init` is the extension's standard entry point with that exact
        // signature; the crate declares it opacity as `fn()` only because it ships no headers.
        let entry: EntryPoint =
            unsafe { std::mem::transmute(sqlite_vec::sqlite3_vec_init as *const ()) };
        // SAFETY: called once, before any connection is opened by this module.
        let rc = unsafe { rusqlite::ffi::sqlite3_auto_extension(Some(entry)) };
        if rc != rusqlite::ffi::SQLITE_OK {
            panic!("sqlite3_auto_extension(sqlite3_vec_init) failed with rc {rc}");
        }
    });
}

/// Register (once) and probe `vec_version()` on `conn`, so a build that lost the extension
/// fails at open instead of at the first KNN query.
pub fn ensure_sqlite_vec(conn: &Connection) -> Result<String, StoreError> {
    register_sqlite_vec();
    conn.query_row("SELECT vec_version()", [], |row| row.get(0))
        .map_err(|error| StoreError::Internal(format!("sqlite-vec vec0 is unavailable: {error}")))
}

// ---- verification ------------------------------------------------------------------------

fn object_kind(conn: &Connection, name: &str) -> Result<Option<String>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT type FROM sqlite_master WHERE name = ?1",
            [name],
            |row| row.get(0),
        )
        .optional()?)
}

fn require_objects(conn: &Connection, kind: &str, names: &[&str]) -> Result<(), StoreError> {
    for name in names {
        match object_kind(conn, name)? {
            Some(found) if found == kind => {}
            _ => {
                return Err(StoreError::SchemaIncomplete(format!(
                    "{kind} {name} is missing"
                )))
            }
        }
    }
    Ok(())
}

/// Verify that `user_version` is 8 and every required table, index, trigger, view, and column of
/// the locked v8 schema exists, and that `vec_version()` answers. Fails closed otherwise.
pub fn verify_schema(conn: &Connection) -> Result<(), StoreError> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version != SCHEMA_VERSION_V8 {
        return Err(StoreError::SchemaVersion {
            found: version,
            expected: SCHEMA_VERSION_V8,
        });
    }
    require_objects(conn, "table", REQUIRED_TABLES_V8)?;
    require_objects(conn, "index", REQUIRED_INDEXES_V8)?;
    require_objects(conn, "trigger", REQUIRED_TRIGGERS_V8)?;
    require_objects(conn, "view", REQUIRED_VIEWS_V8)?;
    for (table, fragment) in REQUIRED_SQL_FRAGMENTS_V8 {
        let sql: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .optional()?;
        if !sql.unwrap_or_default().contains(fragment) {
            return Err(StoreError::SchemaIncomplete(format!(
                "table {table} does not accept {fragment}"
            )));
        }
    }
    for (table, column) in REQUIRED_COLUMNS_V8 {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let mut rows = stmt.query([])?;
        let mut found = false;
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            if name == *column {
                found = true;
                break;
            }
        }
        if !found {
            return Err(StoreError::SchemaIncomplete(format!(
                "column {table}.{column} is missing"
            )));
        }
    }
    ensure_sqlite_vec(conn)?;
    Ok(())
}

/// Count the rows of every `v7_*` archive table that exists (missing tables are omitted).
pub fn archive_counts(conn: &Connection) -> Result<BTreeMap<String, i64>, StoreError> {
    let mut counts = BTreeMap::new();
    for (archive, _) in V7_ARCHIVE_TABLES {
        if object_kind(conn, archive)?.as_deref() == Some("table") {
            let n: i64 =
                conn.query_row(&format!("SELECT count(*) FROM {archive}"), [], |r| r.get(0))?;
            counts.insert((*archive).to_owned(), n);
        }
    }
    Ok(counts)
}

/// Create the v8 schema on a fresh (empty, `user_version = 0`) database.
pub fn create_v8(conn: &mut Connection) -> Result<(), StoreError> {
    ensure_sqlite_vec(conn)?;
    let tx = conn.transaction()?;
    create_v8_objects(&tx)?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION_V8)?;
    verify_schema(&tx)?;
    tx.commit()?;
    Ok(())
}

/// Add the signed-record columns to an already-v8 file created before signatures were wired in.
/// Nullable columns mean migrated v7 rows stay valid; only new writes are required to sign.
///
/// This is the one open-time upgrade hook (`configure` calls it before `verify_schema`), so it
/// also applies the later additive changes: the parity columns and the `ephemeral_ghost` key
/// origin. Both are idempotent; a current file is left untouched.
pub fn ensure_signature_columns(conn: &Connection) -> Result<(), StoreError> {
    for table in ["nodes", "arrows"] {
        let exists: i64 = conn.query_row(
            "SELECT count(*) FROM pragma_table_info(?1) WHERE name = 'author_sig'",
            [table],
            |row| row.get(0),
        )?;
        if exists == 0 {
            conn.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN author_sig BLOB \
                 CHECK (author_sig IS NULL OR length(author_sig) = 64)"
            ))?;
        }
    }
    ensure_parity_columns(conn)?;
    Ok(())
}

#[inline]
pub(crate) fn visibility_rank(vis: &str) -> u8 {
    match vis {
        "vault_only" => 4,
        "obfuscated" => 3,
        "staged" => 2,
        _ => 1,
    }
}

#[inline]
pub(crate) fn rank_to_visibility(rank: u8) -> &'static str {
    match rank {
        4 => "vault_only",
        3 => "obfuscated",
        2 => "staged",
        _ => "public",
    }
}

/// Recompute the entire materialized `v8_node_effective_visibility` table in strictly O(V + E)
/// time inside `conn` (exact 100% equivalence with the hardened recursive privacy-inheritance rules:
/// `vault_only` propagates via `parent_id` downward and bidirectional `causal`/`structural` arrows
/// of ANY status including `pruned`; `obfuscated`/`staged` propagate via `parent_id` downward and
/// bidirectional `status = 'canon'` `causal`/`structural` arrows only).
///
/// When called in autocommit mode, acquires `BEGIN IMMEDIATE` BEFORE reading `nodes`/`arrows` so
/// reads and writes execute in one atomic snapshot (rolling back cleanly on any read or write error).
pub(crate) fn recompute_all_effective_visibility_in_conn(
    conn: &Connection,
) -> Result<(), StoreError> {
    let manage_tx = conn.is_autocommit();
    if manage_tx {
        conn.execute_batch("BEGIN IMMEDIATE;")?;
    }
    let work = recompute_all_effective_visibility_body(conn);
    if manage_tx {
        match work {
            Ok(()) => {
                conn.execute_batch("COMMIT;")?;
                Ok(())
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(err)
            }
        }
    } else {
        work
    }
}

fn recompute_all_effective_visibility_body(conn: &Connection) -> Result<(), StoreError> {
    let mut node_ids: Vec<String> = Vec::new();
    let mut id_to_idx: HashMap<String, usize> = HashMap::new();
    let mut ranks: Vec<u8> = Vec::new();
    let mut raw_parents: Vec<(usize, String)> = Vec::new();

    {
        let mut stmt = conn.prepare("SELECT id, parent_id, visibility FROM nodes")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (id, parent_id, vis) = row?;
            let idx = node_ids.len();
            id_to_idx.insert(id.clone(), idx);
            node_ids.push(id);
            ranks.push(visibility_rank(&vis));
            if let Some(pid) = parent_id {
                raw_parents.push((idx, pid));
            }
        }
    }

    let num_nodes = node_ids.len();
    let mut adj_canon: Vec<Vec<usize>> = vec![Vec::new(); num_nodes];
    let mut adj_non_canon: Vec<Vec<usize>> = vec![Vec::new(); num_nodes];

    for (child_idx, parent_id) in raw_parents {
        if let Some(&parent_idx) = id_to_idx.get(&parent_id) {
            // `parent_id -> child_id` is directed downward with `is_canon = 1`.
            adj_canon[parent_idx].push(child_idx);
        }
    }

    {
        let mut stmt = conn.prepare(
            "SELECT source_id, target_id, status FROM arrows WHERE role IN ('causal','structural')",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (src, dst, status) = row?;
            let src_idx = *id_to_idx.entry(src).or_insert_with(|| {
                let i = ranks.len();
                ranks.push(1);
                adj_canon.push(Vec::new());
                adj_non_canon.push(Vec::new());
                i
            });
            let dst_idx = *id_to_idx.entry(dst).or_insert_with(|| {
                let i = ranks.len();
                ranks.push(1);
                adj_canon.push(Vec::new());
                adj_non_canon.push(Vec::new());
                i
            });
            if status == "canon" {
                adj_canon[src_idx].push(dst_idx);
                adj_canon[dst_idx].push(src_idx);
            } else {
                adj_non_canon[src_idx].push(dst_idx);
                adj_non_canon[dst_idx].push(src_idx);
            }
        }
    }

    // Three strictly O(V + E) descending-rank BFS passes (`4`, `3`, `2`).
    let mut queue: VecDeque<usize> = VecDeque::new();
    for target_rank in [4u8, 3u8, 2u8] {
        queue.clear();
        for (idx, &r) in ranks.iter().enumerate() {
            if r == target_rank {
                queue.push_back(idx);
            }
        }
        while let Some(u) = queue.pop_front() {
            for &v in &adj_canon[u] {
                if ranks[v] < target_rank {
                    ranks[v] = target_rank;
                    queue.push_back(v);
                }
            }
            if target_rank == 4 {
                for &v in &adj_non_canon[u] {
                    if ranks[v] < 4 {
                        ranks[v] = 4;
                        queue.push_back(v);
                    }
                }
            }
        }
    }

    conn.execute("DELETE FROM v8_node_effective_visibility", [])?;
    let mut ins = conn.prepare(
        "INSERT INTO v8_node_effective_visibility(node_id, effective_visibility) VALUES (?1, ?2)",
    )?;
    let mut any_vault_only = false;
    for idx in 0..num_nodes {
        if ranks[idx] == 4 {
            any_vault_only = true;
        }
        ins.execute(params![node_ids[idx], rank_to_visibility(ranks[idx])])?;
    }
    drop(ins);
    if any_vault_only {
        let _ = purge_vault_only_semantic_vectors_in_conn(conn)?;
    }
    Ok(())
}

fn sqlite_table_exists(conn: &Connection, name: &str) -> Result<bool, StoreError> {
    let exists: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![name],
        |r| r.get(0),
    )?;
    Ok(exists > 0)
}

/// Targeted O(|node_ids|) purge of semantic embeddings (`v8_embedding_meta` +
/// `nodes_semantic_vec`) for the exact set of newly-elevated or shredded node IDs.
///
/// Checks table existence once per call, deletes from `v8_embedding_meta` via its PK, and only
/// touches `nodes_semantic_vec` for IDs where `v8_embedding_meta` actually removed a row.
pub(crate) fn purge_semantic_vectors_for_ids_in_conn(
    conn: &Connection,
    node_ids: &[String],
) -> Result<usize, StoreError> {
    if node_ids.is_empty() || !sqlite_table_exists(conn, "v8_embedding_meta")? {
        return Ok(0);
    }
    let has_vec = sqlite_table_exists(conn, "nodes_semantic_vec")?;
    let mut del_meta = conn.prepare("DELETE FROM v8_embedding_meta WHERE node_id = ?1")?;
    let mut del_vec = if has_vec {
        Some(conn.prepare("DELETE FROM nodes_semantic_vec WHERE node_id = ?1")?)
    } else {
        None
    };
    let mut purged = 0usize;
    for nid in node_ids {
        if del_meta.execute(params![nid])? > 0 {
            if let Some(ref mut vec_stmt) = del_vec {
                vec_stmt.execute(params![nid])?;
            }
            purged += 1;
        }
    }
    Ok(purged)
}

/// Full-table sweep purging semantic embeddings for every `vault_only` node in
/// `v8_node_effective_visibility`. Reserved for rare full-graph recomputes (downgrades,
/// migrations, meta-arrows, and census visibility updates).
pub(crate) fn purge_vault_only_semantic_vectors_in_conn(
    conn: &Connection,
) -> Result<usize, StoreError> {
    if !sqlite_table_exists(conn, "v8_embedding_meta")?
        || !sqlite_table_exists(conn, "v8_node_effective_visibility")?
    {
        return Ok(0);
    }
    let victim_ids: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT em.node_id FROM v8_embedding_meta em \
             JOIN v8_node_effective_visibility ev ON ev.node_id = em.node_id \
             WHERE ev.effective_visibility = 'vault_only'",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    purge_semantic_vectors_for_ids_in_conn(conn, &victim_ids)
}

/// Recompute `v8_node_effective_visibility` inside an open SQLite write transaction.
pub(crate) fn recompute_all_effective_visibility_in_tx(
    tx: &Transaction<'_>,
) -> Result<(), StoreError> {
    recompute_all_effective_visibility_in_conn(tx)
}

/// Incremental O(1) maintenance when inserting a brand-new node (`nodes` row already inserted).
pub(crate) fn sync_node_effective_visibility_on_insert_in_tx(
    tx: &Transaction<'_>,
    node_id: &str,
    parent_id: Option<&str>,
    visibility: Visibility,
) -> Result<(), StoreError> {
    let mut rank = visibility_rank(visibility.as_str());
    if let Some(pid) = parent_id {
        let parent_vis: Option<String> = tx
            .query_row(
                "SELECT effective_visibility FROM v8_node_effective_visibility WHERE node_id = ?1",
                params![pid],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(pvis) = parent_vis {
            rank = rank.max(visibility_rank(&pvis));
        }
    }
    tx.execute(
        "INSERT INTO v8_node_effective_visibility(node_id, effective_visibility) \
         VALUES (?1, ?2) \
         ON CONFLICT(node_id) DO UPDATE SET effective_visibility = excluded.effective_visibility",
        params![node_id, rank_to_visibility(rank)],
    )?;
    if rank == 4 {
        let _ = purge_semantic_vectors_for_ids_in_conn(tx, &[node_id.to_owned()])?;
    }
    Ok(())
}

/// Bounded upward BFS propagating `target_rank` (`2`, `3`, or `4`) from `start_node_id` across
/// `parent_id` downward links and eligible `causal`/`structural` arrows.
pub(crate) fn propagate_effective_visibility_upward_in_tx(
    tx: &Transaction<'_>,
    start_node_id: &str,
    target_rank: u8,
) -> Result<(), StoreError> {
    if target_rank <= 1 {
        return Ok(());
    }
    let target_vis = rank_to_visibility(target_rank);
    let current: Option<String> = tx
        .query_row(
            "SELECT effective_visibility FROM v8_node_effective_visibility WHERE node_id = ?1",
            params![start_node_id],
            |row| row.get(0),
        )
        .optional()?;
    let mut to_purge: Vec<String> = Vec::new();
    if let Some(cur) = current {
        if visibility_rank(&cur) >= target_rank {
            if target_rank == 4 {
                let _ = purge_semantic_vectors_for_ids_in_conn(tx, &[start_node_id.to_owned()])?;
            }
            return Ok(());
        }
        tx.execute(
            "UPDATE v8_node_effective_visibility SET effective_visibility = ?1 WHERE node_id = ?2",
            params![target_vis, start_node_id],
        )?;
        if target_rank == 4 {
            to_purge.push(start_node_id.to_owned());
        }
    } else {
        return Ok(());
    }

    let mut stmt_children = tx.prepare("SELECT id FROM nodes WHERE parent_id = ?1")?;
    let mut stmt_out = tx.prepare(if target_rank == 4 {
        "SELECT target_id FROM arrows WHERE source_id = ?1 AND role IN ('causal','structural')"
    } else {
        "SELECT target_id FROM arrows WHERE source_id = ?1 AND role IN ('causal','structural') AND status = 'canon'"
    })?;
    let mut stmt_in = tx.prepare(if target_rank == 4 {
        "SELECT source_id FROM arrows WHERE target_id = ?1 AND role IN ('causal','structural')"
    } else {
        "SELECT source_id FROM arrows WHERE target_id = ?1 AND role IN ('causal','structural') AND status = 'canon'"
    })?;
    let mut stmt_get = tx.prepare(
        "SELECT effective_visibility FROM v8_node_effective_visibility WHERE node_id = ?1",
    )?;
    let mut stmt_set = tx.prepare(
        "UPDATE v8_node_effective_visibility SET effective_visibility = ?1 WHERE node_id = ?2",
    )?;

    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    visited.insert(start_node_id.to_owned());
    queue.push_back(start_node_id.to_owned());

    while let Some(cur) = queue.pop_front() {
        let mut neighbors: Vec<String> = Vec::new();
        for row in stmt_children.query_map(params![cur], |r| r.get::<_, String>(0))? {
            neighbors.push(row?);
        }
        for row in stmt_out.query_map(params![cur], |r| r.get::<_, String>(0))? {
            neighbors.push(row?);
        }
        for row in stmt_in.query_map(params![cur], |r| r.get::<_, String>(0))? {
            neighbors.push(row?);
        }

        for nbr in neighbors {
            if !visited.insert(nbr.clone()) {
                continue;
            }
            let nbr_vis: Option<String> =
                stmt_get.query_row(params![nbr], |r| r.get(0)).optional()?;
            match nbr_vis {
                Some(vis) => {
                    if visibility_rank(&vis) < target_rank {
                        stmt_set.execute(params![target_vis, nbr])?;
                        if target_rank == 4 {
                            to_purge.push(nbr.clone());
                        }
                        queue.push_back(nbr);
                    }
                }
                None => {
                    // Intermediate meta-arrow endpoint: traverse through it without inserting
                    // a non-node row into `v8_node_effective_visibility`.
                    queue.push_back(nbr);
                }
            }
        }
    }
    drop(stmt_children);
    drop(stmt_out);
    drop(stmt_in);
    drop(stmt_get);
    drop(stmt_set);
    if target_rank == 4 && !to_purge.is_empty() {
        let _ = purge_semantic_vectors_for_ids_in_conn(tx, &to_purge)?;
    }
    Ok(())
}

/// Incremental O(1) fast-path maintenance when inserting a new arrow (`arrows` row already inserted).
pub(crate) fn sync_arrow_effective_visibility_on_insert_in_tx(
    tx: &Transaction<'_>,
    role: ArrowRole,
    status: ArrowStatus,
    source_id: &str,
    target_id: &str,
) -> Result<(), StoreError> {
    if !matches!(role, ArrowRole::Causal | ArrowRole::Structural) {
        return Ok(());
    }
    let src_vis: Option<String> = tx
        .query_row(
            "SELECT effective_visibility FROM v8_node_effective_visibility WHERE node_id = ?1",
            params![source_id],
            |r| r.get(0),
        )
        .optional()?;
    let dst_vis: Option<String> = tx
        .query_row(
            "SELECT effective_visibility FROM v8_node_effective_visibility WHERE node_id = ?1",
            params![target_id],
            |r| r.get(0),
        )
        .optional()?;
    match (src_vis, dst_vis) {
        (Some(s), Some(d)) => {
            let rs = visibility_rank(&s);
            let rd = visibility_rank(&d);
            if rs == rd {
                return Ok(());
            }
            if status == ArrowStatus::Canon {
                if rs > rd {
                    propagate_effective_visibility_upward_in_tx(tx, target_id, rs)?;
                } else {
                    propagate_effective_visibility_upward_in_tx(tx, source_id, rd)?;
                }
            } else if rs == 4 && rd < 4 {
                propagate_effective_visibility_upward_in_tx(tx, target_id, 4)?;
            } else if rd == 4 && rs < 4 {
                propagate_effective_visibility_upward_in_tx(tx, source_id, 4)?;
            }
            Ok(())
        }
        _ => {
            // Meta-arrow touching another arrow: run exact O(V+E) recompute.
            recompute_all_effective_visibility_in_tx(tx)
        }
    }
}

fn refresh_effective_visibility_view(conn: &Connection) -> Result<(), StoreError> {
    let manage_tx = conn.is_autocommit();
    if manage_tx {
        conn.execute_batch("BEGIN IMMEDIATE;")?;
    }
    let upgrade_res: Result<(), StoreError> = (|| {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS v8_node_effective_visibility (
               node_id              TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE RESTRICT,
               effective_visibility TEXT NOT NULL
                                      CHECK (effective_visibility IN ('public','staged','obfuscated','vault_only'))
             ) STRICT;
             CREATE INDEX IF NOT EXISTS idx_v8_node_eff_vis_vis
               ON v8_node_effective_visibility(effective_visibility);",
        )?;
        let view_sql: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'view' AND name = 'node_effective_visibility'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let needs_view_swap = view_sql
            .as_deref()
            .is_none_or(|s| !s.contains("v8_node_effective_visibility"));
        let node_count: i64 = conn.query_row("SELECT count(*) FROM nodes", [], |r| r.get(0))?;
        let ev_count: i64 = conn.query_row(
            "SELECT count(*) FROM v8_node_effective_visibility",
            [],
            |r| r.get(0),
        )?;
        if needs_view_swap || ev_count != node_count {
            // Populate the materialized table FIRST (inside this same transaction, so
            // `recompute_all_effective_visibility_in_conn` sees `is_autocommit() == false` and
            // does not start a nested transaction), then swap the view atomically before COMMIT.
            recompute_all_effective_visibility_in_conn(conn)?;
        }
        if needs_view_swap {
            conn.execute_batch(
                "DROP VIEW IF EXISTS node_effective_visibility;
                 CREATE VIEW node_effective_visibility AS
                 SELECT node_id, effective_visibility FROM v8_node_effective_visibility;",
            )?;
        }
        Ok(())
    })();
    if manage_tx {
        match upgrade_res {
            Ok(()) => {
                conn.execute_batch("COMMIT;")?;
                Ok(())
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(err)
            }
        }
    } else {
        upgrade_res
    }
}

/// Additive `ALTER TABLE ... ADD COLUMN` upgrades for v8 files created before the parity
/// columns: every one is nullable or carries its DDL default, so existing rows stay valid and
/// the block-row APIs keep working unchanged.
const PARITY_COLUMNS: &[(&str, &str, &str)] = &[
    (
        "actors",
        "cohort_tags",
        "TEXT NOT NULL DEFAULT '[]' \
         CHECK (json_valid(cohort_tags) AND json_type(cohort_tags) = 'array')",
    ),
    (
        "actors",
        "meta_json",
        "TEXT NOT NULL DEFAULT '{}' \
         CHECK (json_valid(meta_json) AND json_type(meta_json) = 'object')",
    ),
    ("live_projections", "ordinal", "INTEGER NOT NULL DEFAULT 0"),
    ("live_projections", "automerge_doc", "BLOB"),
    (
        "live_projections",
        "visibility",
        "TEXT CHECK (visibility IN ('public','staged','obfuscated','vault_only'))",
    ),
    (
        "nodes",
        "local_meta_json",
        "TEXT NOT NULL DEFAULT '{}' \
         CHECK (json_valid(local_meta_json) AND json_type(local_meta_json) = 'object')",
    ),
];

const PARITY_TABLES_DDL: &str = r#"
CREATE INDEX IF NOT EXISTS idx_nodes_kind ON nodes(kind, created_at);

CREATE TABLE IF NOT EXISTS delegations (
  id              TEXT PRIMARY KEY CHECK (length(id) > 0),
  operator_pubkey TEXT NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  child_pubkey    TEXT NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  author_role     TEXT NOT NULL CHECK (author_role IN ('human_accepted_ai','bot','proxy_sim')),
  label           TEXT NOT NULL CHECK (length(trim(label)) > 0),
  created_at      INTEGER NOT NULL CHECK (created_at >= 0),
  expires_at      INTEGER,
  author_sig      BLOB NOT NULL CHECK (length(author_sig) = 64)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_delegations_child ON delegations(child_pubkey, created_at);

CREATE TABLE IF NOT EXISTS attestations (
  id            TEXT PRIMARY KEY CHECK (length(id) > 0),
  target_id     TEXT NOT NULL CHECK (length(target_id) > 0),
  author_pubkey TEXT NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  standing      TEXT NOT NULL CHECK (standing IN ('canon','pruned','revoked')),
  valid_until   INTEGER,
  created_at    INTEGER NOT NULL CHECK (created_at >= 0),
  author_sig    BLOB NOT NULL CHECK (length(author_sig) = 64)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_attestations_target ON attestations(target_id, created_at);

CREATE TABLE IF NOT EXISTS v8_trace_batches (
  id                INTEGER PRIMARY KEY,
  doc_id            TEXT NOT NULL REFERENCES nodes(id) ON DELETE RESTRICT,
  session_id        TEXT NOT NULL CHECK (length(session_id) > 0),
  batch_seq         INTEGER NOT NULL CHECK (batch_seq >= 0),
  event_count       INTEGER NOT NULL CHECK (event_count >= 0),
  paste_bytes       INTEGER NOT NULL DEFAULT 0 CHECK (paste_bytes >= 0),
  typed_bytes       INTEGER NOT NULL DEFAULT 0 CHECK (typed_bytes >= 0),
  min_hw_ts_us      INTEGER,
  max_hw_ts_us      INTEGER,
  batch_hash        TEXT NOT NULL CHECK (length(batch_hash) = 64),
  events_json       TEXT NOT NULL CHECK (json_valid(events_json) AND json_type(events_json) = 'array'),
  created_at        INTEGER NOT NULL CHECK (created_at >= 0),
  UNIQUE (session_id, doc_id, batch_seq)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_v8_trace_doc ON v8_trace_batches(doc_id, id);

CREATE TABLE IF NOT EXISTS v8_bursts (
  burst_id       INTEGER PRIMARY KEY,
  doc_id         TEXT NOT NULL REFERENCES nodes(id) ON DELETE RESTRICT,
  block_id       TEXT NOT NULL DEFAULT '',
  tx_first       INTEGER NOT NULL DEFAULT 0,
  tx_last        INTEGER NOT NULL DEFAULT 0,
  t_start_hw_us  INTEGER NOT NULL CHECK (t_start_hw_us >= 0),
  t_end_hw_us    INTEGER NOT NULL CHECK (t_end_hw_us >= t_start_hw_us),
  close_reason   TEXT NOT NULL,
  high_friction  INTEGER NOT NULL DEFAULT 0 CHECK (high_friction IN (0,1)),
  is_revision    INTEGER NOT NULL DEFAULT 0 CHECK (is_revision IN (0,1)),
  paste_bytes    INTEGER NOT NULL DEFAULT 0 CHECK (paste_bytes >= 0),
  snapshot_json  TEXT NOT NULL CHECK (json_valid(snapshot_json) AND json_type(snapshot_json) = 'object'),
  created_at     INTEGER NOT NULL CHECK (created_at >= 0)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_v8_bursts_doc ON v8_bursts(doc_id, created_at DESC, burst_id DESC);

CREATE TABLE IF NOT EXISTS v8_embedding_meta (
  node_id      TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE RESTRICT,
  model        TEXT NOT NULL CHECK (length(trim(model)) > 0),
  content_hash TEXT NOT NULL CHECK (length(content_hash) = 64),
  updated_at   INTEGER NOT NULL CHECK (updated_at >= 0)
) STRICT;

CREATE VIRTUAL TABLE IF NOT EXISTS nodes_semantic_vec USING vec0(
  node_id TEXT PRIMARY KEY,
  embedding float[384]
);

CREATE TABLE IF NOT EXISTS v8_memome_flags (
  id           TEXT PRIMARY KEY CHECK (length(id) > 0),
  target_id    TEXT NOT NULL CHECK (length(target_id) > 0),
  species      TEXT NOT NULL DEFAULT '*' CHECK (length(trim(species)) > 0),
  mark_kind    TEXT NOT NULL DEFAULT 'affinity'
                 CHECK (mark_kind IN ('accessibility','affinity','insulator','poised','refractory')),
  polarity     TEXT NOT NULL CHECK (polarity IN ('promote','inhibit')),
  strength     REAL NOT NULL DEFAULT 1.0 CHECK (strength > 0.0 AND strength <= 10.0),
  source       TEXT NOT NULL DEFAULT 'human' CHECK (source IN ('human','crawler','system')),
  reason       TEXT NOT NULL DEFAULT '',
  half_life_ms INTEGER CHECK (half_life_ms IS NULL OR half_life_ms > 0),
  expires_at   INTEGER,
  created_at   INTEGER NOT NULL CHECK (created_at >= 0),
  updated_at   INTEGER NOT NULL CHECK (updated_at >= created_at),
  UNIQUE (target_id, species, source, mark_kind)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_v8_memome_flags_target ON v8_memome_flags(target_id, mark_kind, species);
CREATE INDEX IF NOT EXISTS idx_v8_memome_flags_species ON v8_memome_flags(species, mark_kind, polarity, expires_at);

CREATE TABLE IF NOT EXISTS v8_inbox_markers (
  arrow_id         TEXT PRIMARY KEY REFERENCES arrows(id) ON DELETE CASCADE,
  finding_node_id  TEXT NOT NULL REFERENCES nodes(id) ON DELETE RESTRICT,
  anchor_id        TEXT NOT NULL CHECK (length(anchor_id) > 0),
  species          TEXT NOT NULL CHECK (length(trim(species)) > 0),
  finding_kind     TEXT NOT NULL
                     CHECK (length(trim(finding_kind)) BETWEEN 1 AND 64
                            AND finding_kind NOT LIKE '% %'),
  inbox_state      TEXT NOT NULL DEFAULT 'unread'
                     CHECK (inbox_state IN ('unread','surfaced','acknowledged','promoted','dismissed')),
  salience         REAL NOT NULL DEFAULT 0.5 CHECK (salience >= 0.0 AND salience <= 1.0),
  evidence_hash    TEXT NOT NULL DEFAULT '',
  surface_count    INTEGER NOT NULL DEFAULT 0 CHECK (surface_count >= 0),
  last_surfaced_at INTEGER,
  created_at       INTEGER NOT NULL CHECK (created_at >= 0),
  updated_at       INTEGER NOT NULL CHECK (updated_at >= created_at)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_v8_inbox_anchor ON v8_inbox_markers(anchor_id, inbox_state, salience DESC);
CREATE INDEX IF NOT EXISTS idx_v8_inbox_state ON v8_inbox_markers(inbox_state, salience DESC, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_v8_inbox_finding ON v8_inbox_markers(finding_node_id);

DROP TRIGGER IF EXISTS arrows_identity_immutable;
DROP TRIGGER IF EXISTS arrows_no_delete;
"#;

fn column_exists(conn: &Connection, table: &str, column: &str) -> Result<bool, StoreError> {
    let exists: i64 = conn.query_row(
        "SELECT count(*) FROM pragma_table_info(?1) WHERE name = ?2",
        params![table, column],
        |row| row.get(0),
    )?;
    Ok(exists != 0)
}

/// Bring an already-v8 file up to the current additive shape (see [`ensure_signature_columns`]).
pub fn ensure_parity_columns(conn: &Connection) -> Result<(), StoreError> {
    for (table, column, decl) in PARITY_COLUMNS {
        if !column_exists(conn, table, column)? {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"))?;
        }
    }
    let has_old_pulse_batches: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'v8_pulse_batches'",
        [],
        |row| row.get(0),
    )?;
    let has_new_trace_batches: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'v8_trace_batches'",
        [],
        |row| row.get(0),
    )?;
    if has_old_pulse_batches > 0 && has_new_trace_batches == 0 {
        conn.execute_batch(
            "DROP INDEX IF EXISTS idx_v8_pulse_doc;
             ALTER TABLE v8_pulse_batches RENAME TO v8_trace_batches;
             CREATE INDEX IF NOT EXISTS idx_v8_trace_doc ON v8_trace_batches(doc_id, id);",
        )?;
    }
    let had_semantic_vec_table: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'nodes_semantic_vec'",
        [],
        |row| row.get(0),
    )?;
    let flags_sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'v8_memome_flags'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if flags_sql
        .as_deref()
        .is_some_and(|s| !s.contains("mark_kind") || !s.contains("half_life_ms"))
    {
        rebuild_memome_flags_for_chromatin_marks(conn)?;
    }
    let inbox_sql_pre: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'v8_inbox_markers'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if inbox_sql_pre
        .as_deref()
        .is_some_and(|s| s.contains("'forgotten_thread')") || !s.contains("evidence_hash"))
    {
        rebuild_inbox_markers_for_custom_kinds(conn)?;
    }
    conn.execute_batch(PARITY_TABLES_DDL)?;
    reconcile_homogeneous_vector_tables(conn, had_semantic_vec_table == 0)?;
    let actors_sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'actors'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if !actors_sql.unwrap_or_default().contains("'ephemeral_ghost'") {
        rebuild_actors_for_ephemeral_ghost(conn)?;
    }
    refresh_effective_visibility_view(conn)?;
    Ok(())
}

/// Ensure `nodes_vec` (strictly `fnv1a-384-v1` over macro/semantic nodes) and `nodes_semantic_vec`
/// (strictly one `active_embedding_space` neural model) are disjoint, homogeneous, and pre-populated
/// before `ReaderPool` opens read-only WAL handles (`WP-U1`, `WP-U2`).
fn reconcile_homogeneous_vector_tables(
    conn: &Connection,
    freshly_created_semantic_vec: bool,
) -> Result<(), StoreError> {
    if freshly_created_semantic_vec {
        // Older v8 files stored neural vectors directly inside `nodes_vec` for rows listed in
        // `v8_embedding_meta`. Split them cleanly into `nodes_semantic_vec` under one dominant
        // model, and restore deterministic `hash_embedding_384` vectors into `nodes_vec`.
        let dominant_model: Option<String> = conn
            .query_row(
                "SELECT model FROM v8_embedding_meta GROUP BY model ORDER BY count(*) DESC, model ASC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(model) = dominant_model {
            conn.execute(
                "DELETE FROM v8_embedding_meta WHERE model <> ?1",
                params![model],
            )?;
            let pairs: Vec<(String, Vec<u8>, String)> = {
                let mut stmt = conn.prepare(
                    "SELECT em.node_id, nv.embedding, n.content \
                     FROM v8_embedding_meta em \
                     JOIN nodes_vec nv ON nv.node_id = em.node_id \
                     JOIN nodes n ON n.id = em.node_id",
                )?;
                let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for (nid, sem_blob, content) in pairs {
                conn.execute(
                    "DELETE FROM nodes_semantic_vec WHERE node_id = ?1",
                    params![nid],
                )?;
                conn.execute(
                    "INSERT INTO nodes_semantic_vec(node_id, embedding) VALUES (?1, ?2)",
                    params![nid, sem_blob],
                )?;
                let _ = super::retrieval::index_node_vector(conn, &nid, &content)?;
            }
            let model_json =
                serde_json::to_string(&model).map_err(|e| StoreError::Internal(e.to_string()))?;
            conn.execute(
                "INSERT INTO vault_meta(key, value) VALUES (?1, ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![super::embedding::ACTIVE_EMBEDDING_SPACE_KEY, model_json],
            )?;
        }
    }

    // Purge any raw `l2_burst` snapshots or `tool_run` rows from both vector tables (`SPEC.md` §5.1).
    let ineligible_ids: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT id FROM nodes \
             WHERE kind = 'tool_run' \
                OR COALESCE(json_extract(meta_json, '$.snapshot_role'), '') = 'l2_burst'",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for nid in ineligible_ids {
        conn.execute("DELETE FROM nodes_vec WHERE node_id = ?1", params![nid])?;
        conn.execute(
            "DELETE FROM nodes_semantic_vec WHERE node_id = ?1",
            params![nid],
        )?;
        conn.execute(
            "DELETE FROM v8_embedding_meta WHERE node_id = ?1",
            params![nid],
        )?;
    }

    // Pre-populate missing eligible `nodes_vec` rows at open so `ReaderPool` never needs lazy writes.
    let missing = super::retrieval::nodes_missing_vectors(conn)?;
    for (id, content) in &missing {
        let _ = super::retrieval::index_node_vector(conn, id, content)?;
    }
    Ok(())
}

/// The `actors` statement of [`V8_DDL`], with its table name replaced by `name`. Extracted from
/// the live DDL so a rebuilt table can never drift from a freshly created one.
fn actors_ddl_as(name: &str) -> String {
    const START: &str = "CREATE TABLE actors (";
    const END: &str = ") STRICT;";
    let start = V8_DDL.find(START).expect("V8_DDL declares actors");
    let end = start
        + V8_DDL[start..]
            .find(END)
            .expect("actors DDL terminates with ) STRICT;")
        + END.len();
    let statement = &V8_DDL[start..end];
    // Only the first occurrence (the table name) is replaced; `REFERENCES actors(pubkey)` keeps
    // naming `actors`, which is what the table is called again after the rename.
    statement.replacen(
        "CREATE TABLE actors (",
        &format!("CREATE TABLE {name} ("),
        1,
    )
}

/// Upgrade older `v8_memome_flags` tables (which predated `mark_kind`, `half_life_ms`, and the
/// 4-column uniqueness key) in place inside an atomic transaction.
fn rebuild_memome_flags_for_chromatin_marks(conn: &Connection) -> Result<(), StoreError> {
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    let outcome = (|| -> Result<(), StoreError> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<(), StoreError> {
            let mark_kind_expr = if column_exists(conn, "v8_memome_flags", "mark_kind")? {
                "COALESCE(mark_kind, 'affinity')"
            } else {
                "'affinity'"
            };
            let half_life_expr = if column_exists(conn, "v8_memome_flags", "half_life_ms")? {
                "half_life_ms"
            } else {
                "NULL"
            };
            let reason_expr = if column_exists(conn, "v8_memome_flags", "reason")? {
                "COALESCE(reason, '')"
            } else {
                "''"
            };
            let source_expr = if column_exists(conn, "v8_memome_flags", "source")? {
                "COALESCE(source, 'human')"
            } else {
                "'human'"
            };
            let expires_expr = if column_exists(conn, "v8_memome_flags", "expires_at")? {
                "expires_at"
            } else {
                "NULL"
            };
            conn.execute_batch(&format!(
                "CREATE TABLE v8_memome_flags_rebuilt (
                   id           TEXT PRIMARY KEY CHECK (length(id) > 0),
                   target_id    TEXT NOT NULL CHECK (length(target_id) > 0),
                   species      TEXT NOT NULL DEFAULT '*' CHECK (length(trim(species)) > 0),
                   mark_kind    TEXT NOT NULL DEFAULT 'affinity'
                                  CHECK (mark_kind IN ('accessibility','affinity','insulator','poised','refractory')),
                   polarity     TEXT NOT NULL CHECK (polarity IN ('promote','inhibit')),
                   strength     REAL NOT NULL DEFAULT 1.0 CHECK (strength > 0.0 AND strength <= 10.0),
                   source       TEXT NOT NULL DEFAULT 'human' CHECK (source IN ('human','crawler','system')),
                   reason       TEXT NOT NULL DEFAULT '',
                   half_life_ms INTEGER CHECK (half_life_ms IS NULL OR half_life_ms > 0),
                   expires_at   INTEGER,
                   created_at   INTEGER NOT NULL CHECK (created_at >= 0),
                   updated_at   INTEGER NOT NULL CHECK (updated_at >= created_at),
                   UNIQUE (target_id, species, source, mark_kind)
                 ) STRICT;
                 INSERT INTO v8_memome_flags_rebuilt
                   (id, target_id, species, mark_kind, polarity, strength, source, reason,
                    half_life_ms, expires_at, created_at, updated_at)
                 SELECT id, target_id, species, {mark_kind_expr}, polarity, strength, {source_expr},
                        {reason_expr}, {half_life_expr}, {expires_expr}, created_at, updated_at
                 FROM v8_memome_flags;
                 DROP TABLE v8_memome_flags;
                 ALTER TABLE v8_memome_flags_rebuilt RENAME TO v8_memome_flags;
                 CREATE INDEX idx_v8_memome_flags_target ON v8_memome_flags(target_id, mark_kind, species);
                 CREATE INDEX idx_v8_memome_flags_species ON v8_memome_flags(species, mark_kind, polarity, expires_at);"
            ))?;
            let violations: i64 =
                conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get(0)
                })?;
            if violations != 0 {
                return Err(StoreError::SchemaIncomplete(format!(
                    "{violations} foreign key violations after rebuilding v8_memome_flags"
                )));
            }
            Ok(())
        })();
        match res {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    })();
    conn.pragma_update(None, "foreign_keys", "ON")?;
    outcome
}

/// Upgrade older `v8_inbox_markers` tables (which enforced the original 4-kind CHECK constraint
/// and/or predated `evidence_hash`) in place inside an atomic transaction.
fn rebuild_inbox_markers_for_custom_kinds(conn: &Connection) -> Result<(), StoreError> {
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    let outcome = (|| -> Result<(), StoreError> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<(), StoreError> {
            let evidence_expr = if column_exists(conn, "v8_inbox_markers", "evidence_hash")? {
                "COALESCE(evidence_hash, '')"
            } else {
                "''"
            };
            let surface_expr = if column_exists(conn, "v8_inbox_markers", "surface_count")? {
                "COALESCE(surface_count, 0)"
            } else {
                "0"
            };
            let last_surfaced_expr = if column_exists(conn, "v8_inbox_markers", "last_surfaced_at")?
            {
                "last_surfaced_at"
            } else {
                "NULL"
            };
            conn.execute_batch(&format!(
                "CREATE TABLE v8_inbox_markers_rebuilt (
                   arrow_id         TEXT PRIMARY KEY REFERENCES arrows(id) ON DELETE CASCADE,
                   finding_node_id  TEXT NOT NULL REFERENCES nodes(id) ON DELETE RESTRICT,
                   anchor_id        TEXT NOT NULL CHECK (length(anchor_id) > 0),
                   species          TEXT NOT NULL CHECK (length(trim(species)) > 0),
                   finding_kind     TEXT NOT NULL
                                      CHECK (length(trim(finding_kind)) BETWEEN 1 AND 64
                                             AND finding_kind NOT LIKE '% %'),
                   inbox_state      TEXT NOT NULL DEFAULT 'unread'
                                      CHECK (inbox_state IN ('unread','surfaced','acknowledged','promoted','dismissed')),
                   salience         REAL NOT NULL DEFAULT 0.5 CHECK (salience >= 0.0 AND salience <= 1.0),
                   evidence_hash    TEXT NOT NULL DEFAULT '',
                   surface_count    INTEGER NOT NULL DEFAULT 0 CHECK (surface_count >= 0),
                   last_surfaced_at INTEGER,
                   created_at       INTEGER NOT NULL CHECK (created_at >= 0),
                   updated_at       INTEGER NOT NULL CHECK (updated_at >= created_at)
                 ) STRICT;
                 INSERT INTO v8_inbox_markers_rebuilt
                   (arrow_id, finding_node_id, anchor_id, species, finding_kind, inbox_state,
                    salience, evidence_hash, surface_count, last_surfaced_at, created_at, updated_at)
                 SELECT arrow_id, finding_node_id, anchor_id, species, finding_kind, inbox_state,
                        salience, {evidence_expr}, {surface_expr}, {last_surfaced_expr}, created_at, updated_at
                 FROM v8_inbox_markers;
                 DROP TABLE v8_inbox_markers;
                 ALTER TABLE v8_inbox_markers_rebuilt RENAME TO v8_inbox_markers;
                 CREATE INDEX idx_v8_inbox_anchor ON v8_inbox_markers(anchor_id, inbox_state, salience DESC);
                 CREATE INDEX idx_v8_inbox_state ON v8_inbox_markers(inbox_state, salience DESC, updated_at DESC);
                 CREATE INDEX idx_v8_inbox_finding ON v8_inbox_markers(finding_node_id);"
            ))?;
            let violations: i64 =
                conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get(0)
                })?;
            if violations != 0 {
                return Err(StoreError::SchemaIncomplete(format!(
                    "{violations} foreign key violations after rebuilding v8_inbox_markers"
                )));
            }
            Ok(())
        })();
        match res {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    })();
    conn.pragma_update(None, "foreign_keys", "ON")?;
    outcome
}

/// A CHECK constraint cannot be altered in place, so admitting `ephemeral_ghost` on an older
/// file means recreating `actors` with the current DDL and copying the rows. Foreign keys are
/// toggled outside the transaction (SQLite refuses inside one) and `pragma_foreign_key_check`
/// gates the commit; any failure rolls back and leaves the file exactly as it was.
fn rebuild_actors_for_ephemeral_ghost(conn: &Connection) -> Result<(), StoreError> {
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    let outcome = rebuild_actors_in_transaction(conn);
    conn.pragma_update(None, "foreign_keys", "ON")?;
    outcome
}

fn rebuild_actors_in_transaction(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let outcome = (|| {
        conn.execute_batch(&format!(
            "{ddl} \
             INSERT INTO actors_rebuilt(pubkey, author_role, key_origin, operator_key, \
                                      display_name, cohort_tags, meta_json, created_at) \
             SELECT pubkey, author_role, key_origin, operator_key, display_name, \
                    COALESCE({cohort}, '[]'), COALESCE({meta}, '{{}}'), created_at \
             FROM actors; \
             DROP TABLE actors; \
             ALTER TABLE actors_rebuilt RENAME TO actors; \
             CREATE INDEX idx_actors_operator ON actors(operator_key, author_role);",
            ddl = actors_ddl_as("actors_rebuilt"),
            cohort = if column_exists(conn, "actors", "cohort_tags")? {
                "cohort_tags"
            } else {
                "NULL"
            },
            meta = if column_exists(conn, "actors", "meta_json")? {
                "meta_json"
            } else {
                "NULL"
            },
        ))?;
        let violations: i64 =
            conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })?;
        if violations != 0 {
            return Err(StoreError::SchemaIncomplete(format!(
                "{violations} foreign key violations after rebuilding actors"
            )));
        }
        Ok(())
    })();
    match outcome {
        Ok(()) => conn.execute_batch("COMMIT").map_err(Into::into),
        Err(error) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(error)
        }
    }
}

// ---- v7 -> v8 migration ------------------------------------------------------------------

/// Counts the migration driver reports (stored as `vault_meta.migration_report`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationReport {
    /// Rows in the source `v7_actors` (all preserved as `legacy_hash`).
    pub v7_actors: i64,
    /// Rows in the source `v7_posts` (one node each).
    pub v7_posts: i64,
    /// Rows in the source `v7_post_nodes` (one live projection each).
    pub v7_post_nodes: i64,
    /// Rows in the source `v7_post_edges`.
    pub v7_post_edges: i64,
    /// Rows in the source `v7_edge_votes`.
    pub v7_edge_votes: i64,
    /// Rows in the source `v7_edge_walks`.
    pub v7_edge_walks: i64,
    /// Nodes after the copy; must equal `v7_posts`.
    pub nodes: i64,
    /// Arrows after the copy (including the synthetic `legacy_prune:*` tombstones).
    pub arrows: i64,
    /// Witnesses after the copy.
    pub witnesses: i64,
    /// Live projections after the copy; must equal `v7_post_nodes`.
    pub live_projections: i64,
    /// Reversed `next` arrows omitted because an `answers` arrow already held the slot.
    pub omitted_duplicate_next: i64,
    /// Synthetic `legacy_prune:*` tombstones for pruned posts without a causal link.
    pub pruned_tombstones: i64,
    /// Documents whose frontier held a head that is not 64 lowercase hex (kept, lowercased).
    pub non_hex_head_docs: i64,
    /// Deterministic local vectors written to `nodes_vec` for the copied nodes (wordless nodes
    /// are not indexed). Default 0 in reports stored before the vector route auto-populated.
    #[serde(default)]
    pub vectors: i64,
    /// Milliseconds the migration transaction took.
    pub elapsed_ms: i64,
}

/// The temporary frontier table the driver fills from Rust (proposal §2.3).
const HEADS_TEMP_DDL: &str = r#"
CREATE TEMP TABLE _v7_heads (
  post_id    TEXT PRIMARY KEY,
  tx_id      INTEGER,
  head_hash  TEXT NOT NULL,
  heads_json TEXT NOT NULL,
  changed_at INTEGER NOT NULL
) WITHOUT ROWID;
"#;

/// Rename the v7 graph/canonical tables to their archive names (proposal §2.3, verbatim).
const V7_RENAME_SQL: &str = r#"
ALTER TABLE actors     RENAME TO v7_actors;
ALTER TABLE posts      RENAME TO v7_posts;
ALTER TABLE post_nodes RENAME TO v7_post_nodes;
ALTER TABLE post_edges RENAME TO v7_post_edges;
ALTER TABLE edge_votes RENAME TO v7_edge_votes;
ALTER TABLE edge_walks RENAME TO v7_edge_walks;
DROP TABLE IF EXISTS post_nodes_fts;
"#;

/// The copy logic from proposal §2.3, verbatim. Runs after [`V8_FULL_DDL`] inside the driver's
/// transaction; the `PRAGMA`/`BEGIN`/`COMMIT` lines are performed by the driver.
const V7_COPY_SQL: &str = r#"
INSERT INTO actors(pubkey, author_role, key_origin, operator_key, display_name, created_at)
SELECT lower(hex(pubkey)),
       CASE kind WHEN 'human' THEN 'human' ELSE 'bot' END,
       'legacy_hash',
       CASE WHEN parent_pubkey IS NULL THEN NULL ELSE lower(hex(parent_pubkey)) END,
       label,
       created_at
FROM v7_actors;

INSERT INTO nodes(id, kind, author_pubkey, author_role, parent_id,
                  span_start, span_end, content, visibility, publish_after, meta_json, created_at)
SELECT p.post_id,
       CASE p.role
         WHEN 'dsh_prompt' THEN 'turn_user'
         WHEN 'dsh_response' THEN 'turn_assistant'
         WHEN 'concept' THEN 'meme'
         ELSE 'block'
       END,
       lower(hex(p.author_pubkey)),
       CASE a.kind WHEN 'human' THEN 'human' ELSE 'bot' END,
       p.parent_post_id,
       NULL, NULL,
       COALESCE((SELECT group_concat(pn.text, char(10) || char(10) ORDER BY pn.ordinal)
                 FROM v7_post_nodes pn WHERE pn.post_id = p.post_id), ''),
       CASE WHEN p.vault_only = 1 THEN 'vault_only' ELSE 'staged' END,
       NULL,
       json_object(
         'head_hash', COALESCE(h.head_hash, ''),
         'heads', json(COALESCE(h.heads_json, '[]')),
         'ui_state', CASE
           WHEN p.visibility = 'pruned' THEN 'pruned'
           WHEN p.visibility IN ('canon','open','collapsed') THEN p.visibility
         END,
         'legacy', json_object(
           'post_id', p.post_id,
           'role', p.role,
           'board', p.board,
           'visibility', p.visibility,
           'vault_only', p.vault_only,
           'canonical_key', p.canonical_key,
           'source_ref', p.source_ref,
           'data', json(p.data_json),
           'source_meta', json(p.source_meta_json),
           'tx_id', h.tx_id,
           -- json() re-marks the COALESCE result as JSON: older bundled SQLite drops the
           -- subtype through COALESCE and would store the block list as a quoted string.
           'blocks', json(COALESCE((
             SELECT json_group_array(json_object(
               'node_id', pn.node_id, 'ordinal', pn.ordinal, 'kind', pn.kind,
               'text', pn.text, 'attribution', json(pn.attribution_json), 'tx_id', pn.tx_id)
               ORDER BY pn.ordinal)
             FROM v7_post_nodes pn WHERE pn.post_id = p.post_id), json('[]')))
         )
       ),
       p.created_at
FROM v7_posts p
JOIN v7_actors a ON a.pubkey = p.author_pubkey
LEFT JOIN _v7_heads h ON h.post_id = p.post_id;

INSERT INTO live_projections(doc_id, block_id, ordinal, kind, content, head_hash, updated_at)
SELECT pn.post_id, pn.node_id, COALESCE(pn.ordinal, 0),
       CASE pn.kind WHEN 'heading' THEN 'heading' ELSE 'paragraph' END,
       pn.text, h.head_hash, h.changed_at
FROM v7_post_nodes pn
JOIN _v7_heads h ON h.post_id = pn.post_id
JOIN nodes n ON n.id = pn.post_id;

WITH base AS (
  SELECT e.edge_id, e.source_post_id AS src, e.target_post_id AS dst, e.edge_type,
         e.author_pubkey, e.rationale, e.status, e.created_at, e.anchor_node_id, e.data_json,
         (s.kind IN ('turn_user','turn_assistant')
          AND t.kind IN ('turn_user','turn_assistant')) AS both_turn,
         COALESCE((SELECT SUM(v.value) FROM v7_edge_votes v WHERE v.edge_id = e.edge_id), 0) AS vote_sum,
         COALESCE((SELECT COUNT(*) FROM v7_edge_walks w WHERE w.edge_id = e.edge_id), 0) AS walk_total
  FROM v7_post_edges e
  JOIN nodes s ON s.id = e.source_post_id
  JOIN nodes t ON t.id = e.target_post_id
), mapped AS (
  SELECT base.*,
    CASE base.edge_type
      WHEN 'answers' THEN 'replies_to'
      WHEN 'next' THEN CASE WHEN base.both_turn THEN 'replies_to' ELSE 'contains' END
      WHEN 'starts' THEN CASE WHEN base.both_turn THEN 'replies_to' ELSE 'contains' END
      WHEN 'alias_of' THEN 'aliases'
      WHEN 'subtag_of' THEN 'member_of'
      WHEN 'tag' THEN 'member_of'
      WHEN 'supports' THEN 'supports'
      WHEN 'contradicts' THEN 'contradicts'
      WHEN 'synthesizes' THEN 'synthesizes'
      WHEN 'abstracts' THEN 'abstracts'
      WHEN 'supersedes' THEN 'supersedes'
      WHEN 'tagged_with' THEN 'tagged_with'
      WHEN 'prefers' THEN 'prefers'
      WHEN 'rejects' THEN 'rejects'
      WHEN 'replies_to' THEN 'replies_to'
      WHEN 'forks_from' THEN 'forks_from'
      WHEN 'merges' THEN 'merges'
      WHEN 'contains' THEN 'contains'
      WHEN 'span_of' THEN 'span_of'
      WHEN 'member_of' THEN 'member_of'
      WHEN 'compiles_from' THEN 'compiles_from'
      WHEN 'interprets' THEN 'interprets'
      WHEN 'distills' THEN 'distills'
      WHEN 'echoes' THEN 'legacy:echoes'
      WHEN 'depends_on' THEN 'legacy:depends_on'
      ELSE 'legacy:unmapped'
    END AS new_type,
    CASE WHEN base.both_turn AND base.edge_type IN ('next','starts') THEN base.dst ELSE base.src END AS new_src,
    CASE WHEN base.both_turn AND base.edge_type IN ('next','starts') THEN base.src ELSE base.dst END AS new_dst
  FROM base
  WHERE NOT (base.edge_type = 'next' AND base.both_turn AND EXISTS (
    SELECT 1 FROM v7_post_edges x
    WHERE x.edge_type = 'answers'
      AND x.source_post_id = base.dst AND x.target_post_id = base.src
  ))
), typed AS (
  SELECT mapped.*,
    CASE
      WHEN new_type IN ('replies_to','forks_from','merges') THEN 'causal'
      WHEN new_type IN ('contains','span_of','member_of') THEN 'structural'
      WHEN new_type IN ('compiles_from','interprets','distills') THEN 'compilation'
      WHEN new_type IN ('prefers','rejects') THEN 'preference'
      ELSE 'associative'
    END AS new_role
  FROM mapped
)
INSERT INTO arrows(id, source_id, target_id, role, type, votes, weight,
                   canon_hits, ghost_hits, author_pubkey, status,
                   valid_from, valid_until, meta_json, created_at)
SELECT edge_id, new_src, new_dst, new_role, new_type, vote_sum,
       CASE WHEN status = 'pruned' THEN -1.0
            ELSE max(0.01, 1.0 + 0.05 * vote_sum + 0.02 * walk_total) END,
       0, 0, lower(hex(author_pubkey)),
       CASE WHEN status = 'pruned' THEN 'pruned' ELSE status END,
       created_at, NULL,
       json_patch(json(data_json), json_object(
         'rationale', rationale,
         'legacy', json_object(
           'edge_id', edge_id, 'edge_type', edge_type, 'status', status,
           'anchor_node_id', anchor_node_id, 'votes', vote_sum, 'walks', walk_total)
       )),
       created_at
FROM typed;

UPDATE arrows SET status = 'pruned', weight = -1.0
WHERE role = 'causal' AND type = 'replies_to'
  AND source_id IN (SELECT post_id FROM v7_posts WHERE visibility = 'pruned');

INSERT INTO arrows(id, source_id, target_id, role, type, votes, weight,
                   canon_hits, ghost_hits, author_pubkey, status,
                   valid_from, valid_until, meta_json, created_at)
SELECT 'legacy_prune:' || p.post_id, p.post_id, p.parent_post_id, 'causal', 'replies_to',
       0, -1.0, 0, 0, lower(hex(p.author_pubkey)), 'pruned',
       p.created_at, NULL,
       json_object('rationale', 'legacy pruned root', 'legacy',
                   json_object('origin', 'v7_pruned_post')),
       p.created_at
FROM v7_posts p
WHERE p.visibility = 'pruned' AND p.parent_post_id IS NOT NULL
  AND NOT EXISTS (
    SELECT 1 FROM arrows a
    WHERE a.role = 'causal' AND a.type = 'replies_to'
      AND a.source_id = p.post_id AND a.target_id = p.parent_post_id
  );

INSERT INTO arrow_witnesses(content_node_id, arrow_id, survived, session_day, created_at)
SELECT a.source_id, a.id,
       CASE WHEN a.status = 'canon' THEN 1 ELSE 0 END,
       strftime('%Y-%m-%d', a.created_at / 1000, 'unixepoch'),
       a.created_at
FROM arrows a
WHERE a.status IN ('canon','pruned')
  AND EXISTS (SELECT 1 FROM nodes n WHERE n.id = a.source_id);

INSERT INTO nodes_fts(id, content) SELECT id, content FROM nodes;
"#;

fn count(conn: &Connection, sql: &str) -> Result<i64, StoreError> {
    Ok(conn.query_row(sql, [], |row| row.get(0))?)
}

/// Deterministic local embeddings for every copied node, inside the migration transaction. The
/// hash embedder is a few microseconds per node and makes no model or network call, so this is
/// index maintenance like the synchronous FTS fill, not the deferred host-embedder pass.
fn backfill_migration_vectors(tx: &rusqlite::Transaction<'_>) -> Result<i64, StoreError> {
    let missing = super::retrieval::nodes_missing_vectors(tx)?;
    let mut written = 0i64;
    for (id, content) in &missing {
        if super::retrieval::index_node_vector(tx, id, content)? {
            written += 1;
        }
    }
    Ok(written)
}

/// Fill `temp._v7_heads` from the v7 `post_changes` frontier using the one runtime head function.
fn fill_heads(tx: &rusqlite::Transaction<'_>) -> Result<usize, StoreError> {
    // Latest change per post: highest tx_id wins (AUTOINCREMENT, so order is total).
    let mut latest: BTreeMap<String, (i64, String, i64)> = BTreeMap::new();
    {
        let mut stmt =
            tx.prepare("SELECT post_id, tx_id, heads_json, created_at FROM post_changes ORDER BY post_id, tx_id")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let post_id: String = row.get(0)?;
            let tx_id: i64 = row.get(1)?;
            let heads_json: String = row.get(2)?;
            let created_at: i64 = row.get(3)?;
            latest.insert(post_id, (tx_id, heads_json, created_at));
        }
    }
    let mut non_hex_docs = 0usize;
    let mut stmt = tx.prepare("SELECT post_id, created_at FROM posts ORDER BY post_id")?;
    let posts: Vec<(String, i64)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut insert = tx.prepare(
        "INSERT INTO temp._v7_heads(post_id, tx_id, head_hash, heads_json, changed_at) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (post_id, created_at) in posts {
        let (tx_id, heads_json, changed_at) = match latest.get(&post_id) {
            Some((tx_id, heads_json, changed_at)) => (*tx_id, heads_json.clone(), *changed_at),
            None => {
                insert.execute(rusqlite::params![
                    post_id,
                    Option::<i64>::None,
                    "",
                    "[]",
                    created_at
                ])?;
                continue;
            }
        };
        let raw: Vec<String> =
            serde_json::from_str(&heads_json).map_err(|error| StoreError::MigrationBlocked {
                from: SCHEMA_VERSION_V7,
                to: SCHEMA_VERSION_V8,
                reason: format!(
                    "post {post_id}: heads_json is not a JSON array of strings ({error})"
                ),
            })?;
        let canonical = canonical_heads(&raw);
        if canonical.non_hex_heads > 0 {
            non_hex_docs += 1;
        }
        let heads_json = serde_json::to_string(&canonical.heads)
            .map_err(|error| StoreError::Internal(error.to_string()))?;
        insert.execute(rusqlite::params![
            post_id,
            tx_id,
            canonical.head_hash,
            heads_json,
            changed_at
        ])?;
    }
    Ok(non_hex_docs)
}

/// Migrate a connected, unlocked, `user_version = 7` database to v8 in one IMMEDIATE
/// transaction. The caller must not have started a transaction. On any failure the vault is
/// unchanged and still at 7; on success `user_version` is 8, enforcement is back on, and the
/// report is also stored under `vault_meta.migration_report`.
pub fn migrate_v7_to_v8(conn: &mut Connection) -> Result<MigrationReport, StoreError> {
    if !fts5_available(conn)? {
        return Err(StoreError::FtsUnavailable);
    }
    let started = std::time::Instant::now();
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    let outcome = migrate_in_transaction(conn, started);
    // Enforcement is restored whatever happened inside; a failed migration left the file at 7.
    conn.pragma_update(None, "foreign_keys", "ON")?;
    outcome
}

fn migrate_in_transaction(
    conn: &mut Connection,
    started: std::time::Instant,
) -> Result<MigrationReport, StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let v7_actors = count(&tx, "SELECT count(*) FROM actors")?;
    let v7_posts = count(&tx, "SELECT count(*) FROM posts")?;
    let v7_post_nodes = count(&tx, "SELECT count(*) FROM post_nodes")?;
    let v7_post_edges = count(&tx, "SELECT count(*) FROM post_edges")?;
    let v7_edge_votes = count(&tx, "SELECT count(*) FROM edge_votes")?;
    let v7_edge_walks = count(&tx, "SELECT count(*) FROM edge_walks")?;
    let omitted_duplicate_next: i64 = tx.query_row(
        "SELECT count(*) FROM post_edges e JOIN posts s ON s.post_id = e.source_post_id \
              JOIN posts t ON t.post_id = e.target_post_id \
         WHERE e.edge_type = 'next' AND s.role IN ('dsh_prompt','dsh_response') \
           AND t.role IN ('dsh_prompt','dsh_response') AND EXISTS ( \
             SELECT 1 FROM post_edges x WHERE x.edge_type = 'answers' \
               AND x.source_post_id = e.target_post_id AND x.target_post_id = e.source_post_id)",
        [],
        |row| row.get(0),
    )?;

    tx.execute_batch(HEADS_TEMP_DDL)?;
    let non_hex_head_docs = fill_heads(&tx)?;
    tx.execute_batch(V7_RENAME_SQL)?;
    create_v8_objects(&tx)?;
    tx.execute_batch(V7_COPY_SQL)?;
    tx.execute_batch("DROP TABLE temp._v7_heads;")?;
    recompute_all_effective_visibility_in_tx(&tx)?;
    let vectors = backfill_migration_vectors(&tx)?;

    // Source/destination count agreement: the copy is all-or-nothing.
    let nodes = count(&tx, "SELECT count(*) FROM nodes")?;
    let live_projections = count(&tx, "SELECT count(*) FROM live_projections")?;
    let legacy_actors = count(&tx, "SELECT count(*) FROM actors")?;
    let mismatch = |what: &str| StoreError::MigrationBlocked {
        from: SCHEMA_VERSION_V7,
        to: SCHEMA_VERSION_V8,
        reason: format!("{what}: the copy is not lossless; nothing was written"),
    };
    if nodes != v7_posts {
        return Err(mismatch(&format!("{nodes} nodes from {v7_posts} posts")));
    }
    if legacy_actors != v7_actors {
        return Err(mismatch(&format!(
            "{legacy_actors} actors from {v7_actors}"
        )));
    }
    // Every post has a `_v7_heads` row (head_hash "" when it has no change), so every block
    // becomes exactly one projection.
    if live_projections != v7_post_nodes {
        return Err(mismatch(&format!(
            "{live_projections} live projections from {v7_post_nodes} post_nodes"
        )));
    }

    // Foreign keys are checked before COMMIT, as the proposal requires.
    let violations: i64 =
        tx.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })?;
    if violations != 0 {
        return Err(StoreError::MigrationBlocked {
            from: SCHEMA_VERSION_V7,
            to: SCHEMA_VERSION_V8,
            reason: format!("{violations} foreign key violations after the copy"),
        });
    }

    let report = MigrationReport {
        v7_actors,
        v7_posts,
        v7_post_nodes,
        v7_post_edges,
        v7_edge_votes,
        v7_edge_walks,
        nodes,
        arrows: count(&tx, "SELECT count(*) FROM arrows")?,
        witnesses: count(&tx, "SELECT count(*) FROM arrow_witnesses")?,
        live_projections,
        omitted_duplicate_next,
        pruned_tombstones: count(
            &tx,
            "SELECT count(*) FROM arrows WHERE id LIKE 'legacy_prune:%'",
        )?,
        non_hex_head_docs: non_hex_head_docs as i64,
        vectors,
        elapsed_ms: started.elapsed().as_millis().min(i64::MAX as u128) as i64,
    };
    tx.execute(
        "INSERT INTO vault_meta(key, value) VALUES ('migration_report', ?1) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [serde_json::to_string(&report).map_err(|e| StoreError::Internal(e.to_string()))?],
    )?;
    tx.execute(
        "INSERT INTO vault_meta(key, value) VALUES ('schema', '\"v8\"') \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [],
    )?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION_V8)?;
    verify_schema(&tx)?;
    tx.commit()?;
    Ok(report)
}

/// SHA-256 of `bytes` as 64 lowercase hex (the `head_hash` primitive; exposed for the identity
/// module and tests).
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Order two head hashes the way [`canonical_heads`] sorts them (byte order). Kept for callers
/// that need the same ordering without re-deriving it.
pub fn compare_heads(a: &str, b: &str) -> Ordering {
    a.trim()
        .to_ascii_lowercase()
        .cmp(&b.trim().to_ascii_lowercase())
}
