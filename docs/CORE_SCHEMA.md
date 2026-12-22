# CORE_SCHEMA — locked vault schema for the DSH-first build

> **Historical v7 — superseded 2026-12-22.** The active v8 store schema is in `SPEC.md` §4,
> `docs/STAGE1_PROPOSAL.md`, and `crates/stet-vault/src/v8/schema.rs`.
> This document is kept for migration reference only.

**Status:** binding for WP2 and the v2/v3/v4 WP4 taste, lineage and margin-card ledgers, plus the v5 Arrow vote/walk ledgers. These tables replace the pre-core-first
`docs`, nodes, and thread tables.
They are SQLite `STRICT` tables in the SQLCipher database. Connections set `PRAGMA foreign_keys=ON`;
the store uses WAL, one writer queue, and `synchronous=FULL`. All `created_at`/`received_at` values are
Unix epoch milliseconds; `hw_ts_us` values remain monotonic session microseconds from L0.

IDs are opaque non-empty text (`post_id` conventionally `p_…`, `edge_id` `e_…`, `node_id` `n_…`).
The format is not parsed by SQL. Public keys are 32-byte x-only secp256k1 BLOBs; JSON surfaces render
them as 64 lowercase hex characters. `json_valid` is the built-in SQLite JSON function.

## 1. Actors and posts

```sql
CREATE TABLE actors (
  pubkey         BLOB PRIMARY KEY CHECK (length(pubkey) = 32),
  kind           TEXT NOT NULL CHECK (kind IN ('human','bot')),
  label          TEXT NOT NULL CHECK (length(trim(label)) > 0),
  parent_pubkey  BLOB REFERENCES actors(pubkey) ON DELETE RESTRICT,
  created_at     INTEGER NOT NULL CHECK (created_at >= 0),
  CHECK (kind = 'human' OR parent_pubkey IS NOT NULL)
) STRICT;

CREATE TABLE posts (
  post_id         TEXT PRIMARY KEY CHECK (length(post_id) > 0),
  parent_post_id  TEXT REFERENCES posts(post_id) ON DELETE RESTRICT,
  author_pubkey   BLOB NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  board           TEXT NOT NULL CHECK (length(trim(board)) > 0),
  visibility      TEXT NOT NULL CHECK (visibility IN ('canon','open','collapsed','pruned')),
  vault_only      INTEGER NOT NULL DEFAULT 0 CHECK (vault_only IN (0,1)),
  created_at      INTEGER NOT NULL CHECK (created_at >= 0),
  CHECK (parent_post_id IS NULL OR parent_post_id <> post_id)
) STRICT;

CREATE INDEX posts_parent ON posts(parent_post_id);
CREATE INDEX posts_board_visibility ON posts(board, visibility);
CREATE INDEX posts_author ON posts(author_pubkey);
```

`parent_post_id` is the entire conversation tree. A root is the one shape with a NULL parent; the
application enforces one root per conversation only as a head-level presentation rule, not as a
separate SQL column. A post may be reparented only by a human action that passes the cycle trigger
below. `pruned` means the body is not shown and does not become model context; it stays a row so
children do not orphan. The effective privacy flag is recursive:

```sql
WITH RECURSIVE ancestors(post_id) AS (
  SELECT :post_id
  UNION
  SELECT p.parent_post_id FROM posts p JOIN ancestors a ON p.post_id = a.post_id
  WHERE p.parent_post_id IS NOT NULL
)
SELECT EXISTS (SELECT 1 FROM ancestors a JOIN posts p ON p.post_id = a.post_id WHERE p.vault_only = 1);
```

That result is true if the target **or any ancestor** is `vault_only`; every export/model gate uses it,
not a single column lookup.

### Acyclicity is enforced in SQLite, not only in the writer

```sql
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
```

The `CHECK (parent_post_id IS NULL OR parent_post_id <> post_id)` shape is redundant for inserts
(caught by the trigger) but useful documentation for non-SQLite consumers. Foreign-key rejection plus
the trigger means no dangling parent and no indirect cycle. WP2 must include tests for self-parent and
a three-node cycle during both insert and reparent.

## 2. Associative edges — cycles allowed

```sql
CREATE TABLE post_edges (
  edge_id           TEXT PRIMARY KEY CHECK (length(edge_id) > 0),
  source_post_id    TEXT NOT NULL REFERENCES posts(post_id) ON DELETE RESTRICT,
  target_post_id    TEXT NOT NULL REFERENCES posts(post_id) ON DELETE RESTRICT,
  edge_type         TEXT NOT NULL CHECK (length(trim(edge_type)) BETWEEN 1 AND 64),
  author_pubkey     BLOB NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  rationale         TEXT NOT NULL DEFAULT '',
  status            TEXT NOT NULL CHECK (status IN ('proposed','canon','pruned')),
  created_at        INTEGER NOT NULL CHECK (created_at >= 0),
  CHECK (source_post_id <> target_post_id)
) STRICT;

CREATE INDEX post_edges_source_status ON post_edges(source_post_id, status);
CREATE INDEX post_edges_target_status ON post_edges(target_post_id, status);
```

There is deliberately **no cycle trigger** on `post_edges`: an associative cycle such as
`a —supports→ b —supports→ a` is a legal set of cross-links. There is no parent column here and no
query may use these rows to build conversation ancestry. The freeform `edge_type` values in use are
`synthesizes`, `contradicts`, `supports`, `echoes`, and `depends_on`; any other non-empty value is
freeform and remains text. The structural types (`subtag_of`, `alias_of`, `starts`, `next`,
`answers`) are the same freeform text at the schema level, but the **store** enforces their
invariants (§4.7); `tag` was dissolved into `subtag_of` in v6 and is refused.

The host's `createEdge` / `proposeEdge` / `setEdgeStatus` parse params and then rely on the store for
every structural rule (`starts`, `next`, `subtag_of`, `alias_of`, `answers`); see §4.7.

The writer determines the author from the authenticated actor, not from a caller-supplied field:

- human-created edge → default `canon`;
- bot-created edge → only `proposed`; a bot cannot promote its own edge or any other bot's edge;
- a human may later canonize or prune a proposed bot edge, and that human decision is provenance;
- `proposed` and `pruned` are never included in model context.

A defensive insert trigger may reject an explicit non-proposed bot status, but authorization remains in
the store because SQLite has no caller identity. All heads go through the store, never raw SQL.

## 3. Per-post Automerge history and text projection

Automerge owns the live document in the editor. The vault stores opaque change bytes and a single
monotonic committed transaction id. `tx_id` is the staleness anchor used by Active Mode.

```sql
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
```

`post_changes` is append-only (enforce `UPDATE`/`DELETE` abort triggers like the old event tables).
`tx_id` is assigned in the same SQL transaction as the durable write. A post's current transaction is
`MAX(tx_id)` for that post. `post_snapshots` is optional compaction: load the snapshot plus changes
after its `tx_id`; the change rows remain the lossless authority. `heads_json` is the canonical
frontier after that change. No separate external `base_heads` is needed for this data model.

The read model below is written in the same transaction as each change. It is a projection of the
Automerge body, never a second source of truth. `node_id` is the persistent blocked/heading anchor and
its Automerge value is an `ImmutableString`; `text` is the current text for the single active node (not
the whole post).

```sql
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
```

`attribution_json` is the node's projected provenance spans (human-authored, accepted AI, modified AI).
Its exact span shape is owned by the editor/binding layer but must round-trip unchanged across the
DSH host port. A deleted node disappears from `post_nodes`; its lossless history stays in the Automerge
changes and lineage rows, never in a fabricated replacement node. A body change is applied only after
the human accepts a margin card; no bot write path exists.

## 4. L0 input and deterministic L2 output

```sql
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
```

`pulse_batches.payload` is the canonical JSON batch from `docs/PULSE_SCHEMA.md`; the writer validates
`doc_id = post_id`, the sequence order, and enum values before insert. `bursts.snapshot_json` is the
full immutable `DiffSnapshot` from that document (including dwell/flight summaries, thresholds, and
derived fields). The redundant columns are the query/index surface for the runner; they must disagree
with the JSON in neither field nor value. L2 is a pure deterministic function of ordered L0 + L1
inputs; no model, network, random source, or wall clock is in its path.

L3 margin-card tables are still specified before their implementation. The WP4 deterministic taste
ledger is schema **v2**: it appends the three tables below to the WP2 core. A v1 vault is migrated in
one transaction by creating these tables and setting `user_version = 2`; no core table or row is
changed. `docs/TASTE.md` owns the reanalysis semantics.

## 4.1 WP4 taste ledger — schema v2

```sql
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

CREATE TRIGGER taste_evidence_no_update BEFORE UPDATE ON taste_evidence
BEGIN SELECT RAISE(ABORT, 'taste_evidence is append-only'); END;
CREATE TRIGGER taste_evidence_no_delete BEFORE DELETE ON taste_evidence
BEGIN SELECT RAISE(ABORT, 'taste_evidence is append-only'); END;
CREATE TRIGGER taste_snapshots_no_update BEFORE UPDATE ON taste_snapshots
BEGIN SELECT RAISE(ABORT, 'taste snapshots are immutable'); END;
CREATE TRIGGER taste_snapshots_no_delete BEFORE DELETE ON taste_snapshots
BEGIN SELECT RAISE(ABORT, 'taste snapshots are immutable'); END;
```

`taste_rules` stores explicit author directions; the store requires a stored human author and
validates scope/polarity. `taste_evidence` is an append-only ledger with optional post/node/tx
citations; all three are present together and the store verifies their ownership and that no
`vault_only` ancestor applies. `taste_snapshots` is immutable; its schema, algorithm version and
corpus watermark must agree with the parsed `profile_json`. The concrete deterministic scanner and
the full-corpus filtering contract are in `docs/TASTE.md`.

## 4.2 WP4 semantic lineage — schema v3

Schema **v3** appends immutable semantic lineage rows. The ordered migration path is
v1 → v2 (taste) → v3 (lineage); the v3 step adds only this table/index/trigger set.

```sql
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

CREATE TRIGGER lineage_nodes_no_update BEFORE UPDATE ON lineage_nodes
BEGIN SELECT RAISE(ABORT, 'lineage_nodes are immutable'); END;
CREATE TRIGGER lineage_nodes_no_delete BEFORE DELETE ON lineage_nodes
BEGIN SELECT RAISE(ABORT, 'lineage_nodes are immutable'); END;
```

The store verifies that post, burst, and transaction exist and belong to the same post, refuses the
recursive `vault_only` closure on both writes and reads, and never changes a post body or node
projection. The model reply shape and fail-closed parser are in `docs/LINEAGE.md`.

## 4.3 WP4 margin cards — schema v4

Schema **v4** appends persistent margin cards. The ordered migration path is
v1 → v2 (taste) → v3 (lineage) → v4 (cards). A card is a reviewable row, never a body change; every
card read/write checks the recursive `vault_only` closure.

```sql
CREATE TABLE margin_cards (
  card_id          TEXT PRIMARY KEY CHECK (length(card_id) > 0),
  post_id          TEXT NOT NULL REFERENCES posts(post_id) ON DELETE RESTRICT,
  target_node_id   TEXT NOT NULL CHECK (length(target_node_id) > 0),
  author_pubkey    BLOB NOT NULL REFERENCES actors(pubkey) ON DELETE RESTRICT,
  recipe           TEXT NOT NULL CHECK (recipe IN
                     ('undo_fork','cut_check','loop_breaker','voice_drift','stall_bridge')),
  kind             TEXT NOT NULL CHECK (kind IN ('comment','inline_edit')),
  body             TEXT NOT NULL CHECK (length(trim(body)) > 0),
  diff_from        TEXT,
  diff_to          TEXT,
  rationale        TEXT NOT NULL CHECK (length(trim(rationale)) > 0),
  evidence_json    TEXT NOT NULL CHECK (json_valid(evidence_json)),
  status           TEXT NOT NULL CHECK (status IN ('proposed','accepted','modified','dismissed')),
  created_at       INTEGER NOT NULL CHECK (created_at >= 0),
  resolved_at      INTEGER,
  resolved_by      BLOB REFERENCES actors(pubkey) ON DELETE RESTRICT,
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
```

`margin_cards_content_immutable` blocks raw updates to the proposal content; `margin_cards_no_delete`
blocks deletion. `Vault::add_margin_card` requires a stored bot author, a current target node, and a
free 3-card unresolved budget. `Vault::resolve_margin_card` accepts only a stored human resolver,
only from `proposed`, and requires a post-owned `resolution_tx_id` for accepted/modified cards;
dismissed cards carry no tx. The caller performs the human-authored post change separately.

No active MCP or Hermes table surface is introduced.

## 4.4 Arrow votes and walks — schema v5

Schema **v5** appends two ledgers to the Arrow layer. The migration path is
v1 → v2 (taste) → v3 (lineage) → v4 (margin cards) → v5 (Arrow votes/walks).

```sql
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
```

`edge_walks` is append-only: `edge_walks_no_update` and `edge_walks_no_delete` block raw mutation.
`Vault::vote_edge` accepts only a stored human actor and value `-1`, `0` (clears the actor's vote),
or `1`; `Vault::record_edge_walk` accepts only a stored human actor and direction `out`/`in`.
Neither changes the Edge's `status`. Tallies are read from these ledgers (no denormalized counters);
`edge_json` exposes `votes: {up, down, score, mine}` and `walks: {out, in, total}` alongside the
existing edge fields, with `mine` the requesting human actor's own vote.

## 4.5 Arrow graph facet, typed indexes, and scaffold ledger — schema v6

Schema **v6** is the first Arrow-design slice (synthesis 2026-12-22 §1). The migration path is
v1 → v2 (taste) → v3 (lineage) → v4 (margin cards) → v5 (Arrow votes/walks) → v6. A v5 file gets
the new columns through `ALTER TABLE ... ADD COLUMN` (defaults fill every old row), the dissolved
`tag` Arrow is renamed in place to `subtag_of` (same source → target direction, same `edge_id`, so
votes and walks keep pointing at it), and the new indexes and ledger are created in the same
transaction. No row is deleted or rewritten. A fresh vault emits the same layout inline.

```sql
-- posts (appended after created_at)
  role             TEXT NOT NULL DEFAULT 'post'
                     CHECK (role IN ('post','concept','dsh_prompt','dsh_response','skill')),
  canonical_key    TEXT,
  data_json        TEXT NOT NULL DEFAULT '{}'
                     CHECK (json_valid(data_json) AND json_type(data_json) = 'object'),
  source_ref       TEXT,
  source_meta_json TEXT NOT NULL DEFAULT '{}'
                     CHECK (json_valid(source_meta_json) AND json_type(source_meta_json) = 'object'),

-- post_edges (appended after created_at)
  anchor_node_id   TEXT CHECK (anchor_node_id IS NULL OR length(trim(anchor_node_id)) > 0),
  data_json        TEXT NOT NULL DEFAULT '{}'
                     CHECK (json_valid(data_json) AND json_type(data_json) = 'object'),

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
```

`anchor_node_id` deliberately has no foreign key: node rows are rewritten by edits, so an
orphaned anchor is the host's problem, not the schema's. The source-side quote, hash, and
confidence travel inside `data_json`. `post_edges_active_dedupe` keys an Arrow by
`(source, target, edge_type, anchor)` among non-pruned rows, so a pruned Arrow frees its slot and
can be re-proposed; `post_edges_alias_of_unique` keeps `alias_of` functional (one active target per
source). Both indexes are the schema-level backstop; the store checks the same rules first and
answers with `StoreError::EdgeConflict` (§4.7).

`scaffold_runs` is the scaffolder ledger and is not written yet. A row starts `running` with the
revision it read pinned by `content_tx_id` + `content_hash`, is finished exactly once
(`committed` / `failed` + `error_code` / `skipped` with no tokens), and is then immutable;
`scaffold_runs_content_immutable`, `scaffold_runs_terminal_immutable`, and
`scaffold_runs_no_delete` enforce that. A retry is a new row with `attempt + 1`.

The migration refuses, with `StoreError::MigrationBlocked` and the vault left at v5, when the
converted rows would violate the new unique indexes (two active Arrows in one slot, or a source with
two active `alias_of` targets). It never prunes or merges on its own; the human retires the
redundant Arrow and reopens. This slice adds no post metadata setter: `Vault::create_post` writes
the facet defaults and `Vault::create_edge` / `get_edge` / `list_edges` carry `anchor_node_id` +
`data_json`; `edge_json` exposes both and `post_json` exposes `role`, `canonical_key`, `data_json`,
`source_ref`, and `source_meta_json`.

## 4.6 FTS5 search index — schema v7

Schema **v7** is the retrieval slice (synthesis 2026-12-22 §5). The migration path continues
v1 → … → v6 → v7; a v6 file gets the index created and populated from its existing `post_nodes`
rows in the same transaction, a fresh vault creates it empty. Nothing reads the index before
`verify_schema` has passed, and the open fails with `StoreError::FtsUnavailable` when the linked
SQLite was compiled without FTS5 (checked through `PRAGMA compile_options`, never assumed).

```sql
CREATE VIRTUAL TABLE post_nodes_fts USING fts5(
  post_id UNINDEXED,
  node_id UNINDEXED,
  kind UNINDEXED,
  text,
  tokenize = 'unicode61 remove_diacritics 2'
);
```

**Shape.** A regular FTS5 table, not external-content: it owns its rows, so it never depends on the
implicit `rowid` of `post_nodes` (which a `VACUUM` may renumber). One row per projected node with
`post_id` / `node_id` / `kind` as unindexed locator columns and the node `text` as the only indexed
column — headings included, since a heading is a node; they get a ×1.25 ranking boost in Rust, not a
second column. SQLite's five `post_nodes_fts_*` shadow tables are created with it. The table is
listed in `REQUIRED_TABLES`, so a v7-stamped file without it fails closed as `SchemaIncomplete`.

**Synchronisation.** The only writer of `post_nodes` is `insert_change_in_tx` (human
`append_change`, the bot initial snapshot / DSH turn import, and margin-card application all
funnel through it). Right after it replaces a post's projection it calls
`search::replace_post_in_tx`: the post's old index rows are deleted and the new ones inserted in
the same transaction, so an edit never leaves stale or duplicated text. `Vault::rebuild_search_index`
(and the `rebuildSearchIndex` RPC) drops and rebuilds the whole index from `post_nodes` in one
transaction — the recovery path and the v6 → v7 migration body.

**Privacy.** The index may hold text of pruned or `vault_only` posts (so un-pruning needs no
re-index); it lives inside the encrypted file either way. Every query joins `posts` and applies the
same recursive `vault_only`-closure and `pruned` filter as `list_posts_for_export`, in the WHERE
clause — never only in ranking — and additionally requires a live `post_nodes` row, so a stale or
bogus index row is inert. DSH board content is searchable like any other board.

**Queries.** User text is reduced to lowercase alphanumeric runs (everything else — quotes, `-`,
`*`, `(`, `NEAR`, operators — is a separator, so no FTS5 syntax can reach the parser), at most 32
terms, de-duplicated, and matched as quoted single-token phrases joined with `OR`; bm25 ranks
(no stemming, no prefix matching in v1). `score = x / (1 + x)` with `x = -bm25 · heading_boost`, a
monotonic map into `[0, 1)`. bm25 is corpus-dependent — FTS5 clamps the idf of a term that appears
in half or more of the nodes — so scores are comparable within one query, not across queries, and
`buildContext` deliberately has no absolute bm25 floor.

**Reads.** `Vault::search` (FTS over exportable nodes), `Vault::walk` (bounded deterministic Arrow
traversal; `store/walk.rs`), and `Vault::build_context` (search → seeds → expansion → rank →
budget; `store/context.rs`) are the three agent/export retrieval reads behind the `search`, `walk`,
`buildContext` and `rebuildSearchIndex` host RPCs. None of them writes or injects anything.

## 4.7 Store-enforced Arrow invariants, privacy, and the bot initial snapshot

**Active = `proposed` + `canon`.** A pruned row is never active. Every rule below runs inside the
writer transaction of `Vault::create_edge` and `Vault::set_edge_status` (`store/edges.rs`), so there
is no check/write gap and the host no longer pre-scans the edge list.

| Rule | Types | Result |
| --- | --- | --- |
| `tag` is refused for every new row and every activation | `tag` | `EdgeTypeRejected` |
| one active Arrow per `(source, target, type, anchor)` slot | all | `EdgeConflict` (names the occupant) |
| one active Arrow per source; incoming degree is never capped | `alias_of`, `next`, `starts`, `answers` | `EdgeConflict` |
| acyclic over active edges of the same type | `next`, `answers` | `EdgeConflict` |
| acyclic, many parents allowed, walked together with `alias_of` | `subtag_of`, `alias_of` | `EdgeConflict` |
| both posts must exist | all | `PostNotFound` (never a raw FK error) |
| a **bot** may not attach an Arrow whose either endpoint is inside a recursive `vault_only` closure | all | `VaultOnly(post_id)` |

Pruning is always allowed. Un-pruning or canonizing re-runs the same checks with the row's own
old status excluded, so two Arrows that would collide can both sit pruned but only one can be lit.
Other edge types (`supports`, `echoes`, ...) keep the historical contract: they may repeat per slot
and cycle freely. The host maps `EdgeConflict` to `edge_conflict`, `EdgeTypeRejected` to
`invalid_input`, and `VaultOnly` to `vault_only`; the Stet UI and the DSH tools see the same codes
whether the Arrow came from `createEdge`, `proposeEdge`, or `setEdgeStatus`.

**Privacy reads.** `Vault::list_posts_for_export` returns every post outside a `vault_only`
closure that is not pruned; `Vault::list_edges_for_export` returns every Arrow whose **both**
endpoints are such posts (the Arrow's own standing is kept, so pruned Arrows between visible posts
are still listed only when asked). The host's `state` RPC stays the local UI's unfiltered view;
the new `agentState` RPC is the export projection, and the DSH read tools (`stet_posts`,
`stet_arrows`) call only `agentState`, so a model never receives a private or pruned post id,
excerpt, or an Arrow rationale touching one. A human's local UI Arrow into a private post is still
allowed and simply does not reach the agent surface.

**Bot initial snapshot.** `Vault::append_bot_initial_change` is the one change a bot may author:
the initial snapshot of a post it authored itself (the DSH turn-import path). It requires a stored
bot actor (`BotSnapshotRequiresBot` otherwise), `posts.author_pubkey == author`
(`BotSnapshotAuthorMismatch`), and `base_tx_id == None` on a post with zero changes
(`BotSnapshotNotFirst`); the duplicate-hash and node-projection rules are shared with
`append_change`. Afterwards a second call is `BotSnapshotNotFirst`, `append_change` still refuses
the bot, and a human edits on top with the returned `tx_id` as `base_tx_id`.

## 5. WP2 schema test floor

`cargo test` must prove, on an injected test key and with no OS Keychain call:

- SQLCipher cannot be opened without the key; reopen after close reloads every row/bytes unchanged.
- `PRAGMA journal_mode=WAL`, `synchronous=FULL`, and the single writer queue produce a `DurableAck`
  only after commit.
- the tree trigger aborts self-parent and indirect cycles on insert and reparent; an untyped
  associative cycle in `post_edges` is accepted; reparenting never changes edges;
- all `posts.visibility` and `post_edges.status` constraints reject unknown values; bot-created edges
  cannot start `canon` in the store;
- over the active (`proposed` + `canon`) edges the store refuses `tag`, a second Arrow in a
  `(source, target, type, anchor)` slot, a second functional `alias_of` / `next` / `starts` /
  `answers` per source, and any `subtag_of` (+ `alias_of`) / `next` / `answers` cycle, for a fresh
  insert and for un-pruning alike (`EdgeConflict`); pruning is always allowed;
- a bot Arrow whose either endpoint is inside a recursive `vault_only` closure is refused
  (`VaultOnly`); `list_posts_for_export` / `list_edges_for_export` drop private and pruned rows
  and every Arrow touching them, while `list_posts` / `list_edges` keep the local UI's full view;
- `append_bot_initial_change` writes exactly the first change of a post the bot authored, and
  nothing else: a second call, another author's post, a human caller, or a named base are refused,
  `append_change` still refuses bots, and the human path is unchanged;
- a `vault_only` ancestor makes every descendant fail the recursive gate before a probe read;
- each pulse trigger above produces the exact DiffSnapshot and rebuild equality; the quantile and
  zero-input null cases are tested;
- `tx_id` strictly increases per committed change and a stale `base_tx_id` is detectable without a
  stored stale flag.

WP2 is implemented in `crates/stet-vault/`; the WP4 v2 taste-foundation tests are in
`crates/stet-vault/tests/taste_store.rs`. Measured commands and remaining gates are in
`docs/STATUS.md`.
