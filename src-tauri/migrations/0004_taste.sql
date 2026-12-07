-- 0004_taste: Phase 3 slice B2. The Author Taste Profile, verbatim from docs/taste-profile.md §5.
--
-- Nothing here rebuilds a table: `docs` gets two ADD COLUMNs (proved ALTER-able in Phase 1 by
-- `store::docs_accepts_taste_columns_future_migration`), the rest are new tables. Nothing has a foreign key to
-- `l3_lineage` and none cascades: lineage is never deleted, so traits never orphan. A reset is a timestamp
-- watermark (`taste_reset_at` / `taste_settings.reset_at_ms`), never a DELETE; a mute is a `state`, never a DELETE.

ALTER TABLE docs ADD COLUMN taste_scope TEXT NOT NULL DEFAULT 'global'
  CHECK (taste_scope IN ('global','document_only','excluded'));
ALTER TABLE docs ADD COLUMN taste_reset_at INTEGER;          -- doc_reset_at; NULL = never reset

-- DEVIATION from §5 (the only one; recorded in docs/PHASE3-NOTES.md §B2): §5 declares `PRIMARY KEY (scope, doc_id)`
-- with `doc_id` NULL for the global row. In a STRICT table every PRIMARY KEY column is implicitly NOT NULL, so that
-- definition can never hold the global row (verified: "NOT NULL constraint failed: taste_settings.doc_id"), and
-- the global watermark would have nowhere to live. Same columns, same CHECKs; the composite key is replaced by two
-- partial UNIQUE indexes, which still enforce "exactly one global row + one per document".
CREATE TABLE taste_settings (                                 -- exactly one global row + one per document
  scope        TEXT NOT NULL CHECK (scope IN ('global','document')),
  doc_id       TEXT REFERENCES docs(doc_id),
  reset_at_ms  INTEGER,                                       -- global_reset_at / doc_reset_at
  updated_ms   INTEGER NOT NULL,
  CHECK ((scope = 'document') = (doc_id IS NOT NULL))
) STRICT;
CREATE UNIQUE INDEX taste_settings_global ON taste_settings(scope) WHERE scope = 'global';
CREATE UNIQUE INDEX taste_settings_doc    ON taste_settings(doc_id) WHERE scope = 'document';

CREATE TABLE taste_traits (
  trait_id        INTEGER PRIMARY KEY,
  scope           TEXT NOT NULL CHECK (scope IN ('global','document')),
  doc_id          TEXT REFERENCES docs(doc_id),
  statement       TEXT NOT NULL CHECK (length(statement) BETWEEN 1 AND 280),
  evidence_json   TEXT NOT NULL,          -- {"lineage_ids":[...], "tx_ranges":[[a,b],...]} — never deleted
  observed_from_tx INTEGER NOT NULL,       -- the Layer 3 tx range this came from
  observed_ms     INTEGER NOT NULL,        -- watermark comparison field
  weight          REAL NOT NULL DEFAULT 1.0 CHECK (weight >= 0),
  state           TEXT NOT NULL DEFAULT 'active' CHECK (state IN ('active','pinned','muted')),
  state_ms        INTEGER,                 -- when pinned/muted was set
  model_id        TEXT NOT NULL,
  CHECK ((scope = 'document') = (doc_id IS NOT NULL)),
  CHECK ((state = 'active') = (state_ms IS NULL))
) STRICT;
CREATE INDEX taste_active ON taste_traits(observed_ms DESC) WHERE state != 'muted';

CREATE TABLE author_rules (
  rule_id    INTEGER PRIMARY KEY,
  scope      TEXT NOT NULL CHECK (scope IN ('global','document')),
  doc_id     TEXT REFERENCES docs(doc_id),
  rule_text  TEXT NOT NULL CHECK (length(rule_text) BETWEEN 1 AND 280),
  priority   INTEGER NOT NULL DEFAULT 0,
  created_ms INTEGER NOT NULL,
  retired_ms INTEGER,
  CHECK ((scope = 'document') = (doc_id IS NOT NULL))
) STRICT;
